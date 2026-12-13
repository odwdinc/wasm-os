//! Sound Blaster 16 (CT1747) driver — 8-bit unsigned mono PCM via DMA.
//!
//! This is the epic's PCM sink: the `audio.play` host fns queue i16 samples
//! into a ring (`drivers::audio`), and the mixer pump converts them to 8-bit
//! unsigned PCM and plays them through the SB16's DMA channel.  The PC-speaker
//! tone (`drivers::audio`) stays for beeps; the SB16 is what sampled audio
//! (the Game Boy APU, later NES APU / DOOM) needs.
//!
//! # Protocol (QEMU `hw/audio/sb16.c`, Creative devkit, Intel 8237A)
//!
//! QEMU defaults: I/O base `0x220`, DSP 4.05, DMA channel 1 (8-bit), IRQ 5.
//!
//! * **Reset:** `out 0x226,0x01` → delay → `out 0x226,0x00` → poll `in 0x22E`
//!   until bit 7 is **set** → `in 0x22A` == `0xAA`.
//! * **8-bit mono playback:** set the rate (`0x41` + 2 bytes, **high byte
//!   first**, or `0x40` + a 1-byte time constant), then `0x1C` (auto-init,
//!   continuous) or `0x14` (single-cycle).  `0x48` (block size) carries `n − 1`,
//!   **low byte first**.  QEMU reads `0x41` via `dsp_get_hilo` and `0x14`/`0x48`
//!   via `dsp_get_lohi`, but `dsp_get_data` pops **last-written-first**
//!   (`in2_data[--in_index]`, `hw/audio/sb16.c:407`) while writes append
//!   (`:982`), so the wire order is the reverse of each helper's variable order.
//!   8-bit PCM is **unsigned** (midpoint 128).
//! * **DMA channel 1 (QEMU i8257):** address `0x02`, count `0x03` (write N−1),
//!   mask `0x0A` (0x05 mask / 0x01 unmask), mode `0x0B`, clear flip-flop
//!   `0x0C`, page register `0x83` (= phys >> 16).  QEMU's i8257 raises **no
//!   PIC interrupt**, so completion is polled (status `0x08` bit 0 = ch1 TC).
//!
//! # Purity
//!
//! The parameter math (time constant, rate words, DMA bytes, mode byte) is pure
//! and host-side unit-testable via `#[path]` include.  The I/O-port writes and
//! the DMA setup are gated `#[cfg(not(feature = "std"))]` — the `std` feature is
//! how `interp.rs` / `mouse.rs` split kernel-vs-host code; wasm-test defines
//! `std`.
#![allow(dead_code)] // host-test (`std`) context cfg's out the I/O paths

// ── I/O ports (base 0x220) ────────────────────────────────────────────────────

pub const SB_IOBASE: u16 = 0x220;

/// Mixer register address (write only).
pub const MIXER_ADDR: u16 = SB_IOBASE + 0x04; // 0x224
/// Mixer data (read/write).
pub const MIXER_DATA: u16 = SB_IOBASE + 0x05; // 0x225
/// DSP reset (write; reads always 0xFF).
pub const DSP_RESET: u16 = SB_IOBASE + 0x06;  // 0x226
/// DSP read data (read only).
pub const DSP_READ: u16 = SB_IOBASE + 0x0A;   // 0x22A
/// DSP write command/data (write) / write-buffer status bit7 (read).
pub const DSP_WRITE: u16 = SB_IOBASE + 0x0C;  // 0x22C
/// Read-buffer status bit7 (read) + 8-bit IRQ ack.
pub const DSP_STATUS: u16 = SB_IOBASE + 0x0E; // 0x22E

// ── DSP commands ──────────────────────────────────────────────────────────────

