//! Host-side tests for the E6-epic system drivers: the CMOS RTC decode, the
//! keyboard auto-repeat state machine, and the cursor-speed scale.
//!
//! Includes the real kernel modules via `#[path]` (the same trick
//! `keyboard_routing.rs` uses) — the hardware paths (port I/O, the pump) are
//! cfg'd out of the `std` context, so only the pure logic is exercised here;
//! the live paths are covered by the QEMU checks (`date` shell command, the
//! settings window).
//!
//! Run: cd wasm-test && cargo test --test sys

#[path = "../../kernel/src/drivers/keyboard.rs"]
mod keyboard;
#[path = "../../kernel/src/drivers/mouse.rs"]
mod mouse;
#[path = "../../kernel/src/drivers/rtc.rs"]
mod rtc;

use serial_test::serial;

// ── RTC decode ────────────────────────────────────────────────────────────────

/// A fake CMOS: `regs[reg]` for every register read.
fn fake_cmos(regs: &[(u8, u8)]) -> impl FnMut(u8) -> u8 + '_ {
    move |reg| regs.iter().find(|&&(r, _)| r == reg).map(|&(_, v)| v).unwrap_or(0)
}

#[test]
fn rtc_binary_mode_decodes_fields() {
    // Register B: DM=1 (binary), HR24=1 (24-hour) → 0x06.
    // 2026-12-14 14:45:30, Monday(1).
    let mut rd = fake_cmos(&[
        (0x00, 30), // sec
        (0x02, 45), // min
        (0x04, 14), // hour (24h)
        (0x06, 1),  // dow
        (0x07, 14), // mday
        (0x08, 12), // mon
        (0x09, 26), // year (2000-based)
        (0x0B, 0x06), // reg B: DM=1, HR24=1
    ]);
    let t = rtc::decode(&mut rd);
    assert_eq!(
        t,
        rtc::RtcTime { sec: 30, min: 45, hour: 14, mday: 14, mon: 12, year: 2026, dow: 1, valid: true }
    );
}

#[test]
fn rtc_bcd_mode_converts_digits() {
    // Register B DM=0 → BCD; HR24=1 → 24-hour.  Same instant: 0x30=30,
    // 0x45=45, 0x14=14, 0x12=12 (Dec), 0x26=26.
    let mut rd = fake_cmos(&[
        (0x00, 0x30),
        (0x02, 0x45),
        (0x04, 0x14),
        (0x06, 0x01),
        (0x07, 0x14),
        (0x08, 0x12),
        (0x09, 0x26),
        (0x0B, 0x02), // reg B: DM=0 (BCD), HR24=1
    ]);
    let t = rtc::decode(&mut rd);
    assert_eq!(t.hour, 14);
    assert_eq!(t.min, 45);
    assert_eq!(t.sec, 30);
    assert_eq!(t.mon, 12);
    assert_eq!(t.year, 2026);
    assert!(t.valid);
}

#[test]
fn rtc_12hour_pm_fixup() {
    // 12-hour BCD mode (reg B = 0x00): bit 7 = PM, digits 1–12.
    // 1 PM: 0x81 → 13.
    let mut rd = fake_cmos(&[(0x04, 0x81), (0x09, 26), (0x0B, 0x00)]);
    assert_eq!(rtc::decode(&mut rd).hour, 13);
    // 12 PM: 0x92 → 12 % 12 = 0, +12 → 12 (not 0).
    let mut rd = fake_cmos(&[(0x04, 0x92), (0x09, 26), (0x0B, 0x00)]);
    assert_eq!(rtc::decode(&mut rd).hour, 12);
    // 12 AM (midnight): 0x12 → 0.
    let mut rd = fake_cmos(&[(0x04, 0x12), (0x09, 26), (0x0B, 0x00)]);
    assert_eq!(rtc::decode(&mut rd).hour, 0);
    // 24-hour binary (reg B = 0x06): 11 stays 11, bit 7 never set.
    let mut rd = fake_cmos(&[(0x04, 11), (0x09, 26), (0x0B, 0x06)]);
    assert_eq!(rtc::decode(&mut rd).hour, 11);
}

#[test]
fn rtc_out_of_range_year_is_invalid() {
    // Binary year 0xF5 = 245 → 2245, outside 2000..=2099 → invalid.
    let mut rd = fake_cmos(&[(0x09, 0xF5), (0x0B, 0x04)]);
    assert!(!rtc::decode(&mut rd).valid);
    // 2099 is the last valid year.
    let mut rd = fake_cmos(&[(0x09, 99), (0x0B, 0x04)]);
    assert!(rtc::decode(&mut rd).valid);
}

// ── Keyboard auto-repeat ──────────────────────────────────────────────────────

/// Drain both decode queues (the initial press of a test lands in them too —
/// the assertions are about *repeat* events, not the press itself).
fn drain() {
    while keyboard::try_next_key().is_some() {}
    while keyboard::try_sc().is_some() {}
}

/// 'a' make/break (set-1), and a clean slate: drain the queues, reset the
/// interval, release any held key, and stamp a known tick.
fn reset_kbd(now: u64) {
    drain();
    keyboard::feed(0x9E); // break 'a' — clears a held 'a' if any
    keyboard::set_repeat_interval(keyboard::REP_INTERVAL_DEFAULT);
    keyboard::set_now(now);
    drain();
}

#[test]
#[serial]
fn repeat_fires_after_delay_then_at_interval() {
    reset_kbd(0);
    keyboard::feed(0x1E); // 'a' make at t=0
    drain(); // the press itself is queued; the assertions are about repeats

    // Before the delay: nothing.
    keyboard::set_now(499);
    keyboard::pump_repeat();
    assert_eq!(keyboard::try_next_key(), None, "no repeat before the delay");

    // At the delay: the first repeat.
    keyboard::set_now(500);
    keyboard::pump_repeat();
    assert_eq!(keyboard::try_next_key(), Some(keyboard::Key::Char('a')), "first repeat at delay");

    // One interval later: the second.
    keyboard::set_now(599);
    keyboard::pump_repeat();
    assert_eq!(keyboard::try_next_key(), None, "not before the next interval");
    keyboard::set_now(600);
    keyboard::pump_repeat();
    assert_eq!(keyboard::try_next_key(), Some(keyboard::Key::Char('a')), "second repeat at interval");

    // The press time is not reset by repeats: at t=5000 the hold is still
    // "5 s old", so repeats keep firing every interval.
    keyboard::set_now(5000);
    keyboard::pump_repeat();
    assert_eq!(keyboard::try_next_key(), Some(keyboard::Key::Char('a')));
}

#[test]
#[serial]
fn repeat_stops_on_release() {
    reset_kbd(0);
    keyboard::feed(0x1E); // 'a' make
    keyboard::feed(0x9E); // 'a' break
    drain();
    keyboard::set_now(5000);
    keyboard::pump_repeat();
    assert_eq!(keyboard::try_next_key(), None, "released key never repeats");
}

#[test]
#[serial]
fn repeat_off_when_interval_zero() {
    reset_kbd(0);
    keyboard::set_repeat_interval(0);
    assert_eq!(keyboard::repeat_interval(), 0);
    keyboard::feed(0x1E);
    drain();
    keyboard::set_now(10_000);
    keyboard::pump_repeat();
    assert_eq!(keyboard::try_next_key(), None, "interval 0 disables repeat");
    keyboard::set_repeat_interval(keyboard::REP_INTERVAL_DEFAULT);
}

#[test]
#[serial]
fn repeat_interval_clamps_and_modifiers_never_hold() {
    reset_kbd(0);
    keyboard::set_repeat_interval(1);
    assert_eq!(keyboard::repeat_interval(), keyboard::REP_INTERVAL_MIN);
    keyboard::set_repeat_interval(9999);
    assert_eq!(keyboard::repeat_interval(), keyboard::REP_INTERVAL_MAX);
    keyboard::set_repeat_interval(keyboard::REP_INTERVAL_DEFAULT);

    // A modifier press is routing-only: it must not start a hold, so a later
    // pump fires nothing even well past the delay.
    keyboard::feed(0x2A); // LShift make
    keyboard::set_now(5000);
    keyboard::pump_repeat();
    assert_eq!(keyboard::try_next_key(), None, "modifiers never repeat");
    keyboard::feed(0xAA); // LShift break
}

#[test]
#[serial]
fn ctrl_c_never_repeats() {
    reset_kbd(0);
    keyboard::feed(0x1D); // Ctrl make
    keyboard::feed(0x2E); // C make with Ctrl → CtrlC (queued once — the
                          // shell turns it into the foreground kill)
    drain();
    keyboard::set_now(5000);
    keyboard::pump_repeat();
    assert_eq!(keyboard::try_next_key(), None, "Ctrl+C never repeats");
    keyboard::feed(0x9D); // Ctrl break
    keyboard::feed(0xAE); // C break
}

// ── Cursor speed ──────────────────────────────────────────────────────────────

#[test]
fn mouse_speed_clamps_and_reads_back() {
    mouse::set_speed(150);
    assert_eq!(mouse::speed(), 150);
    mouse::set_speed(0);
    assert_eq!(mouse::speed(), mouse::MOUSE_SPEED_MIN, "below-min clamps");
    mouse::set_speed(10_000);
    assert_eq!(mouse::speed(), mouse::MOUSE_SPEED_MAX, "above-max clamps");
    mouse::set_speed(mouse::MOUSE_SPEED_DEFAULT);
    assert_eq!(mouse::speed(), 100);
}