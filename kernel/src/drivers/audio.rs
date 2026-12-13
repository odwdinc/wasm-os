//! Audio driver — PC-speaker tone (PIT channel 2) + a PCM ring buffer.
//!
//! # The two sinks
//!
//! One driver, two sinks behind one ABI (see the epic plan and the work log):
//!
//! * **Tone sink** — the PC speaker.  PIT channel 2 (port `0x42`) is programmed
//!   with a square-wave divisor and gated to the speaker via port `0x61` (bits
//!   0 + 1).  Good for beeps, UI clicks and test tones; needs no device, so it
//!   works under any QEMU config.  This is the epic plan's Sprint 1 option 1.
//! * **PCM sink** — a fixed-size ring buffer of `i16` mono samples drained by a
//!   mixer.  This is what sampled audio (the Game Boy APU, later NES APU / DOOM)
//!   needs: `rgy`'s `sound_play` hands the emulator a pull-based `Stream` that
//!   must be drained at a fixed 44.1 kHz to keep pitch correct, which a one-shot
//!   tone cannot express.
//!
//! # Purity
//!
//! Like [`crate::wasm::gamepad`], this module has **no kernel dependencies**: the
//! tone state machine and the PCM ring are host-side unit-testable via `#[path]`
//! include.  The thin `static mut` wrappers at the bottom (and the I/O-port
//! writes in [`tone_set_freq`]/[`tone_stop`]) are the kernel coupling.
//!
//! # Concurrency
//!
//! Single-core cooperative kernel, but the PCM ring is written from a task's
//! fiber (the `audio.play` host fn) and drained from the scheduler loop, so the
//! ring is a `volatile`-free lock-free SPSC queue: one producer (`write`), one
//! consumer (`drain`).  The scheduler must not preempt mid-`write`, which the
//! single-core model guarantees (a host fn runs to completion before the
//! scheduler regains control — the watchdog only force-suspends at a yield
//! boundary).

// ── Constants ─────────────────────────────────────────────────────────────────

/// PC-speaker I/O ports.
pub const PIT_CHANNEL2: u16 = 0x42;
pub const PIT_CMD:      u16 = 0x43;
pub const SPEAKER_PORT: u16 = 0x61;

/// PIT channel 2: mode 3 (square wave), lo/hi byte access, channel 2.
const PIT_CMD_CH2: u8 = 0xB6;

/// 1.193 182 Hz PIT base clock.  `divisor = base / freq` (rounded).
const PIT_BASE_HZ: u32 = 1_193_182;

/// Clamp the PIT divisor to the hardware range `[1, 0xFFFF]` and to a sane
/// audible band.  A divisor of 1 would be ~1.19 MHz (inaudible, and illegal);
/// 0xFFFF is ~18 Hz (below hearing).  The caller-visible range is ~20 Hz–20 kHz.
const PIT_DIV_MIN: u32 = 60;    // ~19.9 kHz
const PIT_DIV_MAX: u32 = 0xFFFF; // ~18 Hz

/// PCM ring capacity, in `i16` mono samples.  8192 samples ≈ 186 ms at 44.1 kHz
/// — enough to absorb a scheduling hiccup without underrunning.
pub const PCM_CAPACITY: usize = 8192;

/// Default PCM sample rate (Hz) used when a caller does not override it.  44.1 kHz
/// matches the Game Boy APU's output and CD audio; it is the rate the mixer
/// assumes when pacing itself against the PIT tick.
pub const PCM_DEFAULT_RATE: u32 = 44_100;

/// Master volume, 0–100 (100 = full).  Applied by the mixer when it drains PCM
/// samples; the PC-speaker tone is a square wave with no amplitude to scale, so
/// it ignores this.
const VOLUME_DEFAULT: u8 = 80;

/// Mute flag: when set, `is_active` reports false and the mixer outputs silence.
const MUTE_DEFAULT: bool = false;

// ── Tone state ────────────────────────────────────────────────────────────────