/// Speaker on.
pub const CMD_SPK_ON: u8 = 0xD1;
/// Speaker off.
pub const CMD_SPK_OFF: u8 = 0xD3;
/// 8-bit PCM output, auto-initialize (continuous, ring buffer).
pub const CMD_8BIT_AUTOINIT: u8 = 0x1C;
/// 8-bit PCM output, single-cycle.
pub const CMD_8BIT_SINGLE: u8 = 0x14;
/// Set block transfer size (2 bytes, lo-hi little-endian) for auto-init.
pub const CMD_SET_BLOCK: u8 = 0x48;
/// Set time constant (1 byte): `TC = 256 − ceil(1000000 / rate)`.
pub const CMD_SET_RATE_TC: u8 = 0x40;
/// Set exact output sample rate (DSP4; 2 bytes, hi-lo BIG-endian).
pub const CMD_SET_RATE: u8 = 0x41;
/// Exit 8-bit auto-init mode.
pub const CMD_EXIT_AUTOINIT: u8 = 0xDA;
/// Query DSP version (read 0x22A twice: major then minor).
pub const CMD_VERSION: u8 = 0xE1;

// ── ISA DMA channel 1 (QEMU i8257) ────────────────────────────────────────────

/// ch1 address (low byte when flip-flop=0, high when 1).
pub const DMA_ADDR: u16 = 0x02;
/// ch1 count (write N−1).
pub const DMA_COUNT: u16 = 0x03;
/// DMA command (write) / status (read).  Status bit layout (verified against
/// QEMU `hw/dma/i8257.c`): bits 0-3 = terminal-count for channels 0-3, bits
/// 4-7 = DREQ for channels 0-3.  Channel 1 (8-bit playback) therefore uses
/// **TC = bit 1** and **DREQ = bit 5** — reading the register returns the value
/// and clears the TC bits (DREQ is preserved).
pub const DMA_STATUS: u16 = 0x08;
/// ch1 terminal-count bit in the DMA status register (bit 1).
pub const DMA_STAT_TC_CH1: u8 = 0x02;
/// ch1 DREQ bit in the DMA status register (bit 5).
pub const DMA_STAT_DREQ_CH1: u8 = 0x20;
/// Single mask: bit2 = set/clear, bits1-0 = channel.  0x05 = mask ch1,
/// 0x01 = unmask ch1.
pub const DMA_MASK: u16 = 0x0A;
/// ch1 mode register.
pub const DMA_MODE: u16 = 0x0B;
/// Clear the byte flip-flop (next addr/count writes are low bytes).
pub const DMA_FLIPFLOP: u16 = 0x0C;
/// ch1 page register (= phys_addr bits 16-23).
pub const DMA_PAGE1: u16 = 0x83;
/// ch1 page-**high** register (= phys_addr bits 24-30).  The standard page
/// register only reaches the first 16 MiB; the kernel's BSS (and so this
/// driver's DMA buffer) lives above it, so a buffer at, say, `0x015e_7000`
/// needs this too or the i8257 reads from `0x005e_7000`.  QEMU exposes it at
/// `pageh-base (default 0x480) + 3` (`0x483 & 7` → channel 1); real 16-MiB-
/// limited hardware has no such register and ignores the write.
pub const DMA_PAGEH1: u16 = 0x483;

/// Mode byte: single-mode 8-bit playback (ch1, write=mem→IO, increment).
#[allow(dead_code)]
pub const DMA_MODE_SINGLE: u8 = 0x45;
/// Mode byte: auto-initialize 8-bit playback (ch1, write, increment, autoinit).
pub const DMA_MODE_AUTOINIT: u8 = 0x55;

// ── Pure parameter math ───────────────────────────────────────────────────────
//
// These are the values the I/O sequence writes; computing them is pure and
// host-testable, while the `out`/`in` sequence is kernel-only.

/// The SB16 time-constant byte for `rate` Hz: `TC = 256 − ceil(1000000 / rate)`.
///
/// QEMU then plays `round(1000000 / (256 − TC))` Hz — a ~0.3–1.4% quantization
/// error (the constant is one byte).  For an exact rate use [`rate_words`]
/// (command `0x41`).  Returns 0 for `rate == 0`.
pub fn time_constant(rate: u32) -> u8 {
    if rate == 0 { return 0; }
    // ceil(1000000 / rate)
    let numer = 1_000_000u64;
    let denom = rate as u64;
    let ceil = (numer + denom - 1) / denom;
    // TC = 256 - ceil, clamped to a u8.  A rate below ~4 kHz would want TC > 255;
    // QEMU clamps the rate to 5000–45000 anyway, so saturate at 1 (TC=1 → 255 Hz
    // is inaudible; the caller should reject out-of-range rates).
    if ceil >= 256 { 1 } else { (256 - ceil) as u8 }
}

