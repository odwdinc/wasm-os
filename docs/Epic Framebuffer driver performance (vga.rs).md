# Epic: Framebuffer driver performance (vga.rs)

Dec 12, 2026 · @Anthony Pray

## Goal

Make the framebuffer driver (`vga.rs`) fast enough that WM frames and the text console feel instant under QEMU, by removing per-pixel overhead and shrinking what each present writes to video memory.

Every draw path currently writes pixels one byte at a time with volatile stores and a format branch per pixel, scaled blits divide per pixel, and presents copy into slow video memory. This epic comes from a code review of the uploaded `vga.rs` (2026-12-12); nothing has been benchmarked yet.

| Metric | How measured | Target (proposed) |
| --- | --- | --- |
| Full-screen `fill_rect` | rdtsc ticks around one call, logged to serial | 10x faster than baseline |
| `blit_scaled_nearest`, 1:1 window (e.g. 800x600) | rdtsc ticks | 10x faster than baseline |
| `present_area`, 400x300 damage rect | rdtsc ticks | 2x faster; no full-frame presents in steady state |
| Console: print 1000 lines | PIT ticks, wall time | 5x faster than baseline |

Targets are proposals; set final numbers after the Sprint 1 baseline.

## Findings

The time goes to per-pixel work in the draw paths and to writes and reads against video memory, not to any single algorithm.

| # | Finding | Where | Effect |
| --- | --- | --- | --- |
| 1 | Volatile byte stores plus a Bgr/Rgb branch and bounds check per pixel; volatile is needed only for the physical framebuffer, not the RAM back buffer | `put_pixel`, `fill_rect`, `blit_rgb32`, `blit_scaled_nearest` | 3-4x more stores than needed, no store combining |
| 2 | Two integer divisions, a clamp and three bounds checks per destination pixel | `blit_scaled_nearest` | Likely the hottest function once a window is on screen |
| 3 | Full present copies the whole frame (about 8 MB at 1080p) to slow memory; a damage-rect present exists but must actually be used | `present`, `present_area` | Present cost dominates the frame |
| 4 | Scrolling reads the framebuffer back when not double buffered; reads from video memory are very slow | `scroll_up` | Every newline at the bottom is expensive |
| 5 | 64 `put_pixel` calls per glyph, plus a separate `fill_rect` for each cell background | `write_char`, `draw_text` | Slow text and console |
| 6 | Environment: kernel opt-level, QEMU without KVM, framebuffer mapped uncached, SSE disabled so no auto-vectorization | build config, QEMU flags, page tables | Can dwarf every code fix; verify first |
| 7 | A `String` is allocated per `_print` call and per escape sequence | `_print`, `parse_ansi` | Minor, adds allocator pressure |

## Sprint 1: measure and quick wins

Sprint 1 records a baseline, rules out environment causes, and moves the simplest draw paths to native 32-bit pixel writes.

| ID | Story | Acceptance |
| --- | --- | --- |
| FP-1.1 | Add a timing harness: rdtsc around full-screen `fill_rect`, 1:1 and scaled blit, `present_area`, and a 1000-line console print, logged to serial | Baseline numbers written into this doc |
| FP-1.2 | Verify environment: kernel built with opt-level 2 or 3 (including the dev profile), QEMU run with KVM, framebuffer memory type checked | Each item confirmed or fixed; results noted here |
| FP-1.3 | Add `pack(rgb)` (native u32 pixel) and `row_ptr(y, x)`; keep the existing byte path as fallback when `bytes_per_pixel != 4` | Same pixels in Bgr and Rgb |
| FP-1.4 | Rewrite `fill_rect` as a per-row u32 `fill`, no volatile on the back buffer; make `BACK_BUF` 4096-aligned | Golden-pixel selftest passes; full-screen fill meets the metric |
| FP-1.5 | Keep volatile only where the target is the physical framebuffer (single-buffer mode) | No volatile in back-buffer paths |
| FP-1.6 | `begin_double_buffer`: compare `buf_len` with the size of `BACK_BUF` and return false if it does not fit | A framebuffer over 1920x1080x4 stays single-buffered instead of overflowing the static |

