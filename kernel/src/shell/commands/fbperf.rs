// fbperf — framebuffer draw-path benchmark (Framebuffer performance epic,
// FP-1.1).  Times the kernel's draw paths with rdtsc and logs one line per
// operation to the serial console.
//
// The operations mirror the epic's metric table:
//
//   console        1000 lines through the VGA text path, single-buffered —
//                  the real console condition (FP-3.2 will move this onto a
//                  RAM back buffer; until then the scrolls read/write video
//                  memory like the shell does).  The serial half of `println!`
//                  is deliberately bypassed: 1000 lines of benchmark text
//                  would bury the results, and the metric is the framebuffer
//                  text path.
//   fill_rect      full-screen solid fill.
//   blit_rgb32     1:1 pixel blit, up to 800x600 (the epic's example window).
//   blit_scaled    `blit_scaled_nearest` 1:1 — the window fast path FP-2.2
//                  targets — plus a 320x200 -> 640x400 2x upscale for the
//                  general sampling path (FP-2.1).
//   present_area   a 400x300 damage rect, then a full-frame `present` for
//                  comparison (finding #3: how much a full present costs).
//
// The graphics measurements run **double-buffered**, exactly the state
// `gui_acquire` leaves the framebuffer in for the WM: fills and blits land in
// the RAM back buffer, `present*` measures the back -> framebuffer copy.
// Golden-pixel checks (`get_pixel` after fill/blit) guard the fast paths;
// they read the back buffer, which is what the draws just wrote.
//
// Notes:
//   * TSC cycles are converted with the boot-time PIT calibration
//     (`pit::calibrate_tsc`), so "us" is PIT-derived wall time; raw cycles
//     are printed too so the numbers stay trustworthy if calibration ever
//     fails.
//   * The blit source is a one-shot bump-heap allocation (up to ~1.9 MiB)
//     that is never reclaimed — `fbperf` is a diagnostic, not a hot path.
//   * The screen is cleared at the end; the framebuffer is left as the shell
//     found it (single-buffered, GUI inactive).

use alloc::vec;
use alloc::vec::Vec;

use crate::drivers::pit::{rdtsc, tsc_mhz};

/// TSC cycles → microseconds via the boot PIT calibration.  `None` when the
/// TSC was never calibrated (callers fall back to raw cycles).
fn to_us(cycles: u64) -> Option<u64> {
    let mhz = tsc_mhz();
    (mhz > 0).then(|| cycles / mhz)
}

/// Format one result line: `<label>: <cycles> cyc[ = <us> us][ (<ns>/px)]`.
fn report(label: &str, cycles: u64, pixels: usize) {
    let mhz = tsc_mhz();
    let mut s = alloc::format!("[fbperf] {:<28}: {:>10} cyc", label, cycles);
    if let Some(us) = to_us(cycles) {
        s.push_str(&alloc::format!(" = {:>8} us", us));
    }
    if pixels > 0 && mhz > 0 {
        // ns per destination pixel — the normalised metric the epic's 10x
        // targets are compared in (cf. the DE perf notes' ~21 ns/px).
        let ns = cycles.saturating_mul(1000) / mhz / pixels as u64;
        s.push_str(&alloc::format!("  ({} ns/px)", ns));
    }
    crate::println!("{}", s);
}