/// The exact-rate words for command `0x41` (DSP4), **hi byte first**
/// (big-endian).  `44100 → (0xAC, 0x44)`.  Returns `(0, 0)` for `rate == 0`.
pub fn rate_words(rate: u32) -> (u8, u8) {
    if rate == 0 { return (0, 0); }
    let r = rate as u16;
    ((r >> 8) as u8, (r & 0xFF) as u8)
}

/// The little-endian length bytes for a transfer of `n` bytes (command `0x48`
/// block size, or the DMA count which is written as `n − 1`).  Returns
/// `(lo, hi)`.
pub fn len_bytes(n: u32) -> (u8, u8) {
    let v = n as u16;
    ((v & 0xFF) as u8, (v >> 8) as u8)
}

/// The DMA count register value for a transfer of `n` bytes: `n − 1` (the 8237
/// counts down and raises TC on the 0 → 0xFFFF rollover).  Returns `(lo, hi)`.
pub fn dma_count_bytes(n: u32) -> (u8, u8) {
    len_bytes(n.saturating_sub(1))
}

/// The page-register value for a physical address: `phys` bits 16-23.
pub fn dma_page(phys: u64) -> u8 {
    ((phys >> 16) & 0xFF) as u8
}

/// The page-high-register value for a physical address: `phys` bits 24-30
/// (QEMU masks the register to 7 bits).  Zero for addresses below 16 MiB.
pub fn dma_pageh(phys: u64) -> u8 {
    ((phys >> 24) & 0x7F) as u8
}

// ── DMA buffer geometry ───────────────────────────────────────────────────────
//
// The SB16 DMA reads contiguously from `page<<16 | addr`, so the buffer must
// live inside one 64 KiB page.  A 4 KiB buffer is the simplest safe choice: it
// fits any 4 KiB-aligned page and holds ~93 ms at 44.1 kHz (8-bit mono).

/// DMA buffer size in bytes (8-bit mono samples).  4096 = one page.
pub const DMA_BUF_SIZE: usize = 4096;

/// Number of 8-bit samples that fit in [`DMA_BUF_SIZE`].
pub const DMA_BUF_SAMPLES: usize = DMA_BUF_SIZE;

// ── Device state ──────────────────────────────────────────────────────────────

/// The SB16 playback state machine.  Pure (no I/O) so the transitions are
/// host-testable; the I/O side effects live in the kernel wrappers below.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Sb16State {
    /// Has the DSP reset handshake completed?
    initialized: bool,
    /// Is a DMA transfer currently armed (playing)?
    playing: bool,
    /// Current output sample rate (Hz).
    rate: u32,
    /// Physical address of the DMA buffer (for the page register).
    dma_phys: u64,
}

impl Sb16State {
    pub const fn new() -> Self {
        Sb16State {
            initialized: false,
            playing: false,
            rate: 0,
            dma_phys: 0,
        }
    }

    /// Mark the DSP as initialized (after the reset handshake).
    pub fn set_initialized(&mut self, v: bool) { self.initialized = v; }

    /// Is the DSP initialized?
    pub fn initialized(&self) -> bool { self.initialized }

    /// Mark a transfer as armed/disarmed.
    pub fn set_playing(&mut self, v: bool) { self.playing = v; }

    /// Is a transfer armed?
    pub fn playing(&self) -> bool { self.playing }

    /// Set the current sample rate.
    pub fn set_rate(&mut self, rate: u32) { self.rate = rate; }

    /// The current sample rate.
    pub fn rate(&self) -> u32 { self.rate }

    /// Set the DMA buffer's physical address.
    pub fn set_dma_phys(&mut self, phys: u64) { self.dma_phys = phys; }

