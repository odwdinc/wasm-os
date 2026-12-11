//! Host-side tests for the DE-epic keyboard focus-routing hook (Sprint 0 —
//! docs/DE_Agile_plan.md).
//!
//! Includes *both* `kernel/src/drivers/keyboard.rs` and
//! `kernel/src/wasm/input.rs` via `#[path]` — the driver stays pure (the
//! kernel installs `input::route_key` through `set_route_hook` at boot), so
//! the real wiring can be exercised host-side:
//!
//! 1. the mirrored keycode constants in the two files agree;
//! 2. with a focus set + hook installed, `feed` routes decoded keys to the
//!    focused task's queue and the shell queues stay empty;
//! 3. Ctrl+C is never routed (kernel kill path);
//! 4. with no hook (or no focus), `feed` behaves exactly as before.
//!
//! Run: cd wasm-test && cargo test --test keyboard_routing

#[path = "../../kernel/src/drivers/keyboard.rs"]
mod keyboard;
#[path = "../../kernel/src/wasm/input.rs"]
mod input;

use keyboard::{feed, try_next_key, try_sc, set_route_hook, Key};
use input::{route_key, set_focus, clear_focus_any, pop};
use serial_test::serial;

const FOCUSED: usize = 3;

/// Drain every consumer queue so each test starts clean.
fn reset() {
    while try_next_key().is_some() {}
    while try_sc().is_some() {}
    for slot in 0..input::INPUT_SLOTS {
        while pop(slot).is_some() {}
    }
    clear_focus_any();
    set_route_hook(None);
    // Release modifiers.
    feed(0xAA); feed(0xB6); feed(0x9D);
    while try_next_key().is_some() {}
    while try_sc().is_some() {}
}

#[test]
#[serial]
fn keycode_constants_agree_across_files() {
    assert_eq!(keyboard::KEY_ENTER,    input::KEY_ENTER);
    assert_eq!(keyboard::KEY_BACKSPACE, input::KEY_BACKSPACE);
    assert_eq!(keyboard::KEY_TAB,      input::KEY_TAB);
    assert_eq!(keyboard::KEY_DELETE,   input::KEY_DELETE);
    assert_eq!(keyboard::KEY_UP,       input::KEY_UP);
    assert_eq!(keyboard::KEY_DOWN,     input::KEY_DOWN);
    assert_eq!(keyboard::KEY_LEFT,     input::KEY_LEFT);
    assert_eq!(keyboard::KEY_RIGHT,    input::KEY_RIGHT);
    assert_eq!(keyboard::KEY_HOME,     input::KEY_HOME);
    assert_eq!(keyboard::KEY_END,      input::KEY_END);
    // E2 epic (Sprint 0): the release marker — driver producer, input-ABI
    // filter (and `wasm/gamepad.rs`'s `REL_MASK`, asserted in tests/gamepad.rs).
    assert_eq!(keyboard::KEY_RELEASE, input::MOD_RELEASE);
}

#[test]
#[serial]
fn releases_are_never_routed_to_a_task() {
    reset();
    set_focus(FOCUSED);
    set_route_hook(Some(route_key));

    // Enter make, then its break code: the make is queued, the release is
    // consumed (route_key filters MOD_RELEASE) and never queued — the E2
    // gamepad layer owns held-state; the DE queue ABI has no releases.
    feed(0x1C);
    feed(0x9C);
    let e = pop(FOCUSED).expect("enter make routed");
    assert_eq!(e.a, input::KEY_ENTER);
    assert_eq!(pop(FOCUSED), None, "the release must not be queued");
    // Shell queues saw nothing either (releases return early in `feed`).
    assert!(try_next_key().is_none());
    assert!(try_sc().is_none());
    reset();
}

#[test]
#[serial]
fn focused_task_consumes_keys_shell_queues_starve() {
    reset();
    set_focus(FOCUSED);
    set_route_hook(Some(route_key));

    feed(0x1C); // Enter
    feed(0x2C); // 'z'
    feed(0x2A); // Shift down (state only)
    feed(0x02); // '1' with Shift → '!' + MOD_SHIFT
    feed(0xAA); // Shift up

    // All three decoded keys went to the focused task.
    let e1 = pop(FOCUSED).expect("enter routed");
    assert_eq!(e1.kind, input::EV_KEY);
    assert_eq!(e1.a, input::KEY_ENTER);
    let e2 = pop(FOCUSED).expect("z routed");
    assert_eq!(e2.a, b'z' as u16);
    let e3 = pop(FOCUSED).expect("shift-1 routed as '!'+MOD_SHIFT");
    assert_eq!(e3.a, b'!' as u16);
    assert_eq!(e3.b, input::MOD_SHIFT);
    assert_eq!(pop(FOCUSED), None);

    // Shell queues saw nothing.
    assert!(try_next_key().is_none());
    assert!(try_sc().is_none());
    reset();
}

#[test]
#[serial]
fn ctrl_c_is_never_routed() {
    reset();
    set_focus(FOCUSED);
    set_route_hook(Some(route_key));

    feed(0x1D);          // Ctrl down (state only)
    feed(0x2E);          // Ctrl+C — must stay a shell/kernel event
    feed(0x9D);          // Ctrl up

    assert_eq!(pop(FOCUSED), None, "Ctrl+C must not reach the task");
    let k = try_next_key().expect("Ctrl+C reaches the shell path");
    assert_eq!(k, Key::CtrlC);
    reset();
}

#[test]
#[serial]
fn no_hook_means_shell_keeps_everything() {
    reset();
    set_focus(FOCUSED);
    // Hook NOT installed (host-test default): feed behaves as before the
    // DE epic — raw + decoded shell queues.
    feed(0x1C); // Enter
    assert!(try_next_key().is_some());
    assert!(try_sc().is_some());
    assert_eq!(pop(FOCUSED), None);
    reset();
}

#[test]
#[serial]
fn hook_without_focus_falls_through_to_shell() {
    reset();
    // Focus cleared (shell keeps keys) but hook installed: route_key returns
    // false, feed continues into the shell queues.
    clear_focus_any();
    set_route_hook(Some(route_key));
    feed(0x2C); // 'z'
    let k = try_next_key().expect("unfocused key reaches shell");
    assert_eq!(k, Key::Char('z'));
    assert!(try_sc().is_some());
    assert_eq!(pop(FOCUSED), None);
    reset();
}

#[test]
#[serial]
fn unknown_keys_are_not_routed() {
    reset();
    set_focus(FOCUSED);
    set_route_hook(Some(route_key));
    feed(0x01); // Esc — decodes to Key::Unknown, never routed
    assert_eq!(pop(FOCUSED), None);
    // The shell queue still takes it (pre-DE behavior for unmapped keys).
    assert!(try_next_key().is_some());
    reset();
}