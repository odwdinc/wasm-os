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
    assert_eq!(keyboard::KEY_ESCAPE,   input::KEY_ESCAPE);
    assert_eq!(keyboard::KEY_LCTRL,    input::KEY_LCTRL);
    assert_eq!(keyboard::KEY_LALT,     input::KEY_LALT);
    assert_eq!(keyboard::KEY_LSHIFT,   input::KEY_LSHIFT);
    // E2 epic (Sprint 0): the release marker — driver producer, input-ABI
    // filter (and `wasm/gamepad.rs`'s `REL_MASK`, asserted in tests/gamepad.rs).
    assert_eq!(keyboard::KEY_RELEASE, input::MOD_RELEASE);
}

#[test]
#[serial]
fn focused_task_receives_release_edges() {
    reset();
    set_focus(FOCUSED);
    set_route_hook(Some(route_key));

    // Enter make, then its break code: a focused task gets true press/release
    // edges (held bindings need the release to stop), and the shell queues
    // stay empty either way.
    feed(0x1C);
    feed(0x9C);
    let e = pop(FOCUSED).expect("enter make routed");
    assert_eq!(e.a, input::KEY_ENTER);
    assert_eq!(e.b, 0);
    let r = pop(FOCUSED).expect("enter release routed");
    assert_eq!(r.a, input::KEY_ENTER);
    assert_eq!(r.b & input::MOD_RELEASE, input::MOD_RELEASE);
    assert_eq!(pop(FOCUSED), None);
    // Shell queues saw nothing (releases return early in `feed`).
    assert!(try_next_key().is_none());
    assert!(try_sc().is_none());
    reset();
}

#[test]
#[serial]
fn modifiers_and_escape_are_routing_only() {
    reset();
    set_focus(FOCUSED);
    set_route_hook(Some(route_key));

    // Ctrl/Alt/Shift makes and breaks, and Escape's: routed to the focused
    // task with the release marker on the break, and never enqueued for the
    // shell (the shell has no use for them; `read_char` must not see them).
    feed(0x1D); feed(0x9D);   // Ctrl down / up
    feed(0x38); feed(0xB8);   // Alt down / up
    feed(0x2A); feed(0xAA);   // Shift down / up
    feed(0x01); feed(0x81);   // Escape down / up
    let expect = [
        (input::KEY_LCTRL,  0u16),
        (input::KEY_LCTRL,  input::MOD_RELEASE),
        (input::KEY_LALT,   0),
        (input::KEY_LALT,   input::MOD_RELEASE),
        (input::KEY_LSHIFT, 0),
        (input::KEY_LSHIFT, input::MOD_RELEASE),
        (input::KEY_ESCAPE, 0),
        (input::KEY_ESCAPE, input::MOD_RELEASE),
    ];
    for (code, rel) in expect {
        let e = pop(FOCUSED).unwrap_or_else(|| panic!("code {code:#x} routed"));
        assert_eq!(e.a, code);
        assert_eq!(e.b & 0x8000, rel);
    }
    assert_eq!(pop(FOCUSED), None);
    assert!(try_next_key().is_none(), "routing-only keys never reach the shell");
    assert!(try_sc().is_none());

    // Unfocused: routing-only keys go nowhere at all (the shell keeps them
    // out too — they are not shell keys).
    reset();
    clear_focus_any();
    set_route_hook(Some(route_key));
    feed(0x1D); feed(0x01);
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
    feed(0x2A); // Shift down (routing-only edge + state)
    feed(0x02); // '1' with Shift → '!' + MOD_SHIFT
    feed(0xAA); // Shift up (routing-only release edge)

    // All five events went to the focused task, in order.
    let e1 = pop(FOCUSED).expect("enter routed");
    assert_eq!(e1.kind, input::EV_KEY);
    assert_eq!(e1.a, input::KEY_ENTER);
    let e2 = pop(FOCUSED).expect("z routed");
    assert_eq!(e2.a, b'z' as u16);
    let e3 = pop(FOCUSED).expect("shift down routed");
    assert_eq!(e3.a, input::KEY_LSHIFT);
    assert_eq!(e3.b & input::MOD_RELEASE, 0);
    let e4 = pop(FOCUSED).expect("shift-1 routed as '!'+MOD_SHIFT");
    assert_eq!(e4.a, b'!' as u16);
    assert_eq!(e4.b, input::MOD_SHIFT);
    let e5 = pop(FOCUSED).expect("shift up routed");
    assert_eq!(e5.a, input::KEY_LSHIFT);
    assert_eq!(e5.b & input::MOD_RELEASE, input::MOD_RELEASE);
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

    feed(0x1D);          // Ctrl down — routing-only edge, reaches the task
    feed(0x2E);          // Ctrl+C — must stay a shell/kernel event
    feed(0x9D);          // Ctrl up — routing-only release edge

    let e = pop(FOCUSED).expect("ctrl down routed");
    assert_eq!(e.a, input::KEY_LCTRL);
    let e = pop(FOCUSED).expect("ctrl up routed");
    assert_eq!(e.a, input::KEY_LCTRL);
    assert_eq!(e.b & input::MOD_RELEASE, input::MOD_RELEASE);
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
    feed(0x01); // Esc — routing-only: routed to the task, never the shell
    let e = pop(FOCUSED).expect("esc routed");
    assert_eq!(e.a, input::KEY_ESCAPE);
    assert!(try_next_key().is_none());
    assert!(try_sc().is_none());
    // A truly unmapped scancode still keeps the old behavior: shell only.
    feed(0x5C);
    assert_eq!(pop(FOCUSED), None);
    assert!(try_next_key().is_some());
    assert!(try_sc().is_some());
    reset();
}