    /// The DMA buffer's physical address.
    pub fn dma_phys(&self) -> u64 { self.dma_phys }
}

// ── Kernel-only I/O ───────────────────────────────────────────────────────────
//
// Everything below touches an I/O port or the kernel's memory translation, so
// it is gated off in host-test builds (`feature = "std"`).

#[cfg(not(feature = "std"))]
#[inline]
unsafe fn inb(port: u16) -> u8 {
    let val: u8;
    core::arch::asm!(
        "in al, dx",
        out("al") val,
        in("dx") port,
        options(nomem, nostack, preserves_flags)
    );
    val
}

#[cfg(not(feature = "std"))]
#[inline]
unsafe fn outb(port: u16, val: u8) {
    core::arch::asm!(
        "out dx, al",
        in("dx") port,
        in("al") val,
        options(nomem, nostack, preserves_flags)
    );
}

/// A tiny delay (used between the reset writes).  `udelay`-style: spin on the
/// PIT tick would be too coarse; a fixed short spin is enough for the ~5 µs the
/// devkit asks for.
#[cfg(not(feature = "std"))]
#[inline]
unsafe fn udelay(_us: u32) {
    // The reset handshake needs only a few µs.  A short spin loop is enough;
    // QEMU's sb16 latches the reset flag regardless of timing.
    core::hint::spin_loop();
    core::hint::spin_loop();
    core::hint::spin_loop();
    core::hint::spin_loop();
}

/// The kernel-side SB16 state.
// SAFETY: single-core; only host fns / the scheduler pump touch it.
#[cfg(not(feature = "std"))]
static mut STATE: Sb16State = Sb16State::new();

/// Physical address of the low-memory DMA buffer, discovered at boot from the
/// bootloader's memory map (see `kernel_main`).
///
/// QEMU's i8257 **never registers the page-high registers** — every caller of
/// `i8257_dma_init` (piix, ich9, vt82c686, isapc, jazz) passes
/// `high_page_enable = 0`, so `pageh-base = -1` and the ports at `0x480+` do
/// not exist.  The DMA address is therefore hard-capped at 24 bits
/// (`(pageh<<24)|(page<<16)|addr16` with `pageh` stuck at 0): a buffer above
/// 16 MiB is read from a truncated address.  The buffer must live below
/// 16 MiB.  `0` means "no low region found" → playback disabled.
#[cfg(not(feature = "std"))]
static mut DMA_LOW_PHYS: u64 = 0;

/// Set the low-memory DMA buffer's physical address (boot-time memory-map scan).
#[cfg(not(feature = "std"))]
pub fn set_dma_low_phys(phys: u64) { unsafe { DMA_LOW_PHYS = phys; } }

/// The low-memory DMA buffer's physical address (0 = disabled).
#[cfg(not(feature = "std"))]
pub fn dma_low_phys() -> u64 { unsafe { DMA_LOW_PHYS } }

/// The DMA buffer's kernel virtual address: the low physical region seen
/// through the bootloader's physical-memory window.  `None` when no low region
/// was found at boot (playback disabled).
#[cfg(not(feature = "std"))]
fn dma_buf_ptr() -> Option<*mut u8> {
    let phys = unsafe { DMA_LOW_PHYS };
    if phys == 0 { None } else { Some(crate::memory::phys_to_virt(phys)) }
}

/// Reset the DSP and wait for the 0xAA ready byte.  Returns true on success.
#[cfg(not(feature = "std"))]
pub fn reset() -> bool {
    unsafe {
        outb(DSP_RESET, 0x01);
        udelay(5);
        outb(DSP_RESET, 0x00);
        // Poll the read-buffer status until bit 7 is set (data available).
        let mut spins = 0u32;
        loop {
            if inb(DSP_STATUS) & 0x80 != 0 { break; }
            spins += 1;
            if spins > 1_000_000 { return false; } // device absent / hung
        }
        let magic = inb(DSP_READ);
        (*&raw mut STATE).set_initialized(magic == 0xAA);
        magic == 0xAA
    }
}

