//! Host-side unit tests for the PS/2 keyboard decode path (WM epic,
//! Sprint 0): `feed` + the queues drained by `try_next_key` / `try_sc`.
//!
//! The driver file is included directly via `#[path]` (no kernel-module or
//! I/O dependencies — after the demux refactor it is pure Rust), so these
//! tests pin the exact shell-visible behaviour that `mouse::pump`'s routing
//! must preserve: Enter/Backspace/arrows/Tab decode, Shift/Ctrl state,
//! Ctrl+C, key-release dropping, raw scancodes for `env.read_char`, and
//! queue-overflow behaviour.

#[path = "../../kernel/src/drivers/keyboard.rs"]
mod keyboard;

use keyboard::{feed, try_next_key, try_sc, Key};
use serial_test::serial;

/// Drain both queues and reset modifier state, so each test starts clean
/// (the queues are module-global and tests run serially).
fn reset() {
    while try_next_key().is_some() {}
    while try_sc().is_some() {}
    // Release Shift (both keys) and Ctrl.
    feed(0xAA);
    feed(0xB6);
    feed(0x9D);
    while try_next_key().is_some() {}
    while try_sc().is_some() {}
}

#[test]
#[serial]
fn chars_and_shift() {
    reset();
    feed(0x1E);
    assert_eq!(try_next_key(), Some(Key::Char('a')));
    // Left Shift press: state-only, no event.
    feed(0x2A);
    assert_eq!(try_next_key(), None);
    feed(0x1E);
    assert_eq!(try_next_key(), Some(Key::Char('A')));
    // Shift release: state-only.
    feed(0xAA);
    assert_eq!(try_next_key(), None);
    feed(0x1E);
    assert_eq!(try_next_key(), Some(Key::Char('a')));
    // Digits and shifted digits.
    feed(0x02);
    assert_eq!(try_next_key(), Some(Key::Char('1')));
    feed(0x2A);
    feed(0x02);
    assert_eq!(try_next_key(), Some(Key::Char('!')));
    // Space.
    feed(0x39);
    assert_eq!(try_next_key(), Some(Key::Char(' ')));
}

#[test]
#[serial]
fn enter_and_backspace_are_never_eaten() {
    // The whole point of the IRQ12 demux: these two scancodes share the
    // mouse-packet bit-3 signature but must reach the shell intact.
    reset();
    feed(0x1C); // Enter
    assert_eq!(try_next_key(), Some(Key::Enter));
    feed(0x0E); // Backspace
    assert_eq!(try_next_key(), Some(Key::Backspace));
    // Key-release bytes are dropped by both queues.
    feed(0x9C); // Enter release
    feed(0x8E); // Backspace release
    assert_eq!(try_next_key(), None);
}

#[test]
#[serial]
fn ctrl_c_and_ctrl_release() {
    reset();
    feed(0x1D); // Ctrl press: state-only
    assert_eq!(try_next_key(), None);
    feed(0x2E); // 'c' with Ctrl held
    assert_eq!(try_next_key(), Some(Key::CtrlC));
    feed(0x9D); // Ctrl release: state-only
    assert_eq!(try_next_key(), None);
    feed(0x2E); // 'c' again, no Ctrl
    assert_eq!(try_next_key(), Some(Key::Char('c')));
}

#[test]
#[serial]
fn arrows_tab_delete_home_end() {
    reset();
    feed(0x4B); assert_eq!(try_next_key(), Some(Key::ArrowLeft));
    feed(0x4D); assert_eq!(try_next_key(), Some(Key::ArrowRight));
    feed(0x48); assert_eq!(try_next_key(), Some(Key::ArrowUp));
    feed(0x50); assert_eq!(try_next_key(), Some(Key::ArrowDown));
    feed(0x53); assert_eq!(try_next_key(), Some(Key::Delete));
    feed(0x47); assert_eq!(try_next_key(), Some(Key::Home));
    feed(0x4F); assert_eq!(try_next_key(), Some(Key::End));
    feed(0x0F); assert_eq!(try_next_key(), Some(Key::Tab));
}

#[test]
#[serial]
fn raw_queue_for_read_char() {
    reset();
    feed(0x1E);
    assert_eq!(try_sc(), Some(0x1E));
    assert_eq!(try_sc(), None); // raw queue drained independently
    feed(0x2A); // Shift: state-only, never raw
    feed(0x02);
    assert_eq!(try_sc(), Some(0x02));
    feed(0x82); // key-release: dropped
    assert_eq!(try_sc(), None);
}

#[test]
#[serial]
fn unknown_scancode() {
    reset();
    feed(0x70); // F11 — unmapped in set 1
    assert_eq!(try_next_key(), Some(Key::Unknown));
    assert_eq!(try_sc(), Some(0x70)); // raw queue still carries it
}

#[test]
#[serial]
fn queue_overflow_drops_incoming() {
    reset();
    // Cap is 16: 20 feeds keep the first 16, drop the newest 4.
    for _ in 0..20 {
        feed(0x1E);
    }
    let mut count = 0;
    while try_next_key().is_some() {
        count += 1;
    }
    assert_eq!(count, 16);
    let mut raw = 0;
    while try_sc().is_some() {
        raw += 1;
    }
    assert_eq!(raw, 16);
}