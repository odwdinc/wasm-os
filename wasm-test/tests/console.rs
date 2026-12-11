//! Host-side unit tests for the per-task console capture rings (DE epic,
//! Sprint 0 — docs/DE_Agile_plan.md).
//!
//! `kernel/src/wasm/console.rs` is included directly via `#[path]` — the same
//! trick `wasm-test/tests/ipc.rs` uses — so these tests exercise the real
//! kernel code.  The module is deliberately pure (no kernel deps).
//!
//! Run: cd wasm-test && cargo test --test console

#[path = "../../kernel/src/wasm/console.rs"]
mod console;

use console::{ConsoleState, CONSOLE_RING_SIZE, CONSOLE_SLOTS};

const SLOT: usize = 0;

#[test]
fn push_read_fifo_order() {
    let mut s = ConsoleState::new();
    s.enable(SLOT);
    s.push(SLOT, b"hello");
    s.push(SLOT, b" world");
    assert_eq!(s.len(SLOT), 11);
    let mut dst = [0u8; 16];
    let n = s.read(SLOT, &mut dst, false);
    assert_eq!(n, 11);
    assert_eq!(&dst[..11], b"hello world");
    assert_eq!(s.len(SLOT), 0);
}

#[test]
fn disabled_slot_captures_nothing() {
    let mut s = ConsoleState::new();
    // No enable(): push is a no-op, len stays 0.
    s.push(SLOT, b"dropped");
    assert_eq!(s.len(SLOT), 0);
    let mut dst = [0u8; 8];
    assert_eq!(s.read(SLOT, &mut dst, false), 0);
    s.enable(SLOT);
    s.push(SLOT, b"kept");
    assert_eq!(s.len(SLOT), 4);
}

#[test]
fn read_partial_leaves_remainder() {
    let mut s = ConsoleState::new();
    s.enable(SLOT);
    s.push(SLOT, b"0123456789");
    let mut dst = [0u8; 4];
    assert_eq!(s.read(SLOT, &mut dst, false), 4);
    assert_eq!(&dst, b"0123");
    assert_eq!(s.len(SLOT), 6);
    assert_eq!(s.read(SLOT, &mut dst, false), 4);
    assert_eq!(&dst, b"4567");
    assert_eq!(s.len(SLOT), 2);
}

#[test]
fn clear_truncates_ring_and_flag() {
    let mut s = ConsoleState::new();
    s.enable(SLOT);
    s.push(SLOT, b"abc");
    // Force overflow first so the flag is set, then clear.
    for _ in 0..CONSOLE_RING_SIZE { s.push(SLOT, b"x"); }
    assert!(s.overflow(SLOT));
    let mut dst = [0u8; 4];
    s.read(SLOT, &mut dst, true);
    assert_eq!(s.len(SLOT), 0);
    assert!(!s.overflow(SLOT));
}

#[test]
fn overflow_drops_oldest_and_sets_flag() {
    let mut s = ConsoleState::new();
    s.enable(SLOT);
    // Fill exactly, then one more: the 'A' byte must be gone, 'B' present.
    let mut big = [b'A'; CONSOLE_RING_SIZE];
    s.push(SLOT, &big);
    assert_eq!(s.len(SLOT), CONSOLE_RING_SIZE);
    assert!(!s.overflow(SLOT));
    s.push(SLOT, b"B");
    assert!(s.overflow(SLOT));
    assert_eq!(s.len(SLOT), CONSOLE_RING_SIZE);
    let mut dst = [0u8; CONSOLE_RING_SIZE];
    let n = s.read(SLOT, &mut dst, false);
    assert_eq!(n, CONSOLE_RING_SIZE);
    // Oldest dropped: first byte is now the second 'A'... all 'A's except
    // the last slot holds 'B'.
    assert_eq!(dst[0], b'A');
    assert_eq!(dst[CONSOLE_RING_SIZE - 1], b'B');
}

#[test]
fn reset_clears_slot_completely() {
    let mut s = ConsoleState::new();
    s.enable(SLOT);
    s.push(SLOT, b"data");
    s.reset(SLOT);
    assert!(!s.is_enabled(SLOT));
    assert_eq!(s.len(SLOT), 0);
    assert!(!s.overflow(SLOT));
    // Re-enable works after reset.
    s.enable(SLOT);
    s.push(SLOT, b"fresh");
    assert_eq!(s.len(SLOT), 5);
}

#[test]
fn invalid_slot_is_inert() {
    let mut s = ConsoleState::new();
    let bad = CONSOLE_SLOTS; // one past the end
    s.enable(bad);           // no-op
    s.push(bad, b"x");       // no-op
    assert_eq!(s.len(bad), 0);
    assert!(!s.overflow(bad));
    let mut dst = [0u8; 4];
    assert_eq!(s.read(bad, &mut dst, false), 0);
    // Valid slots still fine.
    s.enable(SLOT);
    s.push(SLOT, b"ok");
    assert_eq!(s.len(SLOT), 2);
}

#[test]
fn slots_are_independent() {
    let mut s = ConsoleState::new();
    s.enable(0);
    s.enable(1);
    s.push(0, b"slot0");
    s.push(1, b"slot1");
    let mut dst = [0u8; 8];
    assert_eq!(s.read(0, &mut dst, false), 5);
    assert_eq!(&dst[..5], b"slot0");
    assert_eq!(s.read(1, &mut dst, false), 5);
    assert_eq!(&dst[..5], b"slot1");
}