/// Query the DSP version (major, minor).  QEMU 4.05 → (4, 5).
#[cfg(not(feature = "std"))]
pub fn version() -> (u8, u8) {
    unsafe {
        outb(DSP_WRITE, CMD_VERSION);
        let major = inb(DSP_READ);
        let minor = inb(DSP_READ);
        (major, minor)
    }
}

/// Set the output sample rate using the exact-rate command (`0x41`).
///
/// Wire order is **high byte first**: QEMU's DSP handler for `0x41` reads the two
/// argument bytes with `dsp_get_hilo` (`hw/audio/sb16.c:680`), but `dsp_get_data`
/// pops **last-written-first** (`in2_data[--in_index]`, `sb16.c:407`) while writes
/// append (`sb16.c:982`).  The first byte written is therefore popped *second* and
/// lands in `dsp_get_hilo`'s `hi` variable, so the write order is the reverse of
/// the variable order: writing hi-first decodes `44100 (0xAC44)` correctly, while
/// lo-first would decode it as `0x44AC`.
#[cfg(not(feature = "std"))]
pub fn set_rate(rate: u32) {
    unsafe {
        let (hi, lo) = rate_words(rate);
        outb(DSP_WRITE, CMD_SET_RATE);
        outb(DSP_WRITE, hi);
        outb(DSP_WRITE, lo);
        (*&raw mut STATE).set_rate(rate);
    }
}

/// Turn the speaker on / off.
#[cfg(not(feature = "std"))]
pub fn speaker(on: bool) {
    unsafe { outb(DSP_WRITE, if on { CMD_SPK_ON } else { CMD_SPK_OFF }); }
}

/// Program ISA DMA channel 1 for a single-cycle transfer of `n` bytes from the
/// physical address `phys`.  `n` must be ≤ [`DMA_BUF_SIZE`] and the buffer must
/// be 4 KiB-aligned (one page).
#[cfg(not(feature = "std"))]
unsafe fn dma_program_single(phys: u64, n: u32) {
    outb(DMA_MASK, 0x05);          // mask ch1
    outb(DMA_FLIPFLOP, 0x00);      // clear flip-flop → next writes are low bytes
    outb(DMA_PAGE1, dma_page(phys));   // addr bits 16-23
    // addr bits 24-30: always 0 — the buffer lives below 16 MiB, and QEMU never
    // registers the page-high ports anyway (see `DMA_LOW_PHYS`).
    outb(DMA_PAGEH1, dma_pageh(phys));
    outb(DMA_ADDR, (phys & 0xFF) as u8);
    outb(DMA_ADDR, ((phys >> 8) & 0xFF) as u8);
    let (lo, hi) = dma_count_bytes(n);
    outb(DMA_COUNT, lo);
    outb(DMA_COUNT, hi);
    outb(DMA_MODE, DMA_MODE_SINGLE);
    outb(DMA_MASK, 0x01);          // unmask ch1
}

/// Start an 8-bit single-cycle DMA playback of `n` bytes from the DMA buffer.
///
/// Fills nothing (the caller has already written the samples); programs DMA
/// channel 1 and issues `0x14` followed by the transfer length `n - 1`.  The
/// DSP counts down and raises IRQ/TC at the end.  Returns false if the DSP is
/// not initialized.
///
/// Wire order for the `0x14` length is **high byte first**: QEMU's DSP handler
/// reads it with `dsp_get_lohi`, which takes the *first* byte as the high half
/// (verified against `hw/audio/sb16.c`).  Sending lo-first would decode
/// `4095 (0x0FFF)` as `0xFF0F` — a 64 KiB "block" far past the 4 KiB buffer.
#[cfg(not(feature = "std"))]
pub fn start_single(n: usize) -> bool {
    unsafe {
        if !(*&raw mut STATE).initialized() { return false; }
        if n == 0 || n > DMA_BUF_SIZE { return false; }
        let phys = DMA_LOW_PHYS;
        if phys == 0 { return false; } // no low-memory buffer — playback disabled
        (*&raw mut STATE).set_dma_phys(phys);
        dma_program_single(phys, n as u32);
        // 0x14 = 8-bit PCM output, single-cycle; followed by LEN = n-1 (hi-lo).
        outb(DSP_WRITE, CMD_8BIT_SINGLE);
        let (lo, hi) = dma_count_bytes(n as u32);
        outb(DSP_WRITE, hi);
        outb(DSP_WRITE, lo);
        (*&raw mut STATE).set_playing(true);
        true
    }
}

