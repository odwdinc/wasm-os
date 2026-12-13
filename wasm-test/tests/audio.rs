//! Host-side unit tests for the kernel audio driver (E3 epic, Sprint 1 —
//! docs/E3_Audio_Agile_plan.md).
//!
//! `kernel/src/drivers/audio.rs` is included directly via `#[path]` — the same
//! trick `wasm-test/tests/gamepad.rs` uses — so these tests exercise the real
//! kernel code.  The pure state machines (`ToneState`, `PcmRing`) have no kernel
//! deps; the `static mut` wrappers and I/O-port writes are the kernel coupling
//! and are not exercised here.
//!
//! Run: cd wasm-test && cargo test --test audio

#[path = "../../kernel/src/drivers/audio.rs"]
mod audio;

use audio::{ToneState, PcmRing, PCM_CAPACITY, PCM_DEFAULT_RATE};

// ── Tone divisor math ────────────────────────────────────────────────────────

#[test]
fn divisor_matches_pit_base_clock() {
    // divisor = round(1193182 / freq), clamped to [60, 0xFFFF].
    assert_eq!(ToneState::divisor(440), 2712);   // A4
    assert_eq!(ToneState::divisor(262), 4554);   // C4
    assert_eq!(ToneState::divisor(1193), 1000);  // 1 kHz
    assert_eq!(ToneState::divisor(0), 0);        // silent
}

#[test]
fn divisor_is_clamped_to_hardware_range() {
    // A very high frequency would want a tiny divisor; clamp to PIT_DIV_MIN.
    assert_eq!(ToneState::divisor(20_000), 60);
    // A very low frequency would want a huge divisor; clamp to 0xFFFF.
    assert_eq!(ToneState::divisor(10), 0xFFFF);
    // The clamp bounds themselves.
    assert!(ToneState::divisor(1) <= 0xFFFF);
    assert!(ToneState::divisor(1) >= 60);
}

#[test]
fn tone_state_set_freq_and_stop() {
    let mut t = ToneState::new();
    assert!(!t.on());
    assert_eq!(t.freq(), 0);

    let d = t.set_freq(440);
    assert!(t.on());
    assert_eq!(t.freq(), 440);
    assert_eq!(d, 2712);

    t.stop();
    assert!(!t.on());
    assert_eq!(t.freq(), 0);
    // stop() clears the deadline too.
    assert!(!t.deadline_passed(9_999_999));
}

#[test]
fn tone_deadline_logic() {
    let mut t = ToneState::new();
    t.set_freq(440);
    // No deadline: never auto-stops.
    assert!(!t.deadline_passed(9_999_999));

    t.set_stop_at(100);
    assert!(!t.deadline_passed(99));
    assert!(t.deadline_passed(100));
    assert!(t.deadline_passed(101));

    // stop() clears the deadline.
    t.stop();
    assert!(!t.deadline_passed(9_999_999));
}

// ── PCM ring ─────────────────────────────────────────────────────────────────

#[test]
fn pcm_push_pop_fifo() {
    let mut r = PcmRing::new();
    assert!(r.is_empty());
    assert_eq!(r.len(), 0);

    assert!(r.push(1));
    assert!(r.push(2));
    assert!(r.push(-3));
    assert_eq!(r.len(), 3);

    assert_eq!(r.pop(), Some(1));
    assert_eq!(r.pop(), Some(2));
    assert_eq!(r.pop(), Some(-3));
    assert_eq!(r.pop(), None);
    assert!(r.is_empty());
}

#[test]
fn pcm_ring_full_drops_newest() {
    let mut r = PcmRing::new();
    for i in 0..PCM_CAPACITY {
        assert!(r.push(i as i16), "slot {i}");
    }
    assert_eq!(r.len(), PCM_CAPACITY);
    // One more must be refused (drop-newest), not overwrite.
    assert!(!r.push(9999));
    assert_eq!(r.len(), PCM_CAPACITY);
    // The first sample is still the oldest.
    assert_eq!(r.pop(), Some(0));
}

#[test]
fn pcm_drain_bulk() {
    let mut r = PcmRing::new();
    for i in 0..100 {
        assert!(r.push(i as i16));
    }
    let mut out = [0i16; 40];
    assert_eq!(r.drain(&mut out), 40);
    assert_eq!(out[0], 0);
    assert_eq!(out[39], 39);
    assert_eq!(r.len(), 60);

    // Drain more than remains.
    let mut out2 = [0i16; 200];
    assert_eq!(r.drain(&mut out2), 60);
    assert_eq!(out2[0], 40);
    assert_eq!(out2[59], 99);
    assert!(r.is_empty());
}

#[test]
fn pcm_clear_resets() {
    let mut r = PcmRing::new();
    for i in 0..50 { r.push(i as i16); }
    assert_eq!(r.len(), 50);
    r.clear();
    assert!(r.is_empty());
    assert_eq!(r.pop(), None);
    // Still usable after clear.
    assert!(r.push(7));
    assert_eq!(r.pop(), Some(7));
}

#[test]
fn pcm_ring_wrap_around() {
    // Push past the capacity boundary so indices wrap, then drain.
    let mut r = PcmRing::new();
    let mut expected = 0i16;
    for _ in 0..(PCM_CAPACITY * 2) {
        if r.push(expected) {
            expected = expected.wrapping_add(1);
        }
    }
    // Ring is full; drain it all and verify FIFO order.
    let mut out = vec![0i16; PCM_CAPACITY];
    assert_eq!(r.drain(&mut out), PCM_CAPACITY);
    assert_eq!(out[0], 0);
    assert_eq!(out[PCM_CAPACITY - 1], (PCM_CAPACITY - 1) as i16);
    assert!(r.is_empty());
}

#[test]
fn pcm_default_rate_is_44100() {
    assert_eq!(PCM_DEFAULT_RATE, 44_100);
}