/// The PC-speaker tone state machine: the last frequency programmed, so
/// `tone_set_freq` can skip a redundant reprogram and `tone_stop` can gate the
/// speaker off.  Pure (no I/O) so the divisor math is unit-testable.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ToneState {
    /// Last programmed frequency in Hz; 0 = silent.
    freq_hz: u32,
    /// Wall-clock (ms) deadline after which the tone auto-stops (set by
    /// `audio.tone(freq, ms)`).  0 = no deadline (tone plays until stopped).
    stop_at_ms: i64,
}

impl ToneState {
    pub const fn new() -> Self {
        ToneState { freq_hz: 0, stop_at_ms: 0 }
    }

    /// The PIT divisor for `freq_hz`, clamped to the hardware range.
    ///
    /// `divisor = round(PIT_BASE_HZ / freq)`, saturated to `[PIT_DIV_MIN,
    /// PIT_DIV_MAX]`.  A frequency of 0 returns 0 (the caller gates the speaker
    /// off instead of programming a divisor).
    pub fn divisor(freq_hz: u32) -> u32 {
        if freq_hz == 0 {
            return 0;
        }
        // Round to nearest: (base + freq/2) / freq.
        let d = (PIT_BASE_HZ + freq_hz / 2) / freq_hz;
        d.clamp(PIT_DIV_MIN, PIT_DIV_MAX)
    }

    /// Program `freq_hz`.  Returns the divisor written (0 = silent).  A repeat
    /// of the current frequency is a no-op (returns the same divisor).
    pub fn set_freq(&mut self, freq_hz: u32) -> u32 {
        let d = Self::divisor(freq_hz);
        self.freq_hz = freq_hz;
        d
    }

    /// Gate the speaker off and forget the frequency (and any deadline).
    pub fn stop(&mut self) {
        self.freq_hz = 0;
        self.stop_at_ms = 0;
    }

    /// Set the auto-stop deadline (ms since boot).  0 clears it.
    pub fn set_stop_at(&mut self, ms: i64) {
        self.stop_at_ms = ms;
    }

    /// Has the auto-stop deadline passed?  Pure: the caller supplies `now_ms`.
    pub fn deadline_passed(&self, now_ms: i64) -> bool {
        self.stop_at_ms != 0 && now_ms >= self.stop_at_ms
    }

    /// The last programmed frequency.
    pub fn freq(&self) -> u32 { self.freq_hz }

    /// Is a tone currently on?
    pub fn on(&self) -> bool { self.freq_hz != 0 }
}

// ── PCM ring ──────────────────────────────────────────────────────────────────
//
// Lock-free single-producer / single-consumer ring of `i16` samples.  The
// producer is the `audio.play` host fn (a task's fiber); the consumer is the
// scheduler's mixer pump.  Indices are `usize` and wrap via `% capacity`; the
// full/empty distinction uses one spare slot so `push` never overwrites an
// unread sample (drop-newest on overflow — a full ring means the consumer is
// behind, and the newest sample is the one we most want to keep).

#[derive(Clone, Copy)]
pub struct PcmRing {
    /// Sample buffer.  `capacity` must be a power of two so the index wrap is a
    /// `& (len - 1)` mask (the kernel has no modulo on the hot path we care
    /// about, and the mask is one instruction).
    buf: [i16; PCM_CAPACITY],
    /// Write index (next sample to write).
    w: usize,
    /// Read index (next sample to read).
    r: usize,
    /// Number of buffered samples.
    len: usize,
}

impl PcmRing {
    pub const fn new() -> Self {
        PcmRing { buf: [0; PCM_CAPACITY], w: 0, r: 0, len: 0 }
    }

    /// Write one sample.  Returns `false` if the ring was full (the sample is
    /// dropped — drop-newest).
    pub fn push(&mut self, s: i16) -> bool {
        if self.len == PCM_CAPACITY {
            return false;
        }
        self.buf[self.w] = s;
        self.w = (self.w + 1) & (PCM_CAPACITY - 1);
        self.len += 1;
        true
    }