/// Has the current single-cycle transfer completed?
///
/// QEMU's SB16 signals single-cycle completion by **releasing DREQ**, not by
/// setting the i8257 terminal-count bit: when the block's `left_till_irq` hits
/// 0, `SB_read_DMA` calls `control(s,0)` → `release_DREQ`, which clears the
/// ch1 DREQ bit (status bit 5).  The i8257 TC bit is *not* a usable signal here
/// — `SB_read_DMA` returns `(pos + written) % dma_len`, always `< dma_len`, so
/// `i8257_channel_run`'s `n == dma_len` test never fires.  So "done" = **DREQ
/// (bit 5) cleared**.  Reading the status register does not disturb DREQ.
#[cfg(not(feature = "std"))]
pub fn done() -> bool {
    unsafe {
        if !(*&raw mut STATE).playing() { return true; }
        if inb(DMA_STATUS) & DMA_STAT_DREQ_CH1 == 0 {
            (*&raw mut STATE).set_playing(false);
            true
        } else {
            false
        }
    }
}

// ── Auto-init playback (0x1C) + polled IRQ (E3 epic, Sprint 3) ────────────────
//
// Single-cycle (0x14) proved unreliable under QEMU: the DMA "completes" (DREQ
// releases once) but the i8257 terminal-count never fires, and the refill
// race left the device stuck armed.  Auto-init mode is the standard continuous
// path: the DSP loops the DMA buffer forever, so the guest only has to keep the
// ring fed and ack the per-block IRQ.
//
// Sequence:
//   1. `0x48` + block size (lo-hi) — the DSP's auto-init block length.
//   2. Program DMA ch1 in **auto-init mode** (`0x55`) over the whole buffer.
//   3. `0x1C` — 8-bit PCM output, auto-initialize (continuous).
//   4. The DSP raises **IRQ5** each time it wraps the block.  The IRQ line is
//      NOT wired to the PIC (unmasking IRQ5 at boot starved `calibrate_tsc`,
//      which spins on the PIT tick); instead the pump **polls** the DSP's
//      IRQ-status bit by reading `0x22E` — QEMU's `0x0e` read handler clears
//      `mixer_regs[0x82]` bit 0 and lowers the PIC line, so the read is both
//      the poll and the ack.  The work log records playback runs poll-only fine.

/// Poll the DSP for a pending playback IRQ.
///
/// The block-completion IRQ flag lives in the **mixer register `0x82`** (bit 0
/// = playback IRQ, bit 1 = MIDI IRQ), set by QEMU's `SB_read_DMA` when a block
/// wraps and cleared by reading the DSP read-buffer status port (`0x22E`).  The
/// flag is guest-readable: select mixer register `0x82` via the mixer address
/// port (`0x224`), then read the mixer data port (`0x225`).  Returns true if the
/// DSP signalled a block boundary (playback IRQ pending).
///
/// (The `0x22E` *return value* bit 7 is a different thing — `out_data_len`, the
/// DSP's output-buffer occupancy — not the DMA IRQ flag, so it is not used here.)
#[cfg(not(feature = "std"))]
pub fn poll_irq() -> bool {
    unsafe {
        outb(MIXER_ADDR, 0x82);   // select the IRQ-status mixer register
        inb(MIXER_DATA) & 0x01 != 0  // bit 0 = playback IRQ
    }
}