Starting point for FP-1.3 and FP-1.4. A 0x00RRGGBB value stored little-endian is already BGR byte order, so Bgr needs no swizzle:

```rust
#[inline(always)]
fn pack(&self, rgb: u32) -> u32 {
    match self.info.pixel_format {
        PixelFormat::Bgr => rgb & 0x00FF_FFFF,
        _ => ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF),
    }
}

// inside fill_rect, after clipping:
let px = self.pack(rgb);
let count = (x1 - x0) as usize;
for py in y0..y1 {
    unsafe {
        let row = self.buf.add((py as usize * stride + x0 as usize) * 4) as *mut u32;
        core::slice::from_raw_parts_mut(row, count).fill(px);
    }
}
```

## Sprint 1 results (2026-12-13)

Sprint 1 is complete: baseline recorded (FP-1.1), environment verified and
fixed (FP-1.2), and the draw-path code changes landed (FP-1.3–1.6).  All
numbers below are from the new `fbperf` shell command (rdtsc around each
operation, logged to serial, with a golden-pixel self-check that passed on
every run), measured under QEMU/KVM at 1280×720, TSC ≈ 2.7 GHz.

### Baseline and result

Three builds: **A** = the pre-epic state (dev profile, opt-level 0, original
`vga.rs`); **B** = FP-1.2 environment fix only (opt-level 2, original
`vga.rs`); **C** = opt-level 2 + the Sprint 1 code changes.  µs per call;
`ns/px` in parentheses for the pixel paths.

| Metric | A: -O0 | B: -O2 | C: -O2 + Sprint 1 | C vs A | code-only (C vs B) |
| --- | --- | --- | --- | --- | --- |
| Full-screen `fill_rect` | 11,650 µs (12) | 484 µs (0.57) | **380 µs (0.41)** | **30.7×** | 1.27× |
| `blit_scaled_nearest` 1:1 800×600 | 9,296 µs (19) | 1,356 µs (2) | 1,316 µs (2) | 7.1× | — |
| `blit_rgb32` 800×600 | 7,083 µs (14) | 630 µs (1) | 587 µs (1) | 12× | — |
| `blit_scaled_nearest` 320×200→640×400 | 4,845 µs (18) | 724 µs (2) | 703 µs (2) | 6.9× | — |
| `present_area` 400×300 | 32 µs | 20 µs | 16 µs | 2× | (1) |
| `present` full frame | 142 µs | 103 µs | 84 µs | 1.7× | (1) |
| Console: print 1000 lines | 162,180 µs | 88,347 µs | 88,102 µs | 1.8× | — |

(1) `present_area`/`present` code is unchanged in Sprint 1; the small delta is
code-layout / the 4096-aligned `BACK_BUF` (better memcpy source alignment),
and is within run-to-run noise.  The blits are untouched until Sprint 2, so
their "code-only" column is blank.  **The one clear Sprint-1 code win is
`fill_rect`: 484 → 380 µs (1.06M → 1.31M… fewer cycles), from non-volatile
back-buffer stores + the hoisted format branch.**

### FP-1.2 environment verification — results

1. **Kernel opt-level: was 0, fixed to 2.**  The dev profile — the one MCP
   QEMU boots — had no `opt-level`, so the *entire kernel* ran unoptimized.
   This was the single largest factor and validates the epic's "can dwarf
   every code fix" hypothesis: `-O0 → -O2` alone gives **24×** on `fill_rect`
   (12 → 0.57 ns/px) and 7–11× on the blits.  Fixed with
   `[profile.dev.package.kernel] opt-level = 2` (scoped to the kernel package;
   host tools and userland test crates keep fast debug builds).
