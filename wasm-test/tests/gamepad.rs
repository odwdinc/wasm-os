//! Host-side tests for the E2-epic gamepad host API (Sprint 0 —
//! docs/E2_Input_Playability_Agile_plan.md).
//!
//! Includes `kernel/src/wasm/gamepad.rs` (the pure core), plus
//! `drivers/keyboard.rs` and `wasm/input.rs` so the mirrored ABI constants
//! can be asserted to agree and the real driver/hook wiring can be
//! exercised host-side (the kernel installs `engine::route_key_hook` at
//! boot; these tests mirror its three lines against local state):
//!
//! 1. the mirrored constants agree (`KEY_RELEASE` = `MOD_RELEASE` =
//!    `REL_MASK`; the button bits are the `stdctl` layout);
//! 2. the two mapping tables (decoded keycodes / raw scancodes) agree on
//!    every mapped key;
//! 3. press / release / inject / held / state / present semantics;
//! 4. the driver offers releases to the hook with the release marker, and
//!    the bridge composition (route → apply) sets/clears bits correctly —
//!    press only when focused, release always;
//! 5. `input::route_key` queues a release only for a focused task.
//!
//! Run: cd wasm-test && cargo test --test gamepad

#[path = "../../kernel/src/drivers/keyboard.rs"]
mod keyboard;
#[path = "../../kernel/src/wasm/input.rs"]
mod input;
#[path = "../../kernel/src/wasm/gamepad.rs"]
mod gamepad;

use gamepad::{GamepadState, button_from_keycode, button_from_scancode,
              BTN_A, BTN_B, BTN_SELECT, BTN_START, BTN_UP, BTN_DOWN,
              BTN_LEFT, BTN_RIGHT, BTN_ALL, REL_MASK};
use keyboard::{feed, set_route_hook, KEY_RELEASE};
use input::{InputState, MOD_RELEASE, EV_GAMEPAD};
use serial_test::serial;

// ── 1. Mirrored ABI constants ────────────────────────────────────────────────

#[test]
#[serial]
fn mirrored_constants_agree() {
    // The release marker: driver producer, input-ABI filter, gamepad consumer.
    assert_eq!(keyboard::KEY_RELEASE, input::MOD_RELEASE);
    assert_eq!(input::MOD_RELEASE, gamepad::REL_MASK);
    assert_eq!(REL_MASK, 0x8000);
    // The event kind for gamepad injection.
    assert_eq!(EV_GAMEPAD, 4);
    // The canonical button layout is stdctl's: 1<<n, NULL = 0.
    assert_eq!(BTN_A, 1 << 0);
    assert_eq!(BTN_B, 1 << 1);
    assert_eq!(BTN_SELECT, 1 << 2);
    assert_eq!(BTN_START, 1 << 3);
    assert_eq!(BTN_UP, 1 << 4);
    assert_eq!(BTN_DOWN, 1 << 5);
    assert_eq!(BTN_LEFT, 1 << 6);
    assert_eq!(BTN_RIGHT, 1 << 7);
    assert_eq!(BTN_ALL, 0xFF);
}

// ── 2. Mapping tables ────────────────────────────────────────────────────────

#[test]
fn keycode_table_maps_the_canonical_eight() {
    assert_eq!(button_from_keycode(0x8001), Some(BTN_UP));
    assert_eq!(button_from_keycode(0x8002), Some(BTN_DOWN));
    assert_eq!(button_from_keycode(0x8003), Some(BTN_LEFT));
    assert_eq!(button_from_keycode(0x8004), Some(BTN_RIGHT));
    assert_eq!(button_from_keycode(b'a' as u16), Some(BTN_A));
    assert_eq!(button_from_keycode(b's' as u16), Some(BTN_B));
    assert_eq!(button_from_keycode(13), Some(BTN_START)); // Enter
    assert_eq!(button_from_keycode(9), Some(BTN_SELECT)); // Tab
    // Unmapped keys never reach a button.
    assert_eq!(button_from_keycode(b'x' as u16), None);
    assert_eq!(button_from_keycode(0x8005), None); // Home
    assert_eq!(button_from_keycode(0), None);
}