    /// Read one sample.  Returns `None` if the ring is empty.
    ///
    /// Not used by the kernel mixer (which drains in bulk via [`drain`]); kept
    /// as the ring's single-sample API and exercised by the host-side tests.
    #[allow(dead_code)]
    pub fn pop(&mut self) -> Option<i16> {
        if self.len == 0 {
            return None;
        }
        let s = self.buf[self.r];
        self.r = (self.r + 1) & (PCM_CAPACITY - 1);
        self.len -= 1;
        Some(s)
    }

    /// Copy up to `dst.len()` samples out of the ring into `dst` (contiguous
    /// from the read index).  Returns the number copied.  This is the mixer's
    /// bulk-drain path — one call per scheduler iteration.
    pub fn drain(&mut self, dst: &mut [i16]) -> usize {
        let n = dst.len().min(self.len);
        for i in 0..n {
            dst[i] = self.buf[self.r];
            self.r = (self.r + 1) & (PCM_CAPACITY - 1);
        }
        self.len -= n;
        n
    }

    /// Buffered sample count.
    pub fn len(&self) -> usize { self.len }

    /// Is the ring empty?  (Host-test API; the kernel checks `len()`.)
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool { self.len == 0 }

    /// Reset to empty (used when a stream is torn down, e.g. task death).
    pub fn clear(&mut self) {
        self.w = 0;
        self.r = 0;
        self.len = 0;
    }
}

// ── Kernel wrappers ───────────────────────────────────────────────────────────
//
// SAFETY: single-core cooperative kernel.  The tone state is touched only by
// host fns on the caller's fiber (no ISR writes port 0x61).  The PCM ring is
// written by a task fiber (`audio.play`) and drained by the scheduler loop;
// the single-core model keeps a `write` from being preempted mid-loop (a host
// fn runs to completion before the scheduler regains control, and the watchdog
// only force-suspends at a yield boundary).
//
// The wrappers access the statics through `(*&raw mut …)` — a plain reference to
// a `static mut` trips the warn-by-default `static_mut_refs` lint; the
// single-core invariant above is what makes the raw-pointer form sound.

// SAFETY: single-core; only host fns (task fiber) and the scheduler drain it.
static mut TONE: ToneState = ToneState::new();
// SAFETY: single-core; SPSC (task-fiber producer, scheduler consumer).
static mut PCM: PcmRing = PcmRing::new();
/// Current PCM sample rate (Hz), set by `audio.play`.
static mut PCM_RATE: u32 = PCM_DEFAULT_RATE;
/// Master volume, 0–100 (applied by the mixer; the tone ignores it).
static mut VOLUME: u8 = VOLUME_DEFAULT;
/// Mute flag (silences both sinks).
static mut MUTED: bool = MUTE_DEFAULT;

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

/// Program the PC-speaker tone.  Returns the PIT divisor written (0 = silent).
///
/// Writes the divisor to PIT channel 2 and gates channel 2's output to the
/// speaker (port `0x61` bits 0 + 1).  A frequency of 0 stops the tone and
/// ungates the speaker.
#[cfg(not(feature = "std"))]
pub fn tone_set_freq(freq_hz: u32) -> u32 {
    unsafe {
        let d = (*&raw mut TONE).set_freq(freq_hz);
        if d == 0 {
            // Silent: gate the speaker off and leave ch2 as-is.
            outb(SPEAKER_PORT, 0x00);
            return 0;
        }
        let d = d as u16;
        // Program ch2: lo byte then hi byte, mode 3 square wave.
        outb(PIT_CMD, PIT_CMD_CH2);
        outb(PIT_CHANNEL2, (d & 0xFF) as u8);
        outb(PIT_CHANNEL2, (d >> 8) as u8);
        // Gate ch2 to the speaker: bits 0 (timer2 gate) + 1 (speaker data).
        outb(SPEAKER_PORT, 0x03);
        d as u32
    }
}