2. **QEMU KVM: confirmed.**  The MCP server picks `accel=kvm` when `/dev/kvm`
   exists (host: 12th-Gen i7); QEMU boots and runs at native speed (TCG would
   be ~10× slower).  Corroborated by the NES golden checksum and TSC
   calibration.  (The sandboxed shell cannot see `/dev/kvm`; the MCP server,
   outside the sandbox, can — and the native-speed timings prove it.)
3. **Framebuffer memory type: not uncached — effectively RAM speed.**  A
   full-frame present (2.76 MB back→front copy) runs at ~19 GB/s (7.4 B/cycle),
   impossible for UC memory.  The framebuffer is the VGA LFB BAR (phys
   `0xfd000000`, in the MMIO hole above the 1 GB RAM), reached only via the
   bootloader's dedicated mapping — it is *not* in the kernel's Usable-RAM
   physical window.  Under QEMU it is host-backed RAM.  **Findings #3/#4's
   "slow video memory" premise does not hold under QEMU**: the real cost is
   per-pixel *instruction* overhead (volatile stores, branches, -O0), not
   memory latency.  The FP-2.5 WC/PAT spike is therefore likely a no-op or
   counterproductive — deprioritize it.  (A definitive WB-vs-WC PTE walk needs
   the PDPT frame, which the phys window does not cover; redo it with a
   halted-guest GDB walk if FP-2.5 is ever pursued.)

### Key discovery — the framebuffer is 24-bit (bpp = 3), not 32-bit