pub fn run() {
    let info = match crate::vga::fb_info() {
        Some(i) => i,
        None => {
            crate::println!("[fbperf] framebuffer not initialised");
            return;
        }
    };
    let (sw, sh) = (info.width as i32, info.height as i32);
    if sw <= 0 || sh <= 0 {
        crate::println!("[fbperf] framebuffer not initialised ({}x{})", info.width, info.height);
        return;
    }

    // ── console: 1000 lines through the VGA text path (single-buffered) ─────
    let t0 = rdtsc();
    for i in 0..1000u32 {
        crate::vga::_print(format_args!(
            "line {:04}: the quick brown fox jumps over the lazy dog 0123456789", i));
        crate::vga::_print(format_args!("\n"));
    }
    let console_cycles = rdtsc().saturating_sub(t0);

    // Back to a clean screen, then into the double-buffered state the WM runs
    // in for everything below.
    crate::vga::clear_screen();
    let dbuf = crate::vga::begin_double_buffer();
    if !dbuf {
        crate::println!(
            "[fbperf] WARNING: framebuffer does not fit the back buffer — \
             graphics numbers measure direct video-memory writes");
    }

    let mut fails = 0usize;

    // ── fill_rect: full screen ───────────────────────────────────────────────
    // Warm the back buffer and golden-check both colour channels first.
    crate::vga::fill_rect(0, 0, sw, sh, 0x00FF0000);
    if crate::vga::get_pixel(0, 0) != 0x00FF0000 { fails += 1; }
    if crate::vga::get_pixel(sw - 1, sh - 1) != 0x00FF0000 { fails += 1; }
    if crate::vga::get_pixel(sw / 2, sh / 2) != 0x00FF0000 { fails += 1; }
    crate::vga::fill_rect(0, 0, sw, sh, 0x000000FF);
    if crate::vga::get_pixel(10, 10) != 0x000000FF { fails += 1; }

    let t0 = rdtsc();
    crate::vga::fill_rect(0, 0, sw, sh, 0x00FF0000);
    let fill_cycles = rdtsc().saturating_sub(t0);

    // ── blit sources: up to 800x600, known pattern so a written pixel is
    // distinguishable from never-touched black ───────────────────────────────
    let bw = sw.min(800) as usize;
    let bh = sh.min(600) as usize;
    let mut src: Vec<u8> = vec![0u8; bw.saturating_mul(bh).saturating_mul(4)];
    for p in src.chunks_exact_mut(4) {
        p[0] = 0x33; // B
        p[1] = 0x22; // G
        p[2] = 0x11; // R
        p[3] = 0x00;
    }

    // ── blit_rgb32 1:1 ───────────────────────────────────────────────────────
    let t0 = rdtsc();
    crate::vga::blit_rgb32(&src, bw, bh);
    let blit_cycles = rdtsc().saturating_sub(t0);
    if crate::vga::get_pixel(100.min(bw as i32 - 1), 100.min(bh as i32 - 1)) != 0x00112233 {
        fails += 1;
    }

    // ── blit_scaled_nearest 1:1 (the FP-2.2 window fast path) ───────────────
    let t0 = rdtsc();
    crate::vga::blit_scaled_nearest(&src, bw, bh, bw * 4, 0, 0, bw, bh);
    let s11_cycles = rdtsc().saturating_sub(t0);
    if crate::vga::get_pixel(50.min(bw as i32 - 1), 50.min(bh as i32 - 1)) != 0x00112233 {
        fails += 1;
    }

    // ── blit_scaled_nearest 320x200 -> 640x400 (general sampling path) ──────
    let mut s2x_cycles = 0u64;
    let s2x_done = bw >= 320 && bh >= 200;
    if s2x_done {
        let t0 = rdtsc();
        crate::vga::blit_scaled_nearest(&src, 320, 200, bw * 4, 0, 0, 640, 400);
        s2x_cycles = rdtsc().saturating_sub(t0);
        if crate::vga::get_pixel(300, 200) != 0x00112233 { fails += 1; }
    }

    // ── present: 400x300 damage rect, then the full frame ────────────────────
    let aw = 400.min(sw as usize);
    let ah = 300.min(sh as usize);
    let t0 = rdtsc();
    crate::vga::present_area(0, 0, aw as i32, ah as i32);
    let pa_cycles = rdtsc().saturating_sub(t0);

    // FP-2.4: a full-width damage rect is the case the single-block copy path
    // serves (rows contiguous when the rect spans the whole stride); the WM hits
    // it on menu-bar / alert redraws, and neither golden test exercises it, so
    // measure it here to keep the path honest.
    let t0 = rdtsc();
    crate::vga::present_area(0, 0, sw as i32, 100);
    let pab_cycles = rdtsc().saturating_sub(t0);

    let t0 = rdtsc();
    crate::vga::present();
    let pres_cycles = rdtsc().saturating_sub(t0);

    // ── restore the shell's screen state ─────────────────────────────────────
    crate::vga::end_double_buffer();
    crate::vga::clear_screen();

    // ── results ──────────────────────────────────────────────────────────────
    crate::println!(
        "[fbperf] {}x{} fmt={:?} bpp={} stride={} tsc={}MHz dbuf={}",
        info.width, info.height, info.pixel_format,
        info.bytes_per_pixel, info.stride, tsc_mhz(), dbuf);
    report("console 1000 lines", console_cycles, 0);
    report("fill_rect fullscreen", fill_cycles, (sw as usize) * (sh as usize));
    report(&alloc::format!("blit_rgb32 {}x{}", bw, bh), blit_cycles, bw * bh);
    report(&alloc::format!("blit_scaled {}x{} 1:1", bw, bh), s11_cycles, bw * bh);
    if s2x_done {
        report("blit_scaled 320x200->640x400", s2x_cycles, 640 * 400);
    }
    report(&alloc::format!("present_area {}x{}", aw, ah), pa_cycles, aw * ah);
    report(&alloc::format!("present_area fullwidth {}x100", sw), pab_cycles,
        sw as usize * 100);
    report("present full frame", pres_cycles, info.width * info.height);
    crate::println!("[fbperf] selftest: {} ({} mismatch{}{})",
        if fails == 0 { "PASS" } else { "FAIL" }, fails,
        if fails == 1 { "" } else { "es" },
        if fails == 0 { "" } else { " — draw paths corrupted!" });
}