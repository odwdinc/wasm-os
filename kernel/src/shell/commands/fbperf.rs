// fbperf — framebuffer draw-path benchmark (Framebuffer performance epic,
// FP-1.1).  Times the kernel's draw paths with rdtsc and logs one line per
// operation to the serial console.
//
// The operations mirror the epic's metric table:
//
//   console        1000 lines through the VGA text path.  Since FP-3.2 this
//                  renders into a RAM back buffer and presents its dirty rect,
//                  so the metric is glyph draws + one small present per line,
//                  not video-memory row shifts.  The serial half of `println!`
//                  is deliberately bypassed: 1000 lines of benchmark text
//                  would bury the results, and the metric is the framebuffer
//                  text path.
//   draw_text      a full screen of glyphs at scale 1 — the text path with no
//                  cursor, ANSI or scroll, i.e. FP-3.1's glyph rewrite in
//                  isolation.  The console-vs-draw_text gap is what FP-3.2
//                  takes out of the console path.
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

    let mut fails = 0usize;

    /// One golden-pixel check; reports *which* one failed instead of only a count.
    macro_rules! ck {
        ($cond:expr, $name:expr) => {
            if !($cond) {
                fails += 1;
                crate::println!("[fbperf] MISMATCH {}", $name);
            }
        };
    }

    // ── console: 1000 lines through the VGA text path (single-buffered) ─────
    let t0 = rdtsc();
    for i in 0..1000u32 {
        crate::vga::_print(format_args!(
            "line {:04}: the quick brown fox jumps over the lazy dog 0123456789", i));
        crate::vga::_print(format_args!("\n"));
    }
    let console_cycles = rdtsc().saturating_sub(t0);

    // ── console, one screenful (no scroll) ───────────────────────────────────
    // The same text path with the scroll taken out: 90 lines fill the screen
    // exactly (the last one without a newline), so nothing scrolls.  The gap to
    // "console 1000 lines" is what a scrolling terminal pays *per line* once the
    // screen is full — a full-screen pixel shift — which is inherent to a
    // 720p console and no draw-path work removes.
    crate::vga::clear_screen();
    let t0 = rdtsc();
    for i in 0..90u32 {
        crate::vga::_print(format_args!(
            "line {:04}: the quick brown fox jumps over the lazy dog 0123456789", i));
        if i < 89 {
            crate::vga::_print(format_args!("\n"));
        }
    }
    let console90_cycles = rdtsc().saturating_sub(t0);

    // ── text golden checks (FP-3.1/3.2) ──────────────────────────────────────
    // The console and `draw_text` both render through `draw_glyph` now, and the
    // console renders into a RAM back buffer that is presented per batch, so
    // pin the output to the font.  '#' is FONT[3] =
    // [0x66,0x66,0xFF,0x66,0xFF,0x66,0x66,0x00]: row 0 lights columns 1,2,5,6,
    // row 2 is solid, row 7 is blank.  `get_pixel` reads the render target,
    // which single-buffered is the framebuffer the flush just wrote.
    let white = 0x00FF_FFFFu32;
    let black = 0x0000_0000u32;
    crate::vga::clear_screen();
    crate::vga::_print(format_args!("#"));
    ck!(crate::vga::get_pixel(1, 0) == white, "console# p(1,0)");
    ck!(crate::vga::get_pixel(0, 0) == black, "console# p(0,0)");
    ck!(crate::vga::get_pixel(3, 2) == white, "console# p(3,2)");
    ck!(crate::vga::get_pixel(0, 7) == black, "console# p(0,7)");

    // scale 2: every glyph pixel must become a solid 2x2 block — the old
    // `draw_text` spaced cells by `scale` but still wrote single pixels, so a
    // scaled glyph was a sparse dot grid (the FP-3.1 bug).
    crate::vga::clear_screen();
    crate::vga::draw_text(0, 0, b"#", white, black, 2);
    ck!(crate::vga::get_pixel(2, 0) == white, "scale2 p(2,0)");
    ck!(crate::vga::get_pixel(3, 1) == white, "scale2 p(3,1)");
    ck!(crate::vga::get_pixel(0, 0) == black, "scale2 p(0,0)");
    ck!(crate::vga::get_pixel(0, 1) == black, "scale2 p(0,1)");
    ck!(crate::vga::get_pixel(0, 4) == white, "scale2 p(0,4)");
    ck!(crate::vga::get_pixel(1, 5) == white, "scale2 p(1,5)");

    // Scroll golden check: 200 alternating lines (solid 'A' / blank) force 111
    // scrolls, so the visible screen must end up showing line 111+row at row
    // `row` — an off-by-one in the shift flips the parity and fails here.  'A'
    // is FONT[33] = [0x18,…], whose row 0 lights columns 3 and 4.
    crate::vga::clear_screen();
    for i in 0..200u32 {
        crate::vga::_print(format_args!("{}", if i % 2 == 0 { "AAAA" } else { "    " }));
        crate::vga::_print(format_args!("\n"));
    }
    ck!(crate::vga::get_pixel(3, 0) == black, "scroll p(3,0) r0");
    ck!(crate::vga::get_pixel(3, 8) == white, "scroll p(3,8) r1");
    ck!(crate::vga::get_pixel(4, 8) == white, "scroll p(4,8) r1");
    ck!(crate::vga::get_pixel(0, 8) == black, "scroll p(0,8) r1");
    ck!(crate::vga::get_pixel(3, 16) == black, "scroll p(3,16) r2");
    ck!(crate::vga::get_pixel(3, 704) == black, "scroll p(3,704) r88");
    ck!(crate::vga::get_pixel(3, 712) == black, "scroll p(3,712) r89");

    // Back to a clean screen, then into the double-buffered state the WM runs
    // in for everything below.
    crate::vga::clear_screen();
    let dbuf = crate::vga::begin_double_buffer();
    if !dbuf {
        crate::println!(
            "[fbperf] WARNING: framebuffer does not fit the back buffer — \
             graphics numbers measure direct video-memory writes");
    }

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

    // ── draw_text: a full screen of glyphs at scale 1 ─────────────────────────
    // The text path in isolation — no cursor, no ANSI parsing, no scroll and (so
    // far as this measurement goes) no present — which is what FP-3.1's glyph
    // rewrite targets.  Compared against the console metric, the difference is
    // everything FP-3.2 removed from the console path.
    let tcols = ((sw as usize) / 8).min(256);
    let trows = (sh as usize) / 8;
    let mut line = [0u8; 256];
    for (i, b) in line.iter_mut().enumerate() {
        *b = b'0' + (i % 10) as u8;
    }
    let t0 = rdtsc();
    for r in 0..trows {
        crate::vga::draw_text(0, r as i32 * 8, &line[..tcols], 0x00FF_FFFF, 0x0000_0000, 1);
    }
    let dt_cycles = rdtsc().saturating_sub(t0);
    // Golden: '0' is FONT[16] = [0x3C,0x66,…] — row 0 lights columns 2–5, so
    // (2,0) is foreground and (0,0) is background.
    ck!(crate::vga::get_pixel(2, 0) == 0x00FF_FFFF, "dt p(2,0)");
    ck!(crate::vga::get_pixel(0, 0) == 0x0000_0000, "dt p(0,0)");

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
    report("console 90 lines (no scroll)", console90_cycles, 0);
    report("fill_rect fullscreen", fill_cycles, (sw as usize) * (sh as usize));
    report(&alloc::format!("draw_text {}x{} scale1", tcols, trows), dt_cycles,
        tcols * 8 * trows * 8);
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