#[test]
fn scancode_table_maps_the_canonical_eight() {
    assert_eq!(button_from_scancode(0x48), Some(BTN_UP));
    assert_eq!(button_from_scancode(0x50), Some(BTN_DOWN));
    assert_eq!(button_from_scancode(0x4B), Some(BTN_LEFT));
    assert_eq!(button_from_scancode(0x4D), Some(BTN_RIGHT));
    assert_eq!(button_from_scancode(0x1E), Some(BTN_A));
    assert_eq!(button_from_scancode(0x1F), Some(BTN_B));
    assert_eq!(button_from_scancode(0x1C), Some(BTN_START));
    assert_eq!(button_from_scancode(0x0F), Some(BTN_SELECT));
    // Unmapped scancodes (incl. Ctrl+C's 0x2E = 'c') never reach a button.
    assert_eq!(button_from_scancode(0x2E), None);
    assert_eq!(button_from_scancode(0x01), None); // Esc
    assert_eq!(button_from_scancode(0), None);
}

#[test]
fn the_two_tables_agree_on_every_mapped_key() {
    // The focused path presses via the keycode table, the `run` path via the
    // scancode table, and releases always go through the keycode table — so
    // a disagreement would stick a bit.  Assert they map the same keys to
    // the same buttons.
    let pairs = [
        (0x48u8, 0x8001u16), (0x50, 0x8002), (0x4B, 0x8003), (0x4D, 0x8004),
        (0x1E, b'a' as u16), (0x1F, b's' as u16), (0x1C, 13), (0x0F, 9),
    ];
    for (sc, code) in pairs {
        let a = button_from_scancode(sc);
        let b = button_from_keycode(code);
        assert_eq!(a, b, "scancode 0x{sc:02x} vs keycode {code}");
        assert!(a.is_some(), "key must be mapped in both tables");
    }
    // And nothing else is mapped in either.
    assert_eq!(button_from_scancode(0x2E), button_from_keycode(b'c' as u16));
    assert_eq!(button_from_scancode(0x2E), None);
    assert_eq!(button_from_keycode(b'c' as u16), None);
}

// ── 3. State semantics ───────────────────────────────────────────────────────

#[test]
fn press_release_inject_and_queries() {
    let mut g = GamepadState::new();
    // Fresh: nothing held, keyboard source connected (all 8).
    assert_eq!(g.state(), 0);
    assert_eq!(g.present(), BTN_ALL);
    assert!(!g.held(BTN_A));

    g.press(BTN_A);
    assert_eq!(g.state(), BTN_A);
    assert!(g.held(BTN_A));
    assert!(!g.held(BTN_B));

    // Pressing again is idempotent; a second button ORs in.
    g.press(BTN_A);
    g.press(BTN_UP);
    assert_eq!(g.state(), BTN_A | BTN_UP);

    g.release(BTN_A);
    assert_eq!(g.state(), BTN_UP);
    assert!(!g.held(BTN_A));

    // Inject: press then release.
    g.inject(BTN_START, true);
    assert_eq!(g.state(), BTN_UP | BTN_START);
    g.inject(BTN_START, false);
    assert_eq!(g.state(), BTN_UP);

    // Releasing an unheld bit is inert; pressing every button fills the mask.
    g.release(BTN_DOWN);
    for bit in [BTN_A, BTN_B, BTN_SELECT, BTN_START, BTN_UP, BTN_DOWN,
                BTN_LEFT, BTN_RIGHT] {
        g.press(bit);
    }
    assert_eq!(g.state(), BTN_ALL);
}

#[test]
fn apply_key_respects_focus_and_release_marker() {
    let mut g = GamepadState::new();
    // A press without focus: the shell keeps everything — no bit set.
    g.apply_key(0x8001, 0, false);
    assert_eq!(g.state(), 0);
    // A press with focus: the bit sets.
    g.apply_key(0x8001, 0, true);
    assert_eq!(g.state(), BTN_UP);
    // A release clears it regardless of focus.
    g.apply_key(0x8001, REL_MASK, false);
    assert_eq!(g.state(), 0);
    // Unmapped keycodes never touch the state, even with focus.
    g.apply_key(b'x' as u16, 0, true);
    assert_eq!(g.state(), 0);
    // Modifiers ride along harmlessly.
    g.apply_key(13, 0x8000 | 1, true); // Enter + Shift + release marker
    assert_eq!(g.state(), 0);
    g.apply_key(13, 1, true); // Enter + Shift (press)
    assert_eq!(g.state(), BTN_START);
}

// ── 4. Driver → hook → bridge composition ────────────────────────────────────