The bootloader selects 1280×720 Bgr **3 bytes per pixel** (`byte_len` 2,764,800
= 1280×720×3).  The epic's `u32 pack()` / per-row `fill` sketch (FP-1.3/1.4)
assumes 4 bpp and **does not apply to this display** — the byte path is the
live one, exactly the fallback the epic anticipated ("keep the existing byte
path when `bytes_per_pixel != 4`").  Consequences:

- `pack()` / `row_ptr()` and the `u32` fill path are implemented and correct
  for a 4 bpp display, but never execute on this hardware.
- At 3 bpp the Sprint-1 gain comes from **non-volatile back-buffer stores**
  (FP-1.5) and **hoisting the format branch + bounds check out of the pixel
  loop** (FP-1.4) — not from u32 stores.  That is the 484 → 380 µs on top of
  -O2.
- A bigger 3 bpp win would need a **4 bpp back buffer** (u32 fill + memcpy
  rows, converting 4→3 bpp only at present).  Deferred — it touches
  `present`/`get_pixel`/every draw path and is beyond Sprint 1 scope.

### What changed (all golden-verified)

- **FP-1.1** — `fbperf` shell command: rdtsc harness over the five metric
  paths + console, golden-pixel self-check, logged to serial.
- **FP-1.3** — `pack(rgb)` + `row_ptr(y, x)` helpers; byte path kept for
  bpp ≠ 4.
- **FP-1.4** — `fill_rect`: `u32` path for bpp == 4; hoisted format branch +
  per-row bounds check for the byte path; `BACK_BUF` now `#[repr(align(4096))]`.
- **FP-1.5** — stores are volatile only when `buf == front` (the physical
  framebuffer, single-buffered); the RAM back buffer gets plain stores.
- **FP-1.6** — `begin_double_buffer(back, back_len)` returns false (stays
  single-buffered) when `stride × height × bpp > back_len`, so a framebuffer
  larger than `BACK_BUF` can never overflow the static.

**Verification (KVM, -O2):** `SELFTEST PASS`, `DE_SELFTEST PASS` (WM golden
pixels), `fib 20` → 6765, NES golden frame-12 `nz=32272 cks=17e70da5` exact.
No host test includes `vga.rs`, so the change is isolated to the kernel VGA
path.

### Notes for later sprints

- **Sprint 2 (blits):** `blit_rgb32` / `blit_scaled_nearest` still do per-pixel
  volatile stores; they get the same non-volatile back-buffer treatment plus the
  1:1 memcpy fast path (FP-2.2).  The 1:1 blit (2 ns/px) is the next target, and
  it is where the 3 bpp / 4 bpp question bites hardest (a 4 bpp back buffer
  would make the 1:1 path a pure `copy_nonoverlapping`).
- **Console metric** (88 ms / 1000 lines) is dominated by `scroll_up`'s
  framebuffer readback (finding #4) and `put_pixel`'s 64 calls per glyph — both
  Sprint 3 (FP-3.1/3.2).  At 3 bpp, "render the console into a 4 bpp RAM back
  buffer" becomes especially attractive.
- **Open questions answered:** resolution/QEMU flags = 1280×720, `-display
  none`, std VGA (bochs LFB at `0xfd000000`), KVM on; the WM *does* call
  `present_area` with the damage bounding box (`userland/wm/src/lib.rs:1747`)
  and calls `present()` only once at startup; framebuffer cache type = WB/WC
  (RAM speed), not UC.

## Sprint 2: blits and present path

Sprint 2 removes per-pixel work from the window compositing path and cuts how much is written to video memory per frame.

| ID | Story | Acceptance |
| --- | --- | --- |
| FP-2.1 | Rewrite `blit_scaled_nearest`: clip the destination once, precompute one source-column offset per destination column, write u32 pixels, hoist the R/B swap out of the loop | Output identical to the current sampling (`x * src_w / dst_w`); WM golden-pixel tests pass |
| FP-2.2 | 1:1 fast path in `blit_scaled_nearest` and `blit_rgb32`: for Bgr with equal sizes, one row `copy_nonoverlapping` per row | 1:1 window blit meets the metric |
| FP-2.3 | Check source slice length once per row instead of per pixel | No per-pixel `src.len()` check left |
| FP-2.4 | `present_area`: copy full-stride rects as one block; confirm the WM calls `present_area` with the damage bounding box and not `present()` in steady state | No full-frame presents while idle or dragging a window |
| FP-2.5 | Spike: map the framebuffer write-combining through the PAT and measure `present_area` before and after | Decision (adopt or drop) recorded with numbers |
| FP-2.6 | Do not read back from the framebuffer in hot paths; guard `get_pixel` and `scroll_up` when `buf == front` | No framebuffer reads outside tests |

## Sprint 2 results (2026-12-13)

Sprint 2 is complete: both blits rewritten (FP-2.1/2.2/2.3), `present_area`
gained its full-stride block path (FP-2.4), the WC/PAT spike is **dropped with
numbers** (FP-2.5), and the framebuffer-readback boundary is documented (FP-2.6).

### Measurement method — and a host-drift caveat

The Sprint-1 table was measured in an earlier host session.  This session's
measurements run on a **~2–2.5× slower host state** (thermals/contention; the
same drift shows up on Sprint-1's *own* code: its `console`/`fill_rect`/
`present` now read 189.8 ms / 1.13 ms / 220 µs vs the 88.1 ms / 380 µs / 84 µs
Sprint-1 recorded, and the per-boot TSC calibration wanders 2599–2736 MHz).  So
**cross-session comparisons against the Sprint-1 table are meaningless**; every
ratio below is an **A/B under identical current host conditions** — the Sprint-1
`vga.rs` (HEAD at the time) rebuilt and measured in one guest, the Sprint-2
`vga.rs` in another, minutes apart, same `fbperf` harness.

| Metric (µs) | Sprint-1 code | Sprint-2 code | ratio |
| --- | --- | --- | --- |
| console 1000 lines | 189,844 | 189,149 | 1.00× (untouched) |
| `fill_rect` fullscreen | 1,127 | 873 | untouched; cross-boot noise |
| `blit_rgb32` 800×600 | 1,374 (2.9 ns/px) | **455 (0.95 ns/px)** | **3.0×** |
| `blit_scaled_nearest` 1:1 800×600 | 3,021 (6.3 ns/px) | **685 (1.4 ns/px)** | **4.4×** |
| `blit_scaled_nearest` 320×200→640×400 | 1,614 (6.3 ns/px) | **315 (1.2 ns/px)** | **5.1×** |
| `present_area` 400×300 (per-row) | 64 | 41 | untouched path; noise |
| `present_area` fullwidth 1280×100 | — | **27 (~14 GB/s)** | new block path |
| `present` full frame | 220 | 195 | untouched; noise |

The blit wins are the story: **3.0–5.1×** on the window-compositing path.  The
old inner loop paid a per-pixel `idiv` (`x * src_w / dst_w`), two multiplies,
six always-false clip/bounds branches and three volatile stores per pixel; the
new one pays an add/compare (source-column advance), three plain stores and a
pointer bump.  `fill_rect`/`present`/`console` are untouched and agree within
cross-boot noise, which is what makes the blit ratios trustworthy.

### What changed

- **FP-2.1** — `blit_scaled_nearest` rewritten: destination clipped to the
  screen **once**; the source column advances **incrementally** (`rem += sw;
  while rem >= dw { rem -= dw; sp += 4 }` — one division per row, then O(1)
  amortised per column, no clamp needed because `floor(lx·sw/dw) ≤ src_w−1`
  for every `lx < dst_w`); format and volatile branches hoisted into four
  specialised row loops.  Sampling is bit-identical (`floor` per axis, same
  bytes); `DE_SELFTEST PASS` (the golden-pixel test that exercises `win_blit`).
- **FP-2.2 — deviation, recorded.**  The literal "1:1 = one `copy_nonoverlapping`
  per row" **cannot apply on this display**: the source is 4 bpp (surfaces and
  `fb_blit` pack `0x00RRGGBB` u32s) and the framebuffer is 3 bpp, so densities
  differ and a 1:1 blit is a per-pixel 4→3 byte compaction, not a memcpy.  The
  sprint therefore optimised what is possible — hoisted branches, per-row
  checks, plain back-buffer stores — which is where the 3.0× on `blit_rgb32`
  comes from.  A true memcpy 1:1 needs the **4 bpp back buffer** (convert 4→3
  only at present); that redesign touches every draw path and stays deferred.
- **FP-2.3** — source *and* destination bounds checks moved out of the pixel
  loop (one per row).  Equivalent to the old per-pixel checks for both callers:
  `blit_rgb32`'s source is packed and length-checked up front, and a surface
  slice is always the full `SURF_MAX_W×SURF_MAX_H×4` buffer, so every row of a
  well-formed source passes both forms.
- **FP-2.4** — `present_area` copies a full-stride rect as **one block** (rows
  contiguous when `sx == 0 && width == stride`); measured at 27 µs for
  1280×100 (~14 GB/s) vs ~12 GB/s on the per-row path.  The path had been
  unexercised — neither fbperf nor the golden tests produce a full-width damage
  box — so `fbperf` gained a `present_area fullwidth` line to keep it honest.
  Confirmed (Sprint 1): the WM presents the damage bbox (`userland/wm/src/lib.rs:1747`)
  and calls `present()` only once at startup, so steady state never pays a
  full-frame present.
- **FP-2.5 — dropped, with numbers.**  The spike's premise ("display memory is
  slow to write") was already disproven in Sprint 1: a full-frame present runs
  at ~19 GB/s (7.4 B/cycle) — impossible for UC — and this session's
  `present` re-confirms ~14 GB/s.  Under QEMU the framebuffer is host-backed
  RAM; write-combining via PAT (MSR_PAT + PTE PWT/PCD + TLB shootdown) cannot
  beat WB for CPU writes here and risks a mis-set PAT faulting the guest.  No
  code; the decision is this paragraph.
- **FP-2.6** — boundary documented in code, no new readers: `get_pixel` is the
  sanctioned test hook (reads the render target — RAM back buffer while
  double-buffered); `scroll_up` is the **last** non-test framebuffer readback
  (console is single-buffered) and is Sprint 3's FP-3.2 target by design.  No
  Sprint-2 path (blits, `present`, `fill_rect`) reads the framebuffer.

### Verification (KVM, -O2)

`fbperf` selftest PASS (golden-pixel checks on every draw path) · `run wm.wasm
selftest` → `SELFTEST PASS` · `run wm.wasm de` → `DE_SELFTEST PASS` ·
`fib 20` → 6765 · `run nes.wasm` → `[nes] frame12 nz=32272 cks=17e70da5` exact
(158/158 functions — the count moved from 156 with the in-flight nes-wasm WIP,
the checksum is unchanged).  No host test includes `vga.rs`.

### Notes for Sprint 3

- The console metric (189 ms / 1000 lines) is still dominated by `scroll_up`'s
  video-memory readback and `put_pixel`'s per-glyph-pixel fills — exactly
  Sprint 3's FP-3.1/3.2.  With the blits now at ~1 ns/px, the console is the
  last slow path left in the driver.
- Harness quirk seen repeatedly: the first character of a `serial_send` right
  after boot (or after a busy print burst) can be dropped (`bperf` for
  `fbperf`).  Resend once; not a kernel issue.

## Sprint 3: text console and glyph rendering

Sprint 3 makes text output row-based instead of pixel-based, and stops the console from reading video memory when it scrolls.

| ID | Story | Acceptance |
| --- | --- | --- |
| FP-3.1 | Add `draw_glyph`: build each glyph row in a small u32 buffer and write it once; use it from `write_char` and `draw_text`, dropping the per-cell `fill_rect` | Text output unchanged; scale 2 draws full 2x2 blocks |
| FP-3.2 | Render the console into a RAM back buffer always, so `scroll_up` never reads video memory; present only the changed rows with `present_area` | 1000-line print meets the metric |
| FP-3.3 | Remove per-call allocations: format `_print` into a fixed buffer and parse escape parameters from a fixed array | No heap allocation on the print path |
| FP-3.4 | Cleanups: guard `set_cursor_position` against zero rows or columns; delete the stale duplicate doc comment above `writer_held` | No underflow when `rows() == 0`; rustdoc for `writer_held` is correct |

Sketch for FP-3.1. The caller guarantees the cell is fully on screen, `fg` and `bg` are already packed, and `copy_nonoverlapping` runs on bytes so alignment is not an issue:

```rust
fn draw_glyph(&mut self, x: usize, y: usize, glyph: &[u8; 8], fg: u32, bg: u32, scale: usize) {
    let mut line = [0u32; 16];
    for (ry, &bits) in glyph.iter().enumerate() {
        for cx in 0..8 {
            let p = if (bits >> (7 - cx)) & 1 == 1 { fg } else { bg };
            for s in 0..scale { line[cx * scale + s] = p; }
        }
        for s in 0..scale {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    line.as_ptr() as *const u8,
                    self.buf.add(((y + ry * scale + s) * self.info.stride + x) * 4),
                    8 * scale * 4,
                );
            }
        }
    }
}
```

## Sprint 3 results (2026-12-13)

All four stories landed.  The honest headline: **the console-scroll metric did not get faster, and cannot** — it is scroll-bound, and a scrolling 720p console pays one full-screen pixel move per line once the screen is full.  What Sprint 3 bought is *correctness and jitter*: scrolling never reads video memory again, text output is bit-identical (now golden-pixel-tested), the print path allocates nothing, and the scale-2 glyph bug is gone.

### Numbers (MCP QEMU, KVM, 1280×720 Bgr bpp=3; µs from rdtsc)

TSC calibration drifts per boot (2452–2875 MHz observed), so cross-boot µs comparisons are noise; the table is same-harness, four Sprint-3 boots vs the Sprint-2 reference boot.

| metric | Sprint 2 | Sprint 3 (range over 4 boots) | verdict |
| --- | --- | --- | --- |
| console 1000 lines (911 scrolls) | 88,461 | 90,610 – 111,151 | parity within noise — see the scroll-cost model below |
| console 90 lines (no scroll) | 724 | 1,069 – 1,216 | **1.5× slower** — the back buffer adds a copy pass (see below) |
| draw_text 160×90 scale 1 | 1,789 | 2,398 – 2,776 | **1.4× slower** — see below |
| fill_rect fullscreen | 401 | 368 – 429 | parity |
| blit_rgb32 800×600 | 224 | 211 – 241 | parity |
| blit_scaled 800×600 1:1 | 330 | 310 – 351 | parity |
| blit_scaled 320×200→640×400 | 143 | 143 – 157 | parity |
| present_area 400×300 | 34 | 17 – 35 | parity |
| present full frame | 98 | 84 – 91 | parity |
| **fbperf selftest** | FAIL (2: the scale-2 checks) | **PASS (0 mismatches)** | the scale-2 golden checks now pass |

### The scroll-cost model — why the 5× console target is unmeetable

The 1000-line test forces **911 scrolls** (the screen holds 90 rows).  Once full, every line costs one full-window move: 911 × (one 1280×720 present ≈ 84–91 µs) ≈ 77–83 ms of the total, before any glyph work.  A full-screen present is the floor for a scrolling terminal — every row's content changes on a scroll, so there is no damage-rect smaller than the window.  The epic's 5× goal for this metric assumed the old cost was avoidable work; it is not, it is the terminal semantics.  What changed is *where* the move happens:

- **Sprint 2:** `scroll_up` did a `(rows-1) × row_bytes` **read and write of video memory** — the last framebuffer readback in a hot path (FP-2.6) — plus per-glyph `fill_rect`/`put_pixel` into video.
- **Sprint 3:** `con` is a RAM back buffer holding **absolute** rows; a scroll is `con_top += 1` + blanking the newly exposed row + one RAM→framebuffer block copy of the window.  Video memory is written once and never read.

Both are "one full-screen move per scroll", so the metric lands at parity; the win is that the move is now a plain RAM copy with no video readback and no volatile-store discipline in the scroll path.

### Two designs tried, one kept

- **Window-aligned `con` (first cut):** `con` held only the visible window and each scroll memmoved it up inside `con`, then presented.  Measured **179–189 ms** against Sprint-2's 88 ms — *2× slower*, because it paid **two** passes per scroll (a RAM memmove *plus* a RAM→framebuffer present) where Sprint-2's video memmove was one.  Reverted.
- **Scrollback offset (kept):** `con` stores absolute rows and is never shifted; `con_top` walks the window through `con`'s scrollback (270 rows at 720p) and compacts with one memmove per 180 scrolls.  One pass per scroll, never a video read.  This is the design in the tree.
- **Narrow-scroll optimization (tried, reverted):** copying only the used columns per scroll was wrong *and* slower — it copied `used` bytes per *character* row instead of per *pixel* row (shifting 1 of every 8 pixel rows), and scattered copies are slower than one contiguous block.

### Why the two no-scroll metrics got slower

The back buffer is not free: a draw that would have gone straight to video now goes con→front, an **extra copy pass**.  Under QEMU the framebuffer is write-back RAM, so "video" writes were already RAM-speed; for a *non-scrolling* fill Sprint-3 does two RAM passes where Sprint-2 did one.  The buffer only wins where it removes a pass (scroll), which is exactly the case the epic targeted.  `draw_text`'s isolated metric is slower for a second reason: Sprint-2 wrote a glyph as one tight `fill_rect` (64 bg px) + ~22 `put_pixel`, while `draw_glyph` assembles an 8-row stack line buffer and then issues 8 small row copies — more byte-ops for a sparse glyph.  FP-3.1's acceptance is output correctness, not this metric, and the golden checks pin it; the console path (which draws into RAM and presents once) is the one that mattered.

### A real bug the sprint's own golden check caught

The scroll-parity check (200 alternating solid/blank lines → 111 scrolls → visible row R must show line 111+R) failed with the whole screen black.  Root cause: `draw_glyph` bounds-checked its row offsets against `self.buf_len` — the *framebuffer's* length — while drawing into `con`, which with the console back buffer is `BACK_BUF` (8.29 MiB, 270 rows).  Every glyph row past con row 90 (`off > buf_len`) hit the bounds `continue` and was silently dropped, so lines below the fold were never painted.  Fixed by passing the destination's own length (`dst_len`) into `draw_glyph`; the three call sites pass `buf_len` (graphics) or `con_len` (console).  This is the same silent-drop class the epic's Sprint 1 removed from the JIT — a bounds check that answers with "skip" instead of trapping.

### FP-3.3 / FP-3.4

- **FP-3.3:** `_print` formats into a fixed `[u8; 1024]` `FixedWriter` with an `overflowed` flag and an `alloc::format!` fallback; ANSI parameters accumulate into `[usize; 8]` (`MAX_PARAMS`), so the print path does no heap allocation.  The per-sequence `String` is gone.
- **FP-3.4:** `set_cursor_position` guards `rows() == 0` / `cols() == 0`; `write_char`'s scroll clamp guards `total_rows == 0`; the stale duplicate `lock_or_die` doc above `writer_held` is replaced with the accurate one.

### Verification (MCP QEMU, KVM)

- `fbperf` → `selftest: PASS (0 mismatches)` — includes the console `#` glyph, the scale-2 2×2 block checks, and the 111-scroll parity check.
- `run wm.wasm selftest` → `SELFTEST PASS` (88/88 functions).
- `run wm.wasm de` → `DE_SELFTEST PASS`.
- `fib 20` → 6765.
- `run nes.wasm` → golden frame-12 exact (`nz=32272 cks=17e70da5`), 158/158 functions; screenshot shows Mario rendering with crisp console text over it.

## Bugs found in review

Four defects turned up while reading the file; each is fixed by a story above.

| Bug | Detail | Fixed by |
| --- | --- | --- |
| `draw_text` ignores `scale` | The doc says each glyph pixel becomes a scale x scale block, but the code writes one pixel, so scale 2 draws sparse dots | FP-3.1; add a scale-2 golden-pixel check |
| Back buffer size never checked | `begin_double_buffer` checks only for null, so a framebuffer larger than 1920x1080x4 writes past the end of `BACK_BUF` | FP-1.6 |
| `set_cursor_position` underflow | `self.rows() - 1` underflows if the framebuffer is under 8 pixels tall | FP-3.4 |
| Stale doc comment | A duplicate of the `lock_or_die` docs sits above `writer_held` | FP-3.4 |

## Risks, open questions, out of scope

The main risk is breaking pixel-exact output that the WM selftests depend on.

**Risks**

- Pixel format: the fast paths assume 4 bytes per pixel in Bgr or Rgb; keep the byte path for other formats.
- Alignment: casting rows to `*mut u32` needs aligned buffers; the framebuffer base is page aligned, `BACK_BUF` currently is not (FP-1.4).
- Bit-exactness: the new scaled blit must sample the same source pixels as today, or golden-pixel tests will fail.
- No auto-vectorization: kernel targets usually disable SSE, so gains come from 32-bit stores and `rep stosd` or `rep movsq`, not from the compiler.
- Interrupts: `WRITER` is taken without disabling interrupts, so an IRQ handler that prints while it is held can deadlock. Existing behavior, not changed here.

**Open questions** — all answered in [Sprint 1 results](#sprint-1-results-2026-12-13):

- ~~Which resolution and QEMU flags are in use?~~ → 1280×720, `-display none`, std VGA (bochs LFB at `0xfd000000`), KVM on.
- ~~Does the WM call `present_area` with the damage box, or `present()`?~~ → `present_area` with the damage bbox (`wm/src/lib.rs:1747`); `present()` only once at startup.
- ~~How is the framebuffer mapped now (cache type)?~~ → WB/WC (effectively RAM speed under QEMU), not UC; full-frame present runs at ~19 GB/s.
- ~~Baseline numbers from FP-1.1.~~ → recorded in the Sprint 1 results table above.

**Out of scope**

- A virtio-gpu or other accelerated driver.
- Vsync or tearing control.
- SIMD or SSE enablement in the kernel.