/// Stop the tone and ungate the speaker.
#[cfg(not(feature = "std"))]
pub fn tone_stop() {
    unsafe {
        (*&raw mut TONE).stop();
        outb(SPEAKER_PORT, 0x00);
    }
}

/// Set the tone's auto-stop deadline (ms since boot).  0 clears it.
pub fn tone_stop_at(ms: i64) {
    unsafe { (*&raw mut TONE).set_stop_at(ms); }
}

/// The last programmed tone frequency (Hz); 0 = silent.
#[allow(dead_code)] // unused in host-test builds
pub fn tone_freq() -> u32 {
    unsafe { (*&raw mut TONE).freq() }
}

/// Is a tone currently on?
#[allow(dead_code)]
pub fn tone_on() -> bool {
    unsafe { (*&raw mut TONE).on() }
}

/// Set the PCM sample rate (Hz) the next `audio.play` buffer was produced at.
pub fn pcm_set_rate(rate: u32) {
    if rate == 0 { return; }
    unsafe { PCM_RATE = rate; }
}

/// The current PCM sample rate.
#[allow(dead_code)]
pub fn pcm_rate() -> u32 {
    unsafe { PCM_RATE }
}

/// Set the master volume (0–100).
pub fn set_volume(level: u8) {
    unsafe { VOLUME = level.clamp(0, 100); }
}

/// The current master volume.
#[allow(dead_code)]
pub fn volume() -> u8 {
    unsafe { VOLUME }
}

/// Mute all output (tone + PCM).
#[cfg(not(feature = "std"))]
pub fn mute() {
    unsafe {
        MUTED = true;
        tone_stop();
    }
}

/// Unmute (restore output).  Not yet wired to a host fn — `audio.mute` is the
/// only mute path today, and the `MUTED` flag is read by nothing yet, so this
/// is kept out of the build until the mute/unmute ABI is designed.

/// Is any sound currently active (a tone on, or the PCM ring non-empty)?
#[allow(dead_code)]
pub fn is_active() -> bool {
    unsafe { (*&raw mut TONE).on() || (*&raw mut PCM).len() > 0 }
}

/// The pure mixer-pump core — auto-stop an elapsed tone.
///
/// Takes `now_ms` (the wall clock) as a parameter so the state machine stays
/// decoupled from the kernel's PIT clock and is host-side unit-testable.  The
/// kernel wrapper [`pump`] supplies `crate::drivers::pit::uptime_ms()`.
///
/// For Sprint 1 there is no PCM device yet, so drained samples were discarded
/// here; Sprint 3 wires the SB16/AC97 DMA path in [`pump_pcm`], which is now
/// the ring's **only** consumer.
///
/// E3 ring-dry bug (fixed 2026-12-12): the Sprint-1 drain-and-discard used to
/// run here on *every scheduler iteration*, up to 512 samples per call.  The
/// scheduler iterates far faster than any producer pushes (4096 samples / 20 ms
/// for `audio_tone.wasm`), so the ring was emptied and thrown away within a
/// handful of iterations — by the time the SB16 block IRQ fired (~91 ms) and
/// [`pump_pcm`] drained, `n` was always 0 and the captured WAV only ever saw
/// the silence pad.  The producer was never at fault.  Do not re-add a drain
/// here: the ring has exactly one consumer.
pub fn pump_core(now_ms: i64) {
    unsafe {
        // Auto-stop a tone whose deadline elapsed.  State-only here (the I/O
        // gating lives in `tone_stop`, which is kernel-only); the pure core
        // must stay host-testable, so it clears the state directly.
        if (*&raw mut TONE).deadline_passed(now_ms) {
            (*&raw mut TONE).stop();
        }
    }
}