/// Ack the DSP's playback IRQ by reading the read-buffer status port (`0x22E`).
///
/// QEMU's DSP handler for `0x0e` (read `0x22E`) clears `mixer_regs[0x82]` bit 0
/// and calls `qemu_irq_lower(s->pic)` — so this read both acknowledges the
/// event and deasserts the IRQ line.
#[cfg(not(feature = "std"))]
pub fn ack_irq() {
    unsafe {
        // The read itself is the ack (QEMU lowers the PIC line on this read).
        let _ = inb(DSP_STATUS);
    }
}

/// Program ISA DMA channel 1 for an **auto-initialize** transfer of `n` bytes
/// from the physical address `phys`.  `n` must be ≤ [`DMA_BUF_SIZE`] and the
/// buffer must be 4 KiB-aligned (one page).  The channel loops the buffer
/// forever (address/count reload on terminal count), so the DSP's auto-init
/// mode keeps playing without further guest intervention.
#[cfg(not(feature = "std"))]
unsafe fn dma_program_autoinit(phys: u64, n: u32) {
    outb(DMA_MASK, 0x05);          // mask ch1
    outb(DMA_FLIPFLOP, 0x00);      // clear flip-flop → next writes are low bytes
    outb(DMA_PAGE1, dma_page(phys));   // addr bits 16-23
    // addr bits 24-30: always 0 — the buffer lives below 16 MiB, and QEMU never
    // registers the page-high ports anyway (see `DMA_LOW_PHYS`).
    outb(DMA_PAGEH1, dma_pageh(phys));
    outb(DMA_ADDR, (phys & 0xFF) as u8);
    outb(DMA_ADDR, ((phys >> 8) & 0xFF) as u8);
    let (lo, hi) = dma_count_bytes(n);
    outb(DMA_COUNT, lo);
    outb(DMA_COUNT, hi);
    outb(DMA_MODE, DMA_MODE_AUTOINIT); // ch1, write, increment, auto-init
    outb(DMA_MASK, 0x01);          // unmask ch1
}

/// Start continuous 8-bit auto-init playback of the DMA buffer.
///
/// Sets the block size (`0x48`), programs DMA ch1 in auto-init mode, and issues
/// `0x1C` (8-bit PCM output, auto-initialize).  The DSP loops the buffer
/// forever and raises IRQ5 each wrap; the caller keeps the ring fed and acks
/// the IRQ.  Returns false if the DSP is not initialized or no DMA buffer was
/// found at boot.
#[cfg(not(feature = "std"))]
pub fn start_autoinit(n: usize) -> bool {
    unsafe {
        if !(*&raw mut STATE).initialized() { return false; }
        if n == 0 || n > DMA_BUF_SIZE { return false; }
        let phys = DMA_LOW_PHYS;
        if phys == 0 { return false; } // no low-memory buffer — playback disabled
        (*&raw mut STATE).set_dma_phys(phys);
        // 0x48 = set block size.  QEMU computes `block_size = dsp_get_lohi + 1`
        // (`sb16.c:783`), so the wire value is `n − 1`.  `dsp_get_lohi`
        // (`sb16.c:673`) assigns its *first* `dsp_get_data` pop to `hi` and its
        // second to `lo`, and `dsp_get_data` pops last-written-first
        // (`in2_data[--in_index]`, `sb16.c:407`), so the first byte written is
        // popped second and lands in `lo` — the LOW byte must be written first.
        // (The 8237 DMA count in `dma_program_autoinit` uses a flip-flop, not
        // `dsp_get_data`, so it is unaffected by this LIFO order.)
        outb(DSP_WRITE, CMD_SET_BLOCK);
        let (lo, hi) = len_bytes((n as u32).saturating_sub(1));
        outb(DSP_WRITE, lo);
        outb(DSP_WRITE, hi);
        dma_program_autoinit(phys, n as u32);
        // DIAG (E3): the write-buffer status (0x22C read, bit 7 = "can write")
        // and the rate this driver believes it programmed, printed just before
        // the 0x1C auto-init command — so a wrong pitch can be traced to either
        // the writes not landing or dma_cmd8 ignoring them.
        crate::println!("[audio] pre-0x1C: wbuf_status={:#04x} state_rate={}",
            inb(DSP_WRITE), (*&raw mut STATE).rate());
        // 0x1C = 8-bit PCM output, auto-initialize (continuous, ring buffer).
        outb(DSP_WRITE, CMD_8BIT_AUTOINIT);
        (*&raw mut STATE).set_playing(true);
        true
    }
}