/// The engine's `route_key_hook`, mirrored against local state (the kernel
/// glue is three lines: route, apply, return).
fn bridge(state: &mut GamepadState, routed: &mut InputState, a: u16, b: u16) -> bool {
    let consumed = routed.route_key(a, b);
    state.apply_key(a, b, consumed);
    consumed
}

/// What the recording hook saw (tests run `#[serial]`, so one buffer is fine).
static mut SEEN: [(u16, u16); 8] = [(0, 0); 8];
static mut SEEN_N: usize = 0;

/// A hook that records `(keycode, mods)` and consumes nothing (the shell
/// queues keep the key) — mirrors what the real hook signature offers.
fn record_hook(a: u16, b: u16) -> bool {
    unsafe {
        // `(*&raw const SEEN).len()`: a plain `SEEN.len()` auto-refs the
        // `static mut` and trips the `static_mut_refs` lint.
        if SEEN_N < (*&raw const SEEN).len() { SEEN[SEEN_N] = (a, b); }
        SEEN_N += 1;
    }
    false
}

#[test]
#[serial]
fn driver_offers_releases_to_the_hook_with_the_marker() {
    unsafe { SEEN_N = 0; }
    set_route_hook(Some(record_hook));

    // Enter: make 0x1C, break 0x9C.
    feed(0x1C);
    feed(0x9C);
    // 'a': make 0x1E, break 0x9E.
    feed(0x1E);
    feed(0x9E);

    let (seen, n) = unsafe { (SEEN, SEEN_N) };
    set_route_hook(None);
    assert_eq!(n, 4, "every make and break reaches the hook");
    assert_eq!(seen[0], (13, 0), "Enter make: keycode + no marker");
    assert_eq!(seen[1], (13, KEY_RELEASE), "Enter break: same keycode + marker");
    assert_eq!(seen[2], (b'a' as u16, 0), "'a' make");
    assert_eq!(seen[3], (b'a' as u16, KEY_RELEASE), "'a' break");
}

#[test]
#[serial]
fn bridge_sets_bits_only_when_focused_and_clears_on_release() {
    let mut g = GamepadState::new();
    let mut routed = InputState::new();
    let focused = 2;
    routed.set_focus(focused);

    // 'a' press (make 0x1E → keycode 0x61): focused → bit set + queued.
    let consumed = bridge(&mut g, &mut routed, b'a' as u16, 0);
    assert!(consumed);
    assert_eq!(g.state(), BTN_A);
    assert_eq!(routed.pop(focused).unwrap().a, b'a' as u16);

    // 'a' release (break 0x9E → keycode 0x61 + marker): bit cleared, and the
    // focused task receives the release edge (held bindings need it).
    let consumed = bridge(&mut g, &mut routed, b'a' as u16, REL_MASK);
    assert!(consumed);
    assert_eq!(g.state(), 0);
    let r = routed.pop(focused).expect("release queued for the focused task");
    assert_eq!(r.a, b'a' as u16);
    assert_eq!(r.b, REL_MASK);

    // Unfocused press: no bit, no queue (the shell keeps everything).
    routed.clear_focus_any();
    let consumed = bridge(&mut g, &mut routed, b'a' as u16, 0);
    assert!(!consumed);
    assert_eq!(g.state(), 0);
    assert_eq!(routed.pop(focused), None);

    // Unfocused release: still clears (a bit set earlier must not stick).
    g.press(BTN_A);
    let consumed = bridge(&mut g, &mut routed, b'a' as u16, REL_MASK);
    assert!(consumed);
    assert_eq!(g.state(), 0);
}

#[test]
#[serial]
fn route_key_queues_releases_only_when_focused() {
    let mut s = InputState::new();
    s.set_focus(1);
    // A focused task receives the release edge (held bindings need it to
    // stop); it is consumed either way.
    assert!(s.route_key(13, MOD_RELEASE));
    assert_eq!(s.queued(1), 1);
    while s.pop(1).is_some() {}
    s.clear_focus_any();
    // Unfocused: consumed, queued nowhere.
    assert!(s.route_key(13, MOD_RELEASE));
    for slot in 0..input::INPUT_SLOTS {
        assert_eq!(s.queued(slot), 0);
    }
    // A normal press still queues when focused.
    s.set_focus(1);
    assert!(s.route_key(13, 0));
    assert_eq!(s.queued(1), 1);
}