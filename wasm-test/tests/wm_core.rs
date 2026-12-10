//! Host-side unit tests for the WM core state machine (WM epic, Sprint 1).
//!
//! `core.rs` is pure logic (no host calls, no wasm), included here via
//! `#[path]` so these tests exercise the real WM code on the host — no wasm,
//! no kernel.  Sprints 2–5 extend this surface (hit-testing, dragging,
//! resize, menus, alerts).  Run with: `cd wasm-test && cargo test --test wm_core`.

#[path = "../../userland/wm/src/core.rs"]
mod wm_core;

use wm_core::*;

#[test]
fn rect_clipped_to_screen() {
    // Fully inside → unchanged.
    assert_eq!(
        Rect::new(10, 20, 100, 50).clipped(1280, 720),
        Some(Rect::new(10, 20, 100, 50))
    );
    // Partially off the right/bottom → shrunk to the visible part.
    assert_eq!(
        Rect::new(1200, 700, 100, 100).clipped(1280, 720),
        Some(Rect::new(1200, 700, 80, 20))
    );
    // Negative origin → clipped to 0.
    assert_eq!(
        Rect::new(-10, -10, 20, 20).clipped(1280, 720),
        Some(Rect::new(0, 0, 10, 10))
    );
    // Fully off-screen → None.
    assert_eq!(Rect::new(-50, 0, 10, 10).clipped(1280, 720), None);
    assert_eq!(Rect::new(2000, 0, 10, 10).clipped(1280, 720), None);
    assert_eq!(Rect::new(0, 2000, 10, 10).clipped(1280, 720), None);
}

#[test]
fn rect_empty_when_no_pixels() {
    assert!(Rect::new(0, 0, 0, 5).is_empty());
    assert!(Rect::new(0, 0, 5, 0).is_empty());
    assert!(!Rect::new(0, 0, 1, 1).is_empty());
}

#[test]
fn cursor_rect_applies_scale() {
    let c = Cursor { x: 100, y: 200, buttons: 0, buttons_prev: 0 };
    // 8×11 at scale 2 → 16×22.
    assert_eq!(
        c.rect(),
        Rect::new(100, 200, CURSOR_W * CURSOR_SCALE, CURSOR_H * CURSOR_SCALE)
    );
}

#[test]
fn dirty_set_add_len_get_clear_capacity() {
    let mut d = DirtySet::new();
    assert!(d.is_empty());
    d.add(Rect::new(0, 0, 10, 10));
    d.add(Rect::new(20, 20, 10, 10));
    assert_eq!(d.len(), 2);
    assert_eq!(d.get(0), Some(Rect::new(0, 0, 10, 10)));
    assert_eq!(d.get(1), Some(Rect::new(20, 20, 10, 10)));
    assert_eq!(d.get(2), None);
    // Empty rects are ignored.
    d.add(Rect::new(0, 0, 0, 0));
    assert_eq!(d.len(), 2);
    // Past-capacity adds are dropped.
    d.clear();
    assert!(d.is_empty());
    for i in 0..(MAX_DIRTY + 5) {
        d.add(Rect::new(i as i32, 0, 1, 1));
    }
    assert_eq!(d.len(), MAX_DIRTY);
}

#[test]
fn wm_state_new_centers_cursor_with_no_windows() {
    let s = WmState::new(1280, 720);
    assert_eq!(s.cursor.x, 640);
    assert_eq!(s.cursor.y, 360);
    assert_eq!(s.window_count(), 0);
    assert!(s.dirty.is_empty());
}

#[test]
fn update_cursor_extracts_position_and_damages() {
    let mut s = WmState::new(1280, 720);
    // pack x=100, y=200, buttons=0
    let packed = 100i64 | (200i64 << 16);
    let (pressed, released) = s.update_cursor(packed);
    assert_eq!(s.cursor.x, 100);
    assert_eq!(s.cursor.y, 200);
    assert_eq!((pressed, released), (0, 0));
    // Moved from centre → old + new cursor rects both damaged.
    assert_eq!(s.dirty.len(), 2);
}

#[test]
fn update_cursor_tracks_button_edges() {
    let mut s = WmState::new(1280, 720);
    // Press left (bit 0).
    let (pressed, released) = s.update_cursor(100i64 | (200i64 << 16) | (1i64 << 32));
    assert_eq!(pressed, BTN_LEFT);
    assert_eq!(released, 0);
    // Switch to right (bit 1): left released, right pressed.
    let (pressed, released) = s.update_cursor(100i64 | (200i64 << 16) | (2i64 << 32));
    assert_eq!(pressed, BTN_RIGHT);
    assert_eq!(released, BTN_LEFT);
    // Release everything.
    let (pressed, released) = s.update_cursor(100i64 | (200i64 << 16));
    assert_eq!(pressed, 0);
    assert_eq!(released, BTN_RIGHT);
}

#[test]
fn update_cursor_clamps_to_screen() {
    let mut s = WmState::new(100, 100);
    s.update_cursor(5000i64 | (5000i64 << 16));
    assert_eq!(s.cursor.x, 99);
    assert_eq!(s.cursor.y, 99);
}

#[test]
fn update_cursor_idle_frame_is_free() {
    let mut s = WmState::new(1280, 720);
    let packed = 100i64 | (200i64 << 16);
    s.update_cursor(packed); // moves → damages
    s.dirty.clear();
    // Same position again → no movement → no damage (idle frames cost nothing).
    s.update_cursor(packed);
    assert!(s.dirty.is_empty());
}