/// Stop continuous playback: exit auto-init, speaker off, mask ch1.
#[cfg(not(feature = "std"))]
pub fn stop_autoinit() {
    unsafe {
        outb(DSP_WRITE, CMD_EXIT_AUTOINIT);
        speaker(false);
        outb(DMA_MASK, 0x05); // mask ch1
        (*&raw mut STATE).set_playing(false);
    }
}

/// Is a DMA transfer currently armed (playing)?
#[cfg(not(feature = "std"))]
pub fn playing_now() -> bool {
    unsafe { (*&raw mut STATE).playing() }
}

/// Stop playback: exit auto-init, speaker off, mask ch1.
#[cfg(not(feature = "std"))]
pub fn stop() {
    unsafe {
        outb(DSP_WRITE, CMD_EXIT_AUTOINIT);
        speaker(false);
        outb(DMA_MASK, 0x05); // mask ch1
        (*&raw mut STATE).set_playing(false);
    }
}

/// Copy `samples` (8-bit unsigned) into the DMA buffer at `offset`.
#[cfg(not(feature = "std"))]
pub fn dma_write(offset: usize, samples: &[u8]) {
    if let Some(ptr) = dma_buf_ptr() {
        unsafe {
            let end = offset.saturating_add(samples.len()).min(DMA_BUF_SIZE);
            let n = end - offset;
            core::ptr::copy_nonoverlapping(samples.as_ptr(), ptr.add(offset), n);
        }
    }
}

/// The DMA buffer's current contents (for tests / debugging).  Empty when no
/// low-memory buffer was found at boot.
#[cfg(not(feature = "std"))]
pub fn dma_buf() -> &'static [u8] {
    // SAFETY: single-core; the buffer is only written by the mixer pump and
    // read here between transfers.  The physical-memory window is a static
    // mapping, so the slice is `'static`.
    match dma_buf_ptr() {
        Some(ptr) => unsafe { core::slice::from_raw_parts(ptr, DMA_BUF_SIZE) },
        None => &[],
    }
}

/// Is the DSP initialized?
#[cfg(not(feature = "std"))]
pub fn initialized() -> bool {
    unsafe { (*&raw mut STATE).initialized() }
}

/// The DMA buffer's physical address (for diagnostics).
#[cfg(not(feature = "std"))]
pub fn dma_phys() -> u64 {
    unsafe { (*&raw mut STATE).dma_phys() }
}

/// Raw DMA status register value (for diagnostics).  Reading clears the TC bits.
#[cfg(not(feature = "std"))]
pub fn dma_status_raw() -> u8 {
    unsafe { inb(DMA_STATUS) }
}

/// Diagnostic: read back the DMA channel-1 count register (low byte first).
/// Clears the flip-flop, then reads count lo and hi.  Returns `(lo, hi)`.
#[cfg(not(feature = "std"))]
pub fn dma_read_count() -> (u8, u8) {
    unsafe {
        outb(DMA_FLIPFLOP, 0x00); // reset flip-flop → low byte first
        let lo = inb(DMA_COUNT);
        let hi = inb(DMA_COUNT);
        (lo, hi)
    }
}

/// Diagnostic: read back the ch1 page (0x83, addr bits 16-23) and page-high
/// (0x483, addr bits 24-30) registers.  Returns `(page, pageh)`.
#[cfg(not(feature = "std"))]
pub fn dma_read_pages() -> (u8, u8) {
    unsafe { (inb(DMA_PAGE1), inb(DMA_PAGEH1)) }
}

/// Diagnostic: the DMA mode register value (read back).  QEMU may not support
/// reading the mode register; returns whatever 0x0B reads.
#[cfg(not(feature = "std"))]
pub fn dma_read_mode() -> u8 {
    unsafe { inb(DMA_MODE) }
}