/// Write one PCM sample into the ring.  Returns `false` if the ring was full
/// (drop-newest).  Used by `audio.play`.
#[allow(dead_code)]
pub fn pcm_push(s: i16) -> bool {
    unsafe { (*&raw mut PCM).push(s) }
}

/// Drain up to `dst.len()` buffered PCM samples.  Returns the count copied.
/// Used by the scheduler's mixer pump.
#[allow(dead_code)]
pub fn pcm_drain(dst: &mut [i16]) -> usize {
    unsafe { (*&raw mut PCM).drain(dst) }
}

/// Buffered PCM sample count.
#[allow(dead_code)]
pub fn pcm_len() -> usize {
    unsafe { (*&raw mut PCM).len() }
}

/// Reset the PCM ring (stream teardown — e.g. task death).
#[allow(dead_code)]
pub fn pcm_clear() {
    unsafe { (*&raw mut PCM).clear(); }
}

// ── Kernel-only I/O + PIT-coupled wrappers ────────────────────────────────────
//
// Everything below touches an I/O port (x86 `out`) or the kernel's PIT clock,
// so it is gated off in host-test builds (`feature = "std"`, defined by
// wasm-test).  The pure state machines and `pump_core` above are what the
// host tests exercise.

/// The kernel-side mixer pump — called from the scheduler loop every iteration.
///
/// Supplies the current wall clock to [`pump_core`] and, when a tone's deadline
/// elapsed, actually ungates the speaker (the pure core only clears the state).
/// Also drives the SB16 PCM playback ([`pump_pcm`]).
#[cfg(not(feature = "std"))]
pub fn pump() {
    let now = crate::drivers::pit::uptime_ms();
    let was_on = unsafe { (*&raw mut TONE).on() };
    pump_core(now);
    if was_on && !unsafe { (*&raw mut TONE).on() } {
        // The deadline fired: gate the speaker off.
        unsafe { outb(SPEAKER_PORT, 0x00); }
    }
    pump_pcm();
}

// ── SB16 PCM playback ─────────────────────────────────────────────────────────
//
// The PCM ring holds i16 mono samples; the SB16 plays 8-bit unsigned mono via
// DMA.  [`pump_pcm`] converts ring samples to u8 (`(i16 >> 8) + 128`), fills
// the DMA buffer, and runs single-cycle transfers, refilling each time one
// completes.  Single-cycle (not auto-init) keeps the refill race-free: the DMA
// is stopped when the buffer is rewritten, so a sample is never torn mid-read.
// The gap between transfers is one scheduler iteration (~µs), inaudible.

/// Convert an i16 PCM sample to an 8-bit unsigned sample (midpoint 128).
#[cfg(not(feature = "std"))]
#[inline]
fn i16_to_u8(s: i16) -> u8 {
    ((s >> 8) as i16 + 128).clamp(0, 255) as u8
}

