//! Host-side unit tests for the per-task input queues + keyboard focus
//! routing (DE epic, Sprint 0 — docs/DE_Agile_plan.md).
//!
//! `kernel/src/wasm/input.rs` is included directly via `#[path]` — the same
//! trick `wasm-test/tests/ipc.rs` uses — so these tests exercise the real
//! kernel code.  The module is deliberately pure (no kernel deps).
//!
//! Run: cd wasm-test && cargo test --test input

#[path = "../../kernel/src/wasm/input.rs"]
mod input;

use input::{Event, InputState, INPUT_QUEUE_CAP,
            INPUT_SLOTS, EV_KEY, EV_MOUSE_MOVE, EV_MOUSE_BUTTON,
            EV_FOCUS, EV_RESIZE, EV_CLOSE, is_lifecycle,
            KEY_UP, KEY_ENTER, MOD_SHIFT, MOD_CTRL};

const FOCUSED: usize = 1;
const OTHER: usize = 2;

#[test]
fn push_pop_fifo_and_pack_encoding() {
    let mut s = InputState::new();
    assert!(s.push(OTHER, Event { kind: EV_KEY, a: b'a' as u16, b: MOD_SHIFT }));
    assert!(s.push(OTHER, Event { kind: EV_MOUSE_MOVE, a: 10, b: 20 }));
    let e1 = s.pop(OTHER).unwrap();
    assert_eq!(e1, Event { kind: EV_KEY, a: b'a' as u16, b: MOD_SHIFT });
    let e2 = s.pop(OTHER).unwrap();
    assert_eq!(e2, Event { kind: EV_MOUSE_MOVE, a: 10, b: 20 });
    assert_eq!(s.pop(OTHER), None);
    // Pack layout: (kind << 32) | (a << 16) | b — and 0 is never produced.
    let packed = Event { kind: EV_KEY, a: KEY_UP, b: MOD_CTRL }.pack();
    assert_eq!(packed, ((EV_KEY as i64) << 32) | ((KEY_UP as i64) << 16) | MOD_CTRL as i64);
    assert_ne!(packed, 0);
}

#[test]
fn queue_full_drops_incoming_keeps_existing() {
    let mut s = InputState::new();
    for i in 0..INPUT_QUEUE_CAP {
        assert!(s.push(OTHER, Event { kind: EV_KEY, a: i as u16, b: 0 }), "slot {i}");
    }
    // One more: rejected, queue untouched.
    assert!(!s.push(OTHER, Event { kind: EV_KEY, a: 999, b: 0 }));
    assert_eq!(s.queued(OTHER), INPUT_QUEUE_CAP);
    let first = s.pop(OTHER).unwrap();
    assert_eq!(first.a, 0); // the dropped 999 never got in
    // After a pop there's room again.
    assert!(s.push(OTHER, Event { kind: EV_KEY, a: 999, b: 0 }));
}

#[test]
fn mouse_move_flood_cannot_starve_keys() {
    // E2 Sprint 4 (2.7): a queue saturated with mouse moves must still
    // accept keys — each key evicts the oldest move instead of being dropped.
    let mut s = InputState::new();
    for i in 0..INPUT_QUEUE_CAP {
        assert!(s.push(OTHER, Event { kind: EV_MOUSE_MOVE, a: i as u16, b: 0 }), "slot {i}");
    }
    assert!(s.push(OTHER, Event { kind: EV_KEY, a: b'x' as u16, b: 0 }));
    assert_eq!(s.queued(OTHER), INPUT_QUEUE_CAP);
    // The evicted one is the *oldest* move; FIFO order otherwise intact.
    let first = s.pop(OTHER).unwrap();
    assert_eq!(first, Event { kind: EV_MOUSE_MOVE, a: 1, b: 0 });
    // Drain the rest: the key is still queued, at the tail.
    let mut seen_key = false;
    for _ in 0..INPUT_QUEUE_CAP - 1 {
        match s.pop(OTHER).unwrap() {
            Event { kind: EV_KEY, .. } => seen_key = true,
            _ => {}
        }
    }
    assert!(seen_key, "the key must survive a full move queue");
    assert!(s.pop(OTHER).is_none());
}

#[test]
fn lifecycle_kinds_are_classified() {
    // The no-drop rule keys off this, so a mis-numbered constant would silently
    // re-expose EV_CLOSE to being dropped.
    assert!(!is_lifecycle(EV_KEY));
    assert!(!is_lifecycle(EV_MOUSE_MOVE));
    assert!(!is_lifecycle(EV_MOUSE_BUTTON));
    assert!(is_lifecycle(EV_FOCUS));
    assert!(is_lifecycle(EV_RESIZE));
    assert!(is_lifecycle(EV_CLOSE));
    // And the codes are distinct from the pre-E4 kinds.
    assert_eq!(EV_FOCUS, 5);
    assert_eq!(EV_RESIZE, 6);
    assert_eq!(EV_CLOSE, 7);
}

#[test]
fn close_is_not_dropped_by_a_queue_full_of_keys() {
    // E4 Sprint 2: the guarantee the protocol depends on.  A queue saturated
    // with ordinary events must still accept EV_CLOSE — it sacrifices the
    // oldest ordinary event rather than losing the close.
    let mut s = InputState::new();
    for i in 0..INPUT_QUEUE_CAP {
        assert!(s.push(OTHER, Event { kind: EV_KEY, a: i as u16, b: 0 }), "slot {i}");
    }
    assert!(s.push(OTHER, Event { kind: EV_CLOSE, a: 0, b: 0 }),
            "EV_CLOSE must not be dropped by a full queue");
    assert_eq!(s.queued(OTHER), INPUT_QUEUE_CAP);

    // The oldest key (a=0) was sacrificed; the rest keep FIFO order …
    let first = s.pop(OTHER).unwrap();
    assert_eq!(first, Event { kind: EV_KEY, a: 1, b: 0 });
    // … and the close is queued at the tail.
    let mut seen_close = false;
    for _ in 0..INPUT_QUEUE_CAP - 1 {
        match s.pop(OTHER).unwrap() {
            Event { kind: EV_CLOSE, .. } => seen_close = true,
            _ => {}
        }
    }
    assert!(seen_close, "the close must survive a full key queue");
    assert!(s.pop(OTHER).is_none());
}

#[test]
fn ordinary_events_never_sacrifice_a_lifecycle_event() {
    // The rule is one-directional: a key must not evict a pending close.
    let mut s = InputState::new();
    // Fill with lifecycle events first, then ordinary ones, so both are present.
    assert!(s.push(OTHER, Event { kind: EV_CLOSE, a: 0, b: 0 }));
    for i in 0..INPUT_QUEUE_CAP - 1 {
        assert!(s.push(OTHER, Event { kind: EV_KEY, a: i as u16, b: 0 }), "slot {i}");
    }
    // Full, no move to evict, and the incoming event is an ordinary key: it
    // drops exactly as it always did — it may not evict the close.
    assert!(!s.push(OTHER, Event { kind: EV_KEY, a: 999, b: 0 }));
    assert_eq!(s.pop(OTHER).unwrap(), Event { kind: EV_CLOSE, a: 0, b: 0 });
}

#[test]
fn lifecycle_event_preferred_over_nothing_but_still_drops_when_all_lifecycle() {
    // A queue of nothing but lifecycle events has nothing lawfully evictable,
    // so the incoming one drops — documented, and unreachable in practice
    // (focus/resize/close are rare; 32 of them pending is not a real state).
    let mut s = InputState::new();
    for i in 0..INPUT_QUEUE_CAP {
        let kind = if i % 3 == 0 { EV_FOCUS } else if i % 3 == 1 { EV_RESIZE } else { EV_CLOSE };
        assert!(s.push(OTHER, Event { kind, a: i as u16, b: 0 }), "slot {i}");
    }
    assert!(!s.push(OTHER, Event { kind: EV_CLOSE, a: 42, b: 0 }));
    assert_eq!(s.queued(OTHER), INPUT_QUEUE_CAP);
}

#[test]
fn move_still_wins_over_lifecycle_eviction_order() {
    // A move is the cheapest thing to lose, so it goes first even when a
    // lifecycle event is arriving.
    let mut s = InputState::new();
    assert!(s.push(OTHER, Event { kind: EV_KEY, a: 7, b: 0 }));
    for i in 0..INPUT_QUEUE_CAP - 1 {
        assert!(s.push(OTHER, Event { kind: EV_MOUSE_MOVE, a: i as u16, b: 0 }), "slot {i}");
    }
    assert!(s.push(OTHER, Event { kind: EV_RESIZE, a: 320, b: 200 }));
    // The oldest move (a=0) was evicted, not the key.
    let first = s.pop(OTHER).unwrap();
    assert_eq!(first, Event { kind: EV_KEY, a: 7, b: 0 });
    let mut seen_resize = false;
    for _ in 0..INPUT_QUEUE_CAP - 1 {
        match s.pop(OTHER).unwrap() {
            Event { kind: EV_RESIZE, a: 320, b: 200 } => seen_resize = true,
            _ => {}
        }
    }
    assert!(seen_resize, "the resize must survive");
}

#[test]
fn key_push_into_full_queue_with_no_move_still_drops() {
    // Fairness only sacrifices moves: a queue full of keys/buttons drops the
    // incoming key exactly as before.
    let mut s = InputState::new();
    for i in 0..INPUT_QUEUE_CAP {
        let kind = if i % 2 == 0 { EV_KEY } else { EV_MOUSE_BUTTON };
        assert!(s.push(OTHER, Event { kind, a: i as u16, b: 0 }), "slot {i}");
    }
    assert!(!s.push(OTHER, Event { kind: EV_KEY, a: 999, b: 0 }));
    assert_eq!(s.queued(OTHER), INPUT_QUEUE_CAP);
    let first = s.pop(OTHER).unwrap();
    assert_eq!(first.a, 0); // the dropped 999 never got in
}

#[test]
fn fairness_eviction_preserves_order_and_wraps() {
    // Wrap the ring head first, then evict from the middle: order must stay
    // FIFO across the wrap.
    let mut s = InputState::new();
    for i in 0..8 {
        s.push(OTHER, Event { kind: EV_KEY, a: i as u16, b: 0 });
        s.pop(OTHER).unwrap(); // advance head without filling
    }
    for i in 100..100 + INPUT_QUEUE_CAP {
        let kind = if i % 3 == 0 { EV_MOUSE_MOVE } else { EV_KEY };
        assert!(s.push(OTHER, Event { kind, a: (i % 100) as u16, b: 0 }));
    }
    // Full now; a key evicts the oldest move (i=102 → a=2).
    assert!(s.push(OTHER, Event { kind: EV_KEY, a: 999, b: 0 }));
    let mut seen = Vec::new();
    while let Some(e) = s.pop(OTHER) { seen.push(e.a); }
    assert!(seen.contains(&0), "the oldest key (a=0) survives the eviction");
    assert!(seen.contains(&999), "the fair key is queued");
    // The evicted move (a=2) is gone, every other event present exactly once.
    assert!(!seen.contains(&2));
    assert_eq!(seen.len(), INPUT_QUEUE_CAP);
}

#[test]
fn route_key_without_focus_goes_to_shell() {
    let mut s = InputState::new();
    // No focus: route_key returns false — the caller (keyboard::feed) keeps
    // the event for the shell queues.
    assert!(!s.route_key(b'x' as u16, 0));
    assert_eq!(s.queued(OTHER), 0);
    for slot in 0..INPUT_SLOTS {
        assert_eq!(s.queued(slot), 0);
    }
}

#[test]
fn route_key_with_focus_consumes() {
    let mut s = InputState::new();
    assert!(s.set_focus(FOCUSED));
    assert!(s.route_key(b'q' as u16, MOD_SHIFT));
    let e = s.pop(FOCUSED).unwrap();
    assert_eq!(e.kind, EV_KEY);
    assert_eq!(e.a, b'q' as u16);
    assert_eq!(e.b, MOD_SHIFT);
    // Nothing leaked to other slots.
    assert_eq!(s.queued(OTHER), 0);
}

#[test]
fn route_key_full_queue_still_consumes() {
    let mut s = InputState::new();
    s.set_focus(FOCUSED);
    for i in 0..INPUT_QUEUE_CAP {
        assert!(s.route_key(i as u16, 0));
    }
    // Focused queue full: the key is dropped (like shell-queue overflow) but
    // still consumed — the shell must not see it either.
    assert!(s.route_key(999, 0));
    assert_eq!(s.queued(FOCUSED), INPUT_QUEUE_CAP);
}

#[test]
fn set_focus_validates_slot() {
    let mut s = InputState::new();
    assert!(!s.set_focus(INPUT_SLOTS)); // out of range
    assert!(!s.set_focus(usize::MAX));
    assert!(s.set_focus(0));
    assert!(s.set_focus(INPUT_SLOTS - 1));
}

#[test]
fn clear_focus_only_on_match() {
    let mut s = InputState::new();
    s.set_focus(FOCUSED);
    s.clear_focus(OTHER); // not the focused slot — focus survives
    assert!(s.route_key(1, 0));
    s.clear_focus(FOCUSED);
    assert!(!s.route_key(1, 0)); // focus gone — shell path
    // clear_focus_any works regardless.
    s.set_focus(OTHER);
    s.clear_focus_any();
    assert!(!s.route_key(1, 0));
}

#[test]
fn slot_died_clears_queue_and_focus() {
    let mut s = InputState::new();
    s.set_focus(FOCUSED);
    s.push(FOCUSED, Event { kind: EV_KEY, a: 1, b: 0 });
    s.push(OTHER, Event { kind: EV_KEY, a: 2, b: 0 });
    s.slot_died(FOCUSED);
    assert_eq!(s.queued(FOCUSED), 0);
    assert!(!s.route_key(3, 0)); // focus cleared → shell path
    // Other slots' queues are untouched (only focus matching the dead slot).
    assert_eq!(s.queued(OTHER), 1);
    // A dead-slot focus clear must not steal a live focus.
    s.set_focus(OTHER);
    s.slot_died(FOCUSED);
    assert!(s.route_key(3, 0)); // OTHER still focused
    assert_eq!(s.pop(OTHER).unwrap().a, 2); // the stale event queued above
    assert_eq!(s.pop(OTHER).unwrap().a, 3); // then the routed key
}

#[test]
fn reset_slot_empties_queue() {
    let mut s = InputState::new();
    s.push(OTHER, Event { kind: EV_KEY, a: 1, b: 0 });
    s.reset_slot(OTHER);
    assert_eq!(s.queued(OTHER), 0);
    assert_eq!(s.pop(OTHER), None);
    // Out-of-range reset is inert.
    s.reset_slot(INPUT_SLOTS);
}

#[test]
fn pop_invalid_slot_is_none() {
    let mut s = InputState::new();
    assert_eq!(s.pop(INPUT_SLOTS), None);
    assert_eq!(s.pop(usize::MAX), None);
    assert_eq!(s.queued(INPUT_SLOTS), 0);
}

#[test]
fn push_invalid_slot_is_false() {
    let mut s = InputState::new();
    assert!(!s.push(INPUT_SLOTS, Event { kind: EV_KEY, a: 1, b: 0 }));
    assert!(!s.push(usize::MAX, Event { kind: EV_KEY, a: 1, b: 0 }));
}

#[test]
fn key_enter_is_ascii_cr() {
    // The keycode convention: Enter/Backspace/Tab/Delete reuse their ASCII
    // codes so terminal-style consumers need no special case; specials are
    // ≥ 0x8000.
    assert_eq!(KEY_ENTER, 13);
    assert!(KEY_UP >= 0x8000);
    let mut s = InputState::new();
    s.set_focus(FOCUSED);
    assert!(s.route_key(KEY_ENTER, 0));
    assert_eq!(s.pop(FOCUSED).unwrap().a, 13);
}
#[test]
fn route_mouse_baseline_dedup_and_edges() {
    let mut s = InputState::new();
    s.set_focus(FOCUSED);

    // First feed establishes the baseline: one move, no button edges.
    s.route_mouse(100, 200, 0, false);
    let e = s.pop(FOCUSED).expect("baseline move queued");
    assert_eq!(e.kind, EV_MOUSE_MOVE);
    assert_eq!((e.a, e.b), (100, 200));
    assert_eq!(s.pop(FOCUSED), None);

    // An identical sample is silent (idle cursor = no flood).
    s.route_mouse(100, 200, 0, false);
    assert_eq!(s.pop(FOCUSED), None);

    // Position-only change: one move, no buttons.
    s.route_mouse(101, 200, 0, false);
    let e = s.pop(FOCUSED).unwrap();
    assert_eq!((e.kind, e.a, e.b), (EV_MOUSE_MOVE, 101, 200));
    assert_eq!(s.pop(FOCUSED), None);

    // Button press then release: mask edges, move first when both change.
    s.route_mouse(101, 200, 1, false);
    let e = s.pop(FOCUSED).unwrap();
    assert_eq!((e.kind, e.a, e.b), (EV_MOUSE_BUTTON, 1, 1));
    s.route_mouse(102, 200, 0, false);
    let e1 = s.pop(FOCUSED).unwrap();
    assert_eq!((e1.kind, e1.a, e1.b), (EV_MOUSE_MOVE, 102, 200));
    let e2 = s.pop(FOCUSED).unwrap();
    assert_eq!((e2.kind, e2.a, e2.b), (EV_MOUSE_BUTTON, 1, 0));
    assert_eq!(s.pop(FOCUSED), None);
}

#[test]
fn route_mouse_gated_by_focus_and_gui_owner() {
    // No focus: the router is inert (the shell keeps the mouse).
    let mut s = InputState::new();
    s.route_mouse(10, 20, 0, false);
    for slot in 0..INPUT_SLOTS { assert_eq!(s.queued(slot), 0); }

    // GUI owned (the WM runs and pushes window-local events): inert.
    s.set_focus(FOCUSED);
    s.route_mouse(10, 20, 0, true);
    assert_eq!(s.pop(FOCUSED), None);

    // Neither gate: live again.
    s.route_mouse(10, 20, 0, false);
    assert_eq!(s.pop(FOCUSED).unwrap().kind, EV_MOUSE_MOVE);
}