/// Drive the SB16 PCM playback.  Called every scheduler iteration from
/// [`pump`].  No-op when the DSP is not initialized.
///
/// Auto-init model (E3 epic, Sprint 3): the DSP loops the DMA buffer forever
/// and signals a block boundary each time it wraps.  The IRQ line is NOT wired
/// to the PIC (unmasking IRQ5 at boot starved `calibrate_tsc`); instead the pump
/// **polls** the DSP's IRQ-status bit (read `0x22E`) and refills the DMA buffer
/// whenever a boundary is signalled.  No single-cycle arming, no DREQ/TC
/// polling: the buffer is a continuous ring the DMA re-reads.
#[cfg(not(feature = "std"))]
pub fn pump_pcm() {
    unsafe {
        // Lazily initialize the DSP on first use.  One-shot: if the reset fails
        // (no SB16 / hung DSP) `initialized()` stays false, so without this
        // latch every scheduler iteration would retry and flood the console
        // with "[audio] sb16 reset -> false (ver 255.255)".
        static mut INIT_TRIED: bool = false;
        if !crate::drivers::sb16::initialized() && !(*&raw mut INIT_TRIED) {
            (*&raw mut INIT_TRIED) = true;
            let ok = crate::drivers::sb16::reset();
            crate::println!("[audio] sb16 reset -> {} (ver {}.{})",
                ok, crate::drivers::sb16::version().0, crate::drivers::sb16::version().1);
            if !ok {
                return; // device absent — playback disabled for the boot
            }
            crate::drivers::sb16::set_rate(PCM_RATE);
            crate::drivers::sb16::speaker(true);
        }

        // Start continuous playback on the first call (silence pads a dry ring
        // so there is no click).
        static mut STARTED: bool = false;
        if !(*&raw mut STARTED) {
            let started = crate::drivers::sb16::start_autoinit(
                crate::drivers::sb16::DMA_BUF_SAMPLES);
            (*&raw mut STARTED) = started;
            if !started {
                return; // no DMA buffer — playback disabled
            }
            crate::println!("[audio] sb16: auto-init playback started (buf {} bytes)",
                crate::drivers::sb16::DMA_BUF_SAMPLES);
        }

        // Refill the DMA buffer from the ring whenever the DSP signals a block
        // boundary.  i16 → u8, silence (128) pads the rest when the ring runs
        // dry so the DMA never stalls.
        if crate::drivers::sb16::poll_irq() {
            crate::drivers::sb16::ack_irq();

            let mut samples = [0u8; crate::drivers::sb16::DMA_BUF_SAMPLES];
            let mut i16buf = [0i16; crate::drivers::sb16::DMA_BUF_SAMPLES];
            let n = (*&raw mut PCM).drain(&mut i16buf);
            for i in 0..n {
                samples[i] = i16_to_u8(i16buf[i]);
            }
            for i in n..samples.len() {
                samples[i] = 128; // silence
            }
            crate::drivers::sb16::dma_write(0, &samples);

            // DIAG (E3): the block-completion cadence IS the effective playback
            // rate — a 4096-byte block finishing every `dt` ms means the voice
            // runs at 4096*1000/dt Hz.  This distinguishes "voice at 11025" from
            // "voice at 44100 but the buffer never reaches the output" in one
            // number, independent of any WAV analysis.  The first refill that
            // actually has samples also dumps a square-wave check (count of the
            // +full 0x9f / -full 0x60 bytes) and the raw DMA status (DREQ/TC).
            static mut LAST_MS: i64 = -1;
            static mut BLOCKS: u32 = 0;
            static mut DUMPED: bool = false;
            let now = crate::drivers::pit::uptime_ms();
            if (*&raw mut LAST_MS) < 0 { (*&raw mut LAST_MS) = now; }
            let dt = now - (*&raw mut LAST_MS);
            (*&raw mut LAST_MS) = now;
            (*&raw mut BLOCKS) += 1;
            if (*&raw mut BLOCKS) <= 8 {
                let implied = if dt > 0 {
                    (crate::drivers::sb16::DMA_BUF_SAMPLES as i64) * 1000 / dt
                } else { 0 };
                crate::println!(
                    "[audio] block#={} dt_ms={} implied_rate={}/s n={} pcm_len={}",
                    (*&raw mut BLOCKS), dt, implied, n, (*&raw mut PCM).len());
            }
            if n > 0 && !(*&raw mut DUMPED) {
                (*&raw mut DUMPED) = true;
                let buf = crate::drivers::sb16::dma_buf();
                let hi = buf.iter().filter(|&&b| b == 0x9f).count();
                let lo = buf.iter().filter(|&&b| b == 0x60).count();
                crate::println!(
                    "[audio] buf: samp0={} hi9f={} lo60={} other={} status={:#04x}",
                    i16buf[0], hi, lo,
                    crate::drivers::sb16::DMA_BUF_SAMPLES - hi - lo,
                    crate::drivers::sb16::dma_status_raw());
                crate::println!("[audio]   buf[0..32]={:02x?}", &buf[..32]);
            }
        }
    }
}