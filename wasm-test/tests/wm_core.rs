//! Host-side unit tests for the WM core state machine (WM epic, Sprint 1).
//!
//! `core.rs` is pure logic (no host calls, no wasm), included here via
//! `#[path]` so these tests exercise the real WM code on the host — no wasm,
//! no kernel.  Sprints 2–5 extend this surface (hit-testing, dragging,
//! resize, menus, alerts).  Run with: `cd wasm-test && cargo test --test wm_core`.

#[path = "../../userland/wm/src/core.rs"]
mod wm_core;

/// DE epic (Sprint 4): the kernel's input ABI, included so the WM's mirrored
/// mouse-event constants can be asserted against the real thing (the WM cannot
/// depend on the kernel — see `mouse_event_abi_matches_the_kernel`).
#[path = "../../kernel/src/wasm/input.rs"]
mod kernel_input;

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
    // The fill is 8×11 at scale 2, and the outline ring is drawn at
    // (x - scale, y - scale) — the damage rect must cover both, or the ring's
    // overhang ghosts on a cursor move (E2 Sprint 4 follow-up).
    assert_eq!(
        c.rect(),
        Rect::new(
            100 - CURSOR_SCALE,
            200 - CURSOR_SCALE,
            (CURSOR_W + 1) * CURSOR_SCALE,
            (CURSOR_H + 2) * CURSOR_SCALE,
        )
    );
    // …and it really contains the fill's corners.
    let r = c.rect();
    assert!(r.contains(100, 200) && r.contains(100 + 15, 200 + 21));
    assert!(r.contains(100 - 2, 200 - 2) && r.contains(100 + 13, 200 + 23));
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
    let (pressed, released, moved) = s.update_cursor(packed);
    assert_eq!(s.cursor.x, 100);
    assert_eq!(s.cursor.y, 200);
    assert_eq!((pressed, released), (0, 0));
    assert!(moved); // centre → (100, 200)
    // Moved from centre → old + new cursor rects both damaged.
    assert_eq!(s.dirty.len(), 2);
}

#[test]
fn update_cursor_tracks_button_edges() {
    let mut s = WmState::new(1280, 720);
    // Press left (bit 0).
    let (pressed, released, _moved) = s.update_cursor(100i64 | (200i64 << 16) | (1i64 << 32));
    assert_eq!(pressed, BTN_LEFT);
    assert_eq!(released, 0);
    // Switch to right (bit 1): left released, right pressed.
    let (pressed, released, _moved) = s.update_cursor(100i64 | (200i64 << 16) | (2i64 << 32));
    assert_eq!(pressed, BTN_RIGHT);
    assert_eq!(released, BTN_LEFT);
    // Release everything.
    let (pressed, released, _moved) = s.update_cursor(100i64 | (200i64 << 16));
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

// ── Sprint 2: windows, hit-testing, drag, z-order ────────────────────────────

#[test]
fn hit_regions_and_frontmost_priority() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest); // win1 (100,100,320,200) z=1; win2 (200,180,320,200) z=2
    // Frontmost win2: close box (204..216, 184..196).
    assert_eq!(s.hit(210, 190), Some((1, HitRegion::CloseBox)));
    // win2 title bar, away from the boxes.
    assert_eq!(s.hit(300, 190), Some((1, HitRegion::TitleBar)));
    // win2 zoom box: (200+320-4-12=504..516, 184..196).
    assert_eq!(s.hit(510, 190), Some((1, HitRegion::ZoomBox)));
    // Inside both windows (overlap x 200..520, y 180..300) → frontmost win2.
    assert_eq!(s.hit(300, 250), Some((1, HitRegion::Content)));
    // Inside win1 only (above win2's top edge) → win1 title bar.
    assert_eq!(s.hit(150, 110), Some((0, HitRegion::TitleBar)));
    // Inside win1 only (left of win2) → win1 content.
    assert_eq!(s.hit(150, 250), Some((0, HitRegion::Content)));
    // Outside every window.
    assert_eq!(s.hit(900, 600), None);
}

#[test]
fn close_box_press_removes_window() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest);
    assert_eq!(s.window_count(), 2);
    s.press(210, 190); // win2 close box
    assert_eq!(s.window_count(), 1);
    assert!(s.windows[1].is_none());
    // The closed window's rect is damaged so the renderer restores underneath.
    assert_eq!(s.dirty.get(0), Some(Rect::new(200, 180, 320, 200)));
}

#[test]
fn title_bar_press_raises_and_grabs_for_drag() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest); // win1 z=1 behind, win2 z=2 front
    // Press win1's title bar (only win1 is there) → raise win1 above win2.
    s.press(150, 110);
    // z_top was 2 after layout; raise assigns z_top + 1 = 3.
    assert_eq!(s.windows[0].unwrap().z, 3);
    assert_eq!(s.windows[1].unwrap().z, 2);
    // Drag is armed with the grab offset.
    assert_eq!(s.drag_id, s.windows[0].unwrap().id);
    assert_eq!(s.grab_dx, 50);
    assert_eq!(s.grab_dy, 10);
    // Paint order is back-to-front: win2 (z2) then win1 (z3).
    let order = s.paint_order();
    assert_eq!(order[0], 1);
    assert_eq!(order[1], 0);
}

#[test]
fn drag_moves_window_with_grab_offset_and_clamps() {
    let mut s = WmState::new(640, 480);
    s.layout(Layout::Cascade(1)); // win at (56, 56), 320x200
    s.press(156, 66); // title bar; grab offset (100, 10)
    s.move_to(-100, -100); // → clamped to (0, MENUBAR_H)
    assert_eq!((s.windows[0].unwrap().x, s.windows[0].unwrap().y), (0, MENUBAR_H));
    s.move_to(1000, 1000); // → clamped to (640-320, 480-200)
    assert_eq!((s.windows[0].unwrap().x, s.windows[0].unwrap().y), (320, 280));
    // Release ends the drag; further motion is ignored.
    s.release();
    assert_eq!(s.drag_id, NO_DRAG);
    s.move_to(10, 10);
    assert_eq!((s.windows[0].unwrap().x, s.windows[0].unwrap().y), (320, 280));
}

#[test]
fn drag_damages_old_and_new_window_rects() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest);
    s.dirty.clear();
    s.press(150, 110); // raise win1 → damages its old rect
    let old = Rect::new(100, 100, 320, 200);
    assert_eq!(s.dirty.get(0), Some(old));
    s.dirty.clear();
    s.move_to(250, 210); // grab (50,10) → window to (200, 200)
    assert_eq!((s.windows[0].unwrap().x, s.windows[0].unwrap().y), (200, 200));
    assert_eq!(s.dirty.get(0), Some(old));
    assert_eq!(s.dirty.get(1), Some(Rect::new(200, 200, 320, 200)));
    // Motion without an armed drag damages nothing.
    s.dirty.clear();
    s.release();
    s.move_to(999, 999);
    assert!(s.dirty.is_empty());
}

#[test]
fn layout_modes() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Desktop);
    assert_eq!(s.window_count(), 0); // E6: the bare desktop — no demo window

    s.layout(Layout::Cascade(3));
    assert_eq!(s.window_count(), 3);
    let a = s.windows[0].unwrap();
    let b = s.windows[1].unwrap();
    assert_eq!((b.x - a.x, b.y - a.y), (24, 24)); // cascade step

    s.layout(Layout::Cascade(99));
    assert_eq!(s.window_count(), MAX_WINDOWS); // clamped to the fixed array

    s.layout(Layout::Selftest);
    assert_eq!(s.window_count(), 2);
    assert_eq!((s.windows[0].unwrap().x, s.windows[0].unwrap().y), (100, 100));
    assert_eq!((s.windows[1].unwrap().x, s.windows[1].unwrap().y), (200, 180));
}

// ── Sprint 3: resize + zoom ───────────────────────────────────────────────────

/// win1 in the Selftest layout is (100, 100, 320, 200): right 420, bottom 300.
/// Its 8 px strips: x < 108 | x ≥ 412, y < 108 | y ≥ 292.
/// win2 (200, 180, 320, 200) sits in front and covers win1's strips for
/// y ≥ 180 — tests that press win1 edges close win2 first (or press above it).
#[test]
fn resize_zones_and_hit_priority() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest);
    let w = s.windows[0].unwrap();
    // Middle → no edge.
    assert_eq!(w.resize_mask(250, 200), 0);
    // Each edge strip, one bit.
    assert_eq!(w.resize_mask(104, 200), EDGE_LEFT);
    assert_eq!(w.resize_mask(416, 200), EDGE_RIGHT);
    assert_eq!(w.resize_mask(250, 104), EDGE_TOP);
    assert_eq!(w.resize_mask(250, 296), EDGE_BOTTOM);
    // Corners → two bits.
    assert_eq!(w.resize_mask(104, 104), EDGE_LEFT | EDGE_TOP);
    assert_eq!(w.resize_mask(416, 296), EDGE_RIGHT | EDGE_BOTTOM);
    // Just inside a strip → not a resize point.
    assert_eq!(w.resize_mask(108, 200), 0);
    // Hit: strips are Resize; the boxes still win where they overlap the
    // strips (the close box covers (104..116, 104..116), so the top-left
    // corner strip point (104,104) is a CloseBox); title bar / content
    // away from strips.
    assert_eq!(w.hit(104, 296), Some(HitRegion::Resize)); // bottom-left corner
    assert_eq!(w.hit(104, 200), Some(HitRegion::Resize));
    assert_eq!(w.hit(104, 104), Some(HitRegion::CloseBox)); // box over the strip
    assert_eq!(w.hit(108, 200), Some(HitRegion::Content));
    assert_eq!(w.hit(110, 110), Some(HitRegion::CloseBox)); // box over the strip
    assert_eq!(w.hit(250, 110), Some(HitRegion::TitleBar)); // strip-free title bar
}

#[test]
fn press_edge_grabs_resize_and_raises() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest); // win1 z=1 behind, win2 z=2 front
    // (416, 150) is win1's right strip *above* win2 (which starts at y=180),
    // so the frontmost hit is win1 — the resize path also raises.
    s.press(416, 150);
    assert_eq!(s.resize_id, s.windows[0].unwrap().id);
    assert_eq!(s.resize_edges, EDGE_RIGHT);
    assert_eq!(s.drag_id, NO_DRAG);
    // Resize raises like drag does: win1 z becomes 3 (in front of win2).
    assert_eq!(s.windows[0].unwrap().z, 3);
    s.release();
    assert_eq!(s.resize_id, NO_DRAG);
    assert_eq!(s.resize_edges, 0);
    // Motion after release is inert.
    s.dirty.clear();
    s.move_to(999, 999);
    assert!(s.dirty.is_empty());
}

#[test]
fn resize_right_and_bottom_edges_follow_cursor() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest);
    s.press(210, 190); // close win2 so win1's strips are hittable
    assert_eq!(s.window_count(), 1);
    s.press(416, 200); // win1 right strip
    s.move_to(500, 200); // right edge → 500
    let w = s.windows[0].unwrap();
    assert_eq!((w.x, w.y, w.w, w.h), (100, 100, 400, 200));
    s.press(250, 296); // win1 bottom strip (bottom now 300)
    s.move_to(250, 400);
    let w = s.windows[0].unwrap();
    assert_eq!((w.x, w.y, w.w, w.h), (100, 100, 400, 300));
}

#[test]
fn resize_left_and_top_edges_move_origin() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest); // win1 (100, 100, 320, 200), right 420, bottom 300
    // Both press points are outside win2 (x < 200 / y < 180), so win1 is hit.
    s.press(104, 200); // left strip
    s.move_to(200, 200); // origin → 200; right stays 420 → w 220
    let w = s.windows[0].unwrap();
    assert_eq!((w.x, w.y, w.w, w.h), (200, 100, 220, 200));
    s.press(250, 104); // top strip
    s.move_to(250, 180); // origin y → 180; bottom stays 300 → h 120
    let w = s.windows[0].unwrap();
    assert_eq!((w.x, w.y, w.w, w.h), (200, 180, 220, 120));
}

#[test]
fn resize_corner_moves_both_edges() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest);
    s.press(210, 190); // close win2
    s.press(416, 296); // win1 bottom-right corner
    assert_eq!(s.resize_edges, EDGE_RIGHT | EDGE_BOTTOM);
    s.move_to(500, 400);
    let w = s.windows[0].unwrap();
    assert_eq!((w.x, w.y, w.w, w.h), (100, 100, 400, 300));
}

#[test]
fn resize_clamps_to_min_size_and_screen() {
    let mut s = WmState::new(640, 480);
    s.layout(Layout::Selftest);
    s.press(210, 190); // close win2
    // Right edge dragged far left → min width, origin fixed.
    s.press(416, 200);
    s.move_to(10, 200);
    let w = s.windows[0].unwrap();
    assert_eq!((w.x, w.w), (100, MIN_W));
    // Bottom edge dragged far up → min height.  win1 is (100, 100, 96, 200).
    s.press(150, 296); // bottom strip (x=150 is left of the right strip at 188)
    s.move_to(150, 10);
    let w = s.windows[0].unwrap();
    assert_eq!((w.y, w.h), (100, MIN_H));
    // Left edge dragged off-screen left → clamps to 0.  win1 (100, 100, 96, 64),
    // right fixed at 196 → the window grows to w=196.
    s.press(104, 150); // left strip (y=150 is above the bottom strip at 156)
    s.move_to(-100, 150);
    let w = s.windows[0].unwrap();
    assert_eq!((w.x, w.w), (0, 196));
    // Right edge dragged past the screen → clamps to screen_w.  win1 (0, 100, 196, 64).
    s.press(192, 150); // right strip (x ≥ 188)
    s.move_to(5000, 150);
    let w = s.windows[0].unwrap();
    assert_eq!(w.rect().right(), 640);
}

#[test]
fn resize_near_screen_edges_clamps() {
    let mut s = WmState::new(640, 480);
    s.layout(Layout::Selftest);
    s.press(210, 190); // close win2
    // Right edge past the screen → clamps to screen_w.
    s.press(416, 200);
    s.move_to(5000, 200);
    assert_eq!(s.windows[0].unwrap().rect().right(), 640);
    // Top edge above the screen → clamps to the menu bar.
    s.press(250, 104);
    s.move_to(250, -100);
    assert_eq!(s.windows[0].unwrap().y, MENUBAR_H);
    // Bottom edge past the screen → clamps to screen_h.  win1 (100, 24, 540, 276).
    s.press(250, 296);
    s.move_to(250, 5000);
    assert_eq!(s.windows[0].unwrap().rect().bottom(), 480);
}

#[test]
fn zoom_toggle_round_trip_restores_exact_geometry() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest); // win1 (100, 100, 320, 200)
    let before = s.windows[0].unwrap().rect();
    // Zoom box: (404..416, 104..116) — above win2 (y < 180), so win1 is hit.
    s.press(410, 110);
    let w = s.windows[0].unwrap();
    assert!(w.zoomed);
    assert_eq!(w.rect(), Rect::new(0, MENUBAR_H, 1280, 720 - MENUBAR_H));
    assert_eq!(w.saved, before);
    // Zoom box while maximized: (1264..1276, 28..40).
    s.press(1270, 34);
    let w = s.windows[0].unwrap();
    assert!(!w.zoomed);
    assert_eq!(w.rect(), before); // exact round-trip
}

#[test]
fn zoom_press_raises_damages_and_close_clears_grab() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest); // win1 z=1 behind, win2 z=2 front
    s.dirty.clear();
    s.press(410, 110); // win1's zoom box (win2 doesn't cover it)
    assert_eq!(s.windows[0].unwrap().z, 3); // raised above win2
    // Focus damage (DE Sprint 2) came first, then raise's old rect; the
    // toggle added old + maximized rects.
    assert_eq!(s.dirty.get(0), Some(Rect::new(100, 100, 320, 200)));
    assert_eq!(s.dirty.get(3), Some(Rect::new(0, MENUBAR_H, 1280, 696)));
    s.press(1270, 34); // restore — win1 is back at (100, 100, 320, 200)
    // Arm a resize grab, then close the window through its close box.
    s.press(416, 150); // win1 right strip (above win2) → resize armed
    assert_eq!(s.resize_id, s.windows[0].unwrap().id);
    s.press(110, 110); // win1 close box
    assert_eq!(s.window_count(), 1);
    assert_eq!(s.resize_id, NO_DRAG); // close cleared the grab
}

// ── E6 epic (6.4): minimize / restore ──────────────────────────────────────────

#[test]
fn min_box_sits_left_of_the_zoom_box() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest); // win1 (100, 100, 320, 200)
    let w = s.windows[0].unwrap();
    let mb = w.min_box();
    // 2 px left of the zoom box, fully inside the title bar.
    assert_eq!(mb, Rect::new(w.zoom_box().x - 2 - BOX, w.y + BOX_MARGIN, BOX, BOX));
    assert!(mb.y >= w.y && mb.bottom() <= w.y + TITLEBAR_H);
    // win2 (200, 180, …) starts below the title bar, so win1 takes the hit.
    // Unbound: no restore path, so no box — the region falls through to the
    // title-bar drag, not to a minimize.
    assert!(!w.can_minimize());
    assert_eq!(s.hit(mb.x + 6, mb.y + 6), Some((0, HitRegion::TitleBar)));
    let mut bound = w;
    bound.task = Some(1);
    s.windows[0] = Some(bound);
    assert_eq!(s.hit(mb.x + 6, mb.y + 6), Some((0, HitRegion::MinBox)));
    assert_eq!(
        s.hit(bound.zoom_box().x + 6, bound.zoom_box().y + 6),
        Some((0, HitRegion::ZoomBox))
    );
}

#[test]
fn minimize_hides_window_and_restore_brings_it_back() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest);
    s.focus_window(0);
    s.minimize(0);
    assert!(s.windows[0].unwrap().minimized);
    assert_eq!(s.focus_idx, FOCUS_NONE); // focus drops, like task death
    assert!(s.hit(150, 150).is_none()); // off-screen: not hittable
    assert!(!s.paint_order().contains(&0)); // never painted
    // The other window survives — still hittable and painted.
    assert_eq!(s.hit(400, 300).map(|(i, _)| i), Some(1));
    assert!(s.paint_order().contains(&1));
    // The collapsed title bar docks at the bottom (row 0 = lowest slot) and
    // clicking it restores — raised and focused.
    assert_eq!(s.dock_rect(0), Some(Rect::new(0, 720 - TITLEBAR_H, 1280, TITLEBAR_H)));
    assert_eq!(s.hit(640, 708), Some((0, HitRegion::DockBar)));
    s.press(640, 708);
    assert!(!s.windows[0].unwrap().minimized);
    assert_eq!(s.focus_idx, 0);
    assert!(s.hit(150, 150).is_some());
    assert!(s.paint_order().contains(&0));
}

#[test]
fn files_window_lists_rows_and_launches_apps_via_the_icon_channel() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"hello");
    s.add_icon(b"fib");
    let fidx = s.open_files().unwrap();
    // Idempotent: reopening raises the same window and re-arms the refresh.
    s.open_files().unwrap();
    assert_eq!(s.files_slot(), Some(fidx));
    assert!(s.files_refresh);
    // The window fits the screen and the last row slot ends at the content's
    // bottom edge (the list rect and the window agree).
    let c = s.files_content().unwrap();
    assert!(FL_W <= s.screen_w && FL_H <= s.screen_h);
    assert_eq!(fl_row_rect(c, FL_MAX_ROWS as u32 - 1).map(|r| r.bottom()), Some(c.bottom()));
    assert_eq!(fl_row_rect(c, FL_MAX_ROWS as u32), None);
    // Two rows: an app and a non-app.
    let mk = |name: &[u8], is_app: bool| FileRow {
        name: {
            let mut n = [0u8; 32];
            n[..name.len()].copy_from_slice(name);
            n
        },
        name_len: name.len() as u8,
        size: 42,
        is_app,
        is_dir: false,
    };
    s.files.rows[0] = mk(b"hello.wasm", true);
    s.files.rows[1] = mk(b"notes.txt", false);
    s.files.n_rows = 2;
    let r0 = fl_row_rect(c, 0).unwrap();
    let r1 = fl_row_rect(c, 1).unwrap();
    assert_eq!(s.hit(r0.x + 4, r0.y + 6), Some((fidx, HitRegion::FileRow)));
    assert_eq!(s.files_row_at(r1.x + 4, r1.y + 6), Some(1));
    // Press on the app row: the spawn intent rides the name channel (E9
    // sprint 4) with the row's basename — an icon index can't name it.
    s.press(r0.x + 4, r0.y + 6);
    let sn = s.take_spawn_name().expect("name spawn intent");
    assert_eq!(sn.bytes(), b"hello");
    // Press on the non-app row: inert.
    s.press(r1.x + 4, r1.y + 6);
    assert!(s.take_spawn_name().is_none());
}

#[test]
fn files_view_browses_folders_via_dir_rows_and_up() {
    let rec = |name: &[u8], is_app: bool| wm_core::FileRec {
        name: {
            let mut n = [0u8; 32];
            n[..name.len()].copy_from_slice(name);
            n
        },
        name_len: name.len() as u8,
        size: 7,
        is_app,
    };
    let recs = [
        rec(b"hello.wasm", true),
        rec(b"apps/hello.wasm", true),
        rec(b"apps/fib.wasm", true),
        rec(b"desktop.list", false),
    ];
    // Root view: the `apps/` prefix collapses into one dir row, deduped, and
    // dirs sort above files so the cap never hides them below root files.
    let mut f = FilesView::new();
    f.fill(&recs);
    assert_eq!(f.n_rows, 3);
    assert!(f.rows[0].is_dir && f.rows[0].name() == b"apps");
    assert_eq!(f.rows[1].name(), b"hello.wasm");
    assert_eq!(f.rows[2].name(), b"desktop.list");
    // Enter `apps`: `..` leads, foreign records drop out, dirs vanish.
    let (full, n) = join_path(f.cwd(), b"apps");
    f.set_cwd(&full[..n]);
    f.fill(&recs);
    assert_eq!(f.cwd(), b"apps");
    assert_eq!(f.n_rows, 3);
    assert_eq!(f.rows[0].name(), b"..");
    assert_eq!(f.rows[1].name(), b"hello.wasm");
    assert_eq!(f.rows[2].name(), b"fib.wasm");
    // Up: back to the root, dir row returns.
    f.go_up();
    f.fill(&recs);
    assert_eq!(f.cwd(), b"");
    assert_eq!(f.n_rows, 3);
}

#[test]
fn files_row_clicks_navigate_and_spawn_by_path() {
    let mut s = WmState::new(1280, 720);
    let fidx = s.open_files().unwrap();
    let c = s.files_content().unwrap();
    // Root view with one dir row and one app row (path-qualified under apps).
    let rec = |name: &[u8], is_app: bool| wm_core::FileRec {
        name: {
            let mut n = [0u8; 32];
            n[..name.len()].copy_from_slice(name);
            n
        },
        name_len: name.len() as u8,
        size: 7,
        is_app,
    };
    let mut f = FilesView::new();
    f.fill(&[rec(b"apps/hello.wasm", true)]);
    s.files = f;
    let rdir = fl_row_rect(c, 0).unwrap();
    // Dir row: enter, refresh intent fires, no spawn.
    s.press(rdir.x + 4, rdir.y + 6);
    assert_eq!(s.files.cwd(), b"apps");
    assert!(s.files_refresh);
    assert!(s.take_spawn_name().is_none());
    // Inside `apps`, row 0 is `..` and the app row spawns by path name.
    let rapp = fl_row_rect(c, 1).unwrap();
    let mut f2 = FilesView::new();
    f2.set_cwd(b"apps");
    f2.fill(&[rec(b"apps/hello.wasm", true)]);
    s.files = f2;
    s.press(rapp.x + 4, rapp.y + 6);
    let sn = s.take_spawn_name().expect("path-qualified spawn name");
    assert_eq!(sn.bytes(), b"apps/hello");
    // `..` returns to the root and re-fires the refresh.
    let rup = fl_row_rect(c, 0).unwrap();
    let mut f3 = FilesView::new();
    f3.set_cwd(b"apps");
    f3.fill(&[rec(b"apps/hello.wasm", true)]);
    s.files = f3;
    s.files_refresh = false;
    s.press(rup.x + 4, rup.y + 6);
    assert_eq!(s.files.cwd(), b"");
    assert!(s.files_refresh);
    let _ = fidx;
}

#[test]
fn minimized_windows_stack_at_the_bottom_in_slot_order() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest); // win0 (100,100,320,200), win1 (200,180,320,200)
    s.minimize(1);
    s.minimize(0);
    // Row 0 = lowest slot at the very bottom; slot 1 stacks above it.
    assert_eq!(s.dock_rect(0), Some(Rect::new(0, 720 - TITLEBAR_H, 1280, TITLEBAR_H)));
    assert_eq!(
        s.dock_rect(1),
        Some(Rect::new(0, 720 - 2 * TITLEBAR_H, 1280, TITLEBAR_H))
    );
    assert_eq!(s.hit(640, 708), Some((0, HitRegion::DockBar)));
    assert_eq!(s.hit(640, 684), Some((1, HitRegion::DockBar)));
    s.restore(0);
    s.restore(1);
    assert!(s.dock_rect(0).is_none() && s.dock_rect(1).is_none());
}

#[test]
fn tm_row_click_restores_a_minimized_window() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"app");
    s.complete_spawn(0, 7); // window 0 ↔ task 7
    s.open_task_manager().unwrap(); // window 1
    s.sync_tasks(&[task_row(7, b"app", TS_RUNNING, 1)], 0);
    s.minimize(0);
    let r = tm_row_rect(s.tm_content().unwrap(), 0).unwrap();
    s.press(r.x + 4, r.y + 6);
    assert!(!s.windows[0].unwrap().minimized); // the row click brings it back
    assert_eq!(s.focus_idx, 0); // and takes focus
}

#[test]
fn resize_damages_old_and_new_rects_each_step() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest);
    s.press(210, 190); // close win2
    s.dirty.clear();
    s.press(416, 200); // raise damages win1's old rect
    assert_eq!(s.dirty.get(0), Some(Rect::new(100, 100, 320, 200)));
    s.dirty.clear();
    s.move_to(500, 200); // right → 500
    assert_eq!(s.dirty.get(0), Some(Rect::new(100, 100, 320, 200)));
    assert_eq!(s.dirty.get(1), Some(Rect::new(100, 100, 400, 200)));
    // Dragging the right edge back to the min-size clamp damages the new rect.
    s.dirty.clear();
    s.move_to(10, 200); // right → max(10, 100+96) = 196 → w 96
    assert_eq!(s.dirty.get(0), Some(Rect::new(100, 100, 400, 200)));
    assert_eq!(s.dirty.get(1), Some(Rect::new(100, 100, MIN_W, 200)));
    // A clamped no-op step damages nothing.
    s.dirty.clear();
    s.move_to(0, 200); // right → max(0, 196) = 196, unchanged
    assert!(s.dirty.is_empty());
}

// ── Sprint 4: menus ───────────────────────────────────────────────────────────

#[test]
fn menu_bar_hit_rects() {
    let s = WmState::new(1280, 720);
    assert_eq!(s.bar_hit(10, 12), Some(BAR_APPLE));
    assert_eq!(s.bar_hit(60, 12), Some(BAR_FILE));
    assert_eq!(s.bar_hit(150, 12), Some(BAR_EDIT));
    assert_eq!(s.bar_hit(200, 12), None); // past Edit — the View item is gone (E6)
    assert_eq!(s.bar_hit(60, MENUBAR_H), None); // below the bar
    assert_eq!(s.bar_hit(300, 12), None); // past the bar's end
}

#[test]
fn menu_dropdown_geometry() {
    let f = dropdown_rect(BAR_FILE);
    assert_eq!(f, Rect::new(32, MENUBAR_H, 13 * 8 + 16, 5 * 16 + 16)); // "Refresh Icons" widest; 5 rows
    let e = dropdown_rect(BAR_EDIT);
    assert_eq!(e, Rect::new(112, MENUBAR_H, 5 * 8 + 16, 3 * 16 + 16));
    let a = dropdown_rect(BAR_APPLE);
    assert_eq!(a, Rect::new(0, MENUBAR_H, 15 * 8 + 16, 6 * 16 + 16)); // E9: 6 items (Terminal added), "System Settings" widest
    assert_eq!(drop_row_rect(BAR_FILE, 0), Some(Rect::new(32, MENUBAR_H + 8, 120, 16)));
    assert_eq!(drop_row_rect(BAR_FILE, 3), Some(Rect::new(32, MENUBAR_H + 8 + 48, 120, 16)));
    assert_eq!(drop_row_rect(BAR_FILE, 4), Some(Rect::new(32, MENUBAR_H + 8 + 64, 120, 16)));
    assert_eq!(drop_row_rect(BAR_FILE, 5), None); // 5 rows: 0..4 valid
}

#[test]
fn menu_open_toggle_and_switch() {
    let mut s = WmState::new(1280, 720);
    s.press(60, 12);
    assert_eq!(s.open_menu, BAR_FILE);
    s.press(60, 12); // same item toggles closed
    assert_eq!(s.open_menu, MENU_NONE);
    s.press(60, 12);
    s.press(150, 12); // other bar item switches
    assert_eq!(s.open_menu, BAR_EDIT);
    s.press(600, 600); // outside closes
    assert_eq!(s.open_menu, MENU_NONE);
}

#[test]
fn menu_hover_rows_and_padding() {
    let mut s = WmState::new(1280, 720);
    s.press(60, 12);
    let d = dropdown_rect(BAR_FILE);
    s.move_to(d.x + 20, d.y + 4); // top padding: not a row
    assert_eq!(s.hover_item, MENU_NONE);
    s.move_to(d.x + 20, d.y + 8 + 4); // row 0
    assert_eq!(s.hover_item, 0);
    s.move_to(d.x + 20, d.y + 8 + 16 + 4); // row 1
    assert_eq!(s.hover_item, 1);
    s.move_to(d.x + 20, d.y + 8 + 32 + 4); // row 2 (Refresh Icons)
    assert_eq!(s.hover_item, 2);
    s.move_to(d.x + 20, d.y + 8 + 48 + 4); // row 3 (Test Alert)
    assert_eq!(s.hover_item, 3);
    s.move_to(d.x + 20, d.y + 8 + 64 + 4); // row 4 (Files, E6 6.3)
    assert_eq!(s.hover_item, 4);
    s.move_to(d.x + 20, d.y + 8 + 80 + 4); // bottom padding
    assert_eq!(s.hover_item, MENU_NONE);
    s.move_to(900, 600); // desktop
    assert_eq!(s.hover_item, MENU_NONE);
}

#[test]
fn menu_actions_new_and_close_window() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest); // 2 windows
    s.press(60, 12);
    let d = dropdown_rect(BAR_FILE);
    s.press(d.x + 20, d.y + 8 + 4); // New Window
    assert_eq!(s.window_count(), 3);
    assert_eq!(s.open_menu, MENU_NONE);
    s.press(60, 12);
    s.press(d.x + 20, d.y + 8 + 16 + 4); // Close Window → frontmost
    assert_eq!(s.window_count(), 2);
    // The spawn cascades: position follows the cascade step.
    s.press(60, 12);
    s.press(d.x + 20, d.y + 8 + 4);
    let w = s.windows[2].unwrap();
    let step = MENUBAR_H + 32 + 2 * 24;
    assert_eq!((w.x, w.y), (step, step));
}

#[test]
fn refresh_icons_records_intent_once() {
    let mut s = WmState::new(1280, 720);
    s.press(60, 12); // File open
    let d = dropdown_rect(BAR_FILE);
    s.press(d.x + 20, d.y + 8 + 32 + 4); // row 2 = Refresh Icons
    assert_eq!(s.open_menu, MENU_NONE);
    assert!(s.icon_refresh);
    // The intent is one-shot: taking it clears it (lib.rs re-scans after).
    assert!(s.take_icon_refresh());
    assert!(!s.take_icon_refresh());
    assert!(!s.icon_refresh);
}

#[test]
fn menu_captures_input() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest); // win1 (100,100,320,200) behind, win2 front
    let before = s.windows[0].unwrap().rect();
    let z = s.windows[0].unwrap().z;
    s.press(60, 12); // menu open
    s.move_to(150, 110); // over win1's title bar
    assert_eq!(s.windows[0].unwrap().rect(), before); // no drag armed
    s.press(150, 110); // press "on" win1: captured → closes, no raise
    assert_eq!(s.open_menu, MENU_NONE);
    assert_eq!(s.windows[0].unwrap().rect(), before);
    assert_eq!(s.windows[0].unwrap().z, z);
    s.move_to(300, 300); // inert now
    assert_eq!(s.windows[0].unwrap().rect(), before);
}

#[test]
fn menu_release_outside_cancels() {
    let mut s = WmState::new(1280, 720);
    s.press(60, 12); // open on press
    s.cursor.x = 900;
    s.cursor.y = 600;
    s.release();
    assert_eq!(s.open_menu, MENU_NONE);
    // Release inside the dropdown keeps it open.
    s.press(60, 12);
    let d = dropdown_rect(BAR_FILE);
    s.cursor.x = d.x + 20;
    s.cursor.y = d.y + 12;
    s.release();
    assert_eq!(s.open_menu, BAR_FILE);
    // Release back on the bar (click-to-open gesture) keeps it open too.
    s.cursor.x = 60;
    s.cursor.y = 12;
    s.release();
    assert_eq!(s.open_menu, BAR_FILE);
}

#[test]
fn menu_disabled_items_are_no_ops() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest);
    s.press(150, 12); // Edit
    let e = dropdown_rect(BAR_EDIT);
    for row in 0..3 {
        s.press(e.x + 10, e.y + 8 + row * 16 + 4);
        assert_eq!(s.open_menu, BAR_EDIT, "row {row} must stay open");
        assert_eq!(s.window_count(), 2); // Cut/Copy/Paste actions never fired
    }
}

// ── Sprint 5: modal alerts ───────────────────────────────────────────────────

#[test]
fn alert_geometry_and_buttons() {
    // Centered on a 1280×720 screen.
    let r = alert_rect(1280, 720);
    assert_eq!(r, Rect::new((1280 - ALERT_W) / 2, (720 - ALERT_H) / 2, ALERT_W, ALERT_H));
    // Info: one button, centered along the bottom edge.
    let (b1, n1) = alert_button_rects(AlertKind::Info, r);
    assert_eq!(n1, 1);
    assert!(r.contains(b1[0].x, b1[0].y), "OK button inside panel");
    assert!(r.contains(b1[0].right() - 1, b1[0].bottom() - 1));
    // Confirm: two buttons, laid out left→right with the standard gap.
    let (b2, n2) = alert_button_rects(AlertKind::Confirm, r);
    assert_eq!(n2, 2);
    assert_eq!(b2[1].x - b2[0].x, ALERT_BTN_W + ALERT_BTN_GAP);
    assert_eq!(b2[0].y, b2[1].y);
    assert!(r.contains(b2[0].x, b2[0].y) && r.contains(b2[1].right() - 1, b2[1].bottom() - 1));
    // The button group is horizontally centered in the panel.
    let left_pad = b2[0].x - r.x;
    let right_pad = r.right() - b2[1].right();
    assert_eq!(left_pad, right_pad);
}

#[test]
fn alert_blocks_windows_and_menus() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest); // win1 (100,100), win2 front
    let before = s.windows[0].unwrap().rect();
    let z = s.windows[0].unwrap().z;
    s.open_alert(AlertKind::Confirm);
    assert!(s.alert.is_some());
    // Press "on" win1's title bar (outside the alert) → ignored, no drag.
    s.press(150, 110);
    s.move_to(300, 300);
    assert_eq!(s.windows[0].unwrap().rect(), before);
    assert_eq!(s.windows[0].unwrap().z, z);
    // The menu bar cannot open a dropdown while the alert is up.
    s.press(60, 12);
    assert_eq!(s.open_menu, MENU_NONE);
    s.press(150, 12);
    assert_eq!(s.open_menu, MENU_NONE);
    // Alert survives all of the above.
    assert!(s.alert.is_some());
    // release() is a no-op while modal (never clears a drag — there is none).
    s.release();
    assert!(s.alert.is_some());
}

#[test]
fn alert_button_dismiss_and_result() {
    let mut s = WmState::new(1280, 720);
    s.open_alert(AlertKind::Confirm);
    let a = s.alert.unwrap();
    let (btns, _) = alert_button_rects(a.kind, a.rect);
    // Press inside the panel but off both buttons → stays open, no result.
    s.press(a.rect.x + 5, a.rect.y + 5);
    assert!(s.alert.is_some());
    assert_eq!(s.alert_result, ALERT_NONE);
    // Press Cancel (button index 1) → dismiss, result = ALERT_CANCEL.
    s.press(btns[1].x + 5, btns[1].y + 5);
    assert!(s.alert.is_none());
    assert_eq!(s.alert_result, ALERT_CANCEL);
    // Only one alert at a time: opening Info then Confirm leaves Confirm.
    s.open_alert(AlertKind::Info);
    s.open_alert(AlertKind::Confirm);
    assert_eq!(s.alert.unwrap().kind, AlertKind::Confirm);
    // OK dismisses and records ALERT_OK.
    let a = s.alert.unwrap();
    let (btns, _) = alert_button_rects(a.kind, a.rect);
    s.press(btns[0].x + 5, btns[0].y + 5);
    assert!(s.alert.is_none());
    assert_eq!(s.alert_result, ALERT_OK);
}

#[test]
fn menu_alert_triggers() {
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest);
    // Apple ▸ About This WM → Info alert; opening it closes the menu.
    s.press(10, 12);
    assert_eq!(s.open_menu, BAR_APPLE);
    let a = dropdown_rect(BAR_APPLE);
    s.press(a.x + 20, a.y + DROP_PAD + 4); // row 0: About This WM
    assert_eq!(s.open_menu, MENU_NONE);
    assert_eq!(s.alert.map(|a| a.kind), Some(AlertKind::Info));
    // Info has a single button; dismiss with it.
    let (btns, n) = alert_button_rects(AlertKind::Info, s.alert.unwrap().rect);
    assert_eq!(n, 1);
    s.press(btns[0].x + 5, btns[0].y + 5);
    assert_eq!(s.alert_result, ALERT_OK);
    // File ▸ Test Alert (row 3; Refresh Icons took row 2 in E6) → Confirm alert.
    s.press(60, 12);
    let f = dropdown_rect(BAR_FILE);
    s.press(f.x + 20, f.y + DROP_PAD + 3 * DROP_ROW_H + 4); // row 3: Test Alert
    assert_eq!(s.alert.map(|a| a.kind), Some(AlertKind::Confirm));
    // Dismiss via Cancel to exercise both branches end-to-end.
    let (btns, n) = alert_button_rects(AlertKind::Confirm, s.alert.unwrap().rect);
    assert_eq!(n, 2);
    s.press(btns[1].x + 5, btns[1].y + 5);
    assert_eq!(s.alert_result, ALERT_CANCEL);
}

// ── DE epic (Sprint 1): desktop icons, click-to-launch, close-to-kill ─────────

#[test]
fn monogram_and_tile_color_are_deterministic() {
    // First alphanumeric, uppercased; non-alphanumerics skipped; '?' fallback.
    assert_eq!(monogram_letter(b"hello"), b'H');
    assert_eq!(monogram_letter(b"ipc_srv"), b'I');
    assert_eq!(monogram_letter(b"nes"), b'N');
    assert_eq!(monogram_letter(b"9lives"), b'9');
    assert_eq!(monogram_letter(b""), b'?');
    assert_eq!(monogram_letter(b"__"), b'?');
    // Same name → same color, always in the palette; different names may differ.
    let c1 = tile_color(b"hello");
    assert_eq!(c1, tile_color(b"hello"));
    assert!(TILE_PALETTE.contains(&c1));
    // name_hash is stable and order-sensitive.
    assert_eq!(name_hash(b"abc"), name_hash(b"abc"));
    assert_ne!(name_hash(b"abc"), name_hash(b"abd"));
}

#[test]
fn icon_grid_is_column_major() {
    // 6 columns; icon 0 at the origin, icon 1 one cell right, icon 6 wraps down.
    assert_eq!(icon_cell(0), Rect::new(ICON_GRID_X, ICON_GRID_Y, ICON_CELL_W, ICON_CELL_H));
    assert_eq!(icon_cell(1), Rect::new(ICON_GRID_X + ICON_CELL_W, ICON_GRID_Y, ICON_CELL_W, ICON_CELL_H));
    assert_eq!(icon_cell(5), Rect::new(ICON_GRID_X + 5 * ICON_CELL_W, ICON_GRID_Y, ICON_CELL_W, ICON_CELL_H));
    assert_eq!(icon_cell(6), Rect::new(ICON_GRID_X, ICON_GRID_Y + ICON_CELL_H, ICON_CELL_W, ICON_CELL_H));
    // Area covers the filled rows; empty when no icons.  6 icons fill one row
    // (ICON_COLS = 6); the 7th spills into a second row.
    assert_eq!(icon_area(0), Rect::new(0, 0, 0, 0));
    assert_eq!(icon_area(1).h, ICON_CELL_H);
    assert_eq!(icon_area(6).h, ICON_CELL_H);
    assert_eq!(icon_area(7).h, 2 * ICON_CELL_H);
    assert_eq!(icon_area(7).w, ICON_COLS * ICON_CELL_W);
}

#[test]
fn add_icon_counts_and_hit_tests() {
    let mut s = WmState::new(1280, 720);
    assert_eq!(s.icon_count, 0);
    assert!(s.add_icon(b"hello"));
    assert!(s.add_icon(b"fib"));
    assert_eq!(s.icon_count, 2);
    // Cell 0 contains its own center; cell 1 the next; outside hits nothing.
    assert_eq!(s.icon_at(ICON_GRID_X + 5, ICON_GRID_Y + 5), Some(0));
    assert_eq!(s.icon_at(ICON_GRID_X + ICON_CELL_W + 5, ICON_GRID_Y + 5), Some(1));
    assert_eq!(s.icon_at(ICON_GRID_X, ICON_GRID_Y + ICON_CELL_H + 5), None);
    assert_eq!(s.icon_rect(0), Some(icon_cell(0)));
    assert_eq!(s.icon_rect(2), None);
    // Capacity: MAX_ICONS then full.
    for i in 2..MAX_ICONS {
        assert!(s.add_icon(b"x"), "icon {i} should fit");
    }
    assert!(!s.add_icon(b"overflow"));
    assert_eq!(s.icon_count, MAX_ICONS as u32);
}

#[test]
fn icon_click_records_spawn_intent_on_release() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"hello");
    // Press on the icon highlights it (no intent yet).
    s.press(ICON_GRID_X + 5, ICON_GRID_Y + 5);
    assert_eq!(s.pressed_icon, 0);
    assert_eq!(s.pending_spawn, NO_ICON);
    // Release with the cursor still on the icon → spawn intent recorded.
    s.cursor.x = ICON_GRID_X + 5;
    s.cursor.y = ICON_GRID_Y + 5;
    s.release();
    assert_eq!(s.pending_spawn, 0);
    assert_eq!(s.pressed_icon, NO_ICON);
    assert_eq!(s.take_spawn(), Some(0));
    assert_eq!(s.pending_spawn, NO_ICON); // take clears it
}

#[test]
fn icon_release_away_cancels_spawn() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"hello");
    s.press(ICON_GRID_X + 5, ICON_GRID_Y + 5);
    assert_eq!(s.pressed_icon, 0);
    // Drag off the icon before releasing → cancel.
    s.cursor.x = 900;
    s.cursor.y = 600;
    s.release();
    assert_eq!(s.pending_spawn, NO_ICON);
    assert_eq!(s.pressed_icon, NO_ICON);
    assert_eq!(s.take_spawn(), None);
}

#[test]
fn window_press_clears_icon_highlight() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"hello");
    s.layout(Layout::Cascade(1)); // one window
    let wr = s.windows[0].unwrap().rect();
    // Highlight an icon, then press the window → highlight clears.
    s.set_pressed_icon(0);
    assert_eq!(s.pressed_icon, 0);
    s.press(wr.x + wr.w / 2, wr.y + TITLEBAR_H + 5);
    assert_eq!(s.pressed_icon, NO_ICON);
}

#[test]
fn complete_spawn_success_binds_a_window() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"hello");
    s.complete_spawn(0, 3); // task_spawn returned handle 3
    assert_eq!(s.window_count(), 1);
    let win = s.windows.iter().flatten().next().unwrap();
    assert_eq!(win.task, Some(3));
    assert_eq!(win.title(), b"hello");
    // The window opens to the right of the icon grid (desktop stays visible).
    assert!(win.x >= ICON_GRID_X + ICON_COLS * ICON_CELL_W);
    assert!(win.y >= MENUBAR_H);
}

#[test]
fn complete_spawn_failure_opens_error_alert() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"hello");
    s.complete_spawn(0, -2); // pool full
    assert_eq!(s.alert.map(|a| a.kind), Some(AlertKind::Error));
    assert_eq!(s.window_count(), 0);
    // Error is a single-button alert.
    let (_, n) = alert_button_rects(AlertKind::Error, s.alert.unwrap().rect);
    assert_eq!(n, 1);
}

#[test]
fn closing_a_bound_window_records_a_kill() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"hello");
    s.complete_spawn(0, 5); // bound to handle 5
    let idx = s.windows.iter().position(|w| w.is_some()).unwrap();
    assert_eq!(s.windows[idx].unwrap().task, Some(5));
    s.close(idx);
    assert_eq!(s.pending_kill, 5);
    assert_eq!(s.take_kill(), Some(5));
    assert_eq!(s.pending_kill, NO_ICON);
    // An unbound window records no kill.
    let mut s2 = WmState::new(1280, 720);
    s2.layout(Layout::Cascade(1));
    s2.close(0);
    assert_eq!(s2.pending_kill, NO_ICON);
}

#[test]
fn fmt_u32_formats_decimals() {
    let mut b = [0u8; 12];
    let n = fmt_u32(&mut b, 0);
    assert_eq!(&b[..n], b"0");
    let mut b = [0u8; 12];
    let n = fmt_u32(&mut b, 7);
    assert_eq!(&b[..n], b"7");
    let mut b = [0u8; 12];
    let n = fmt_u32(&mut b, 1234);
    assert_eq!(&b[..n], b"1234");
    let mut b = [0u8; 12];
    let n = fmt_u32(&mut b, 4294967295);
    assert_eq!(&b[..n], b"4294967295");
}

// ── DE epic (Sprint 2): console scrollback, focus, exit banners ────────────────

#[test]
fn scrollback_splits_lines_on_newline() {
    let mut c = ConsoleView::new();
    c.push_bytes(b"ab\ncd\n");
    assert_eq!(c.count, 2);
    assert_eq!(c.line_at(0).unwrap().text(), b"ab");
    assert_eq!(c.line_at(1).unwrap().text(), b"cd");
    assert_eq!(c.partial_len, 0);
    // CR is ignored (CRLF terminals).
    let mut c = ConsoleView::new();
    c.push_bytes(b"x\r\ny\r\n");
    assert_eq!(c.count, 2);
    assert_eq!(c.line_at(1).unwrap().text(), b"y");
}

#[test]
fn scrollback_partial_line_flushes() {
    let mut c = ConsoleView::new();
    c.push_bytes(b"abc");
    assert_eq!(c.count, 0); // no newline yet — held as the partial line
    assert_eq!(&c.partial[..c.partial_len as usize], b"abc");
    c.flush();
    assert_eq!(c.count, 1);
    assert_eq!(c.line_at(0).unwrap().text(), b"abc");
    assert_eq!(c.partial_len, 0);
}

#[test]
fn scrollback_ring_wraps_dropping_oldest() {
    let mut c = ConsoleView::new();
    for i in 0..(MAX_LINES as u32 + 5) {
        let mut b = [0u8; 12];
        let n = fmt_u32(&mut b, i);
        b[n] = b'\n';
        c.push_bytes(&b[..n + 1]);
    }
    assert_eq!(c.count, MAX_LINES as u32); // capped — oldest five dropped
    let mut b = [0u8; 12];
    let n = fmt_u32(&mut b, 5);
    assert_eq!(c.line_at(0).unwrap().text(), &b[..n]);
    let n = fmt_u32(&mut b, MAX_LINES as u32 + 4);
    assert_eq!(c.line_at(MAX_LINES as u32 - 1).unwrap().text(), &b[..n]);
}

#[test]
fn scrollback_truncates_overlong_lines() {
    let mut c = ConsoleView::new();
    let long = [b'z'; LINE_MAX + 40];
    c.push_bytes(&long);
    c.push_bytes(b"\n");
    assert_eq!(c.count, 1);
    assert_eq!(c.line_at(0).unwrap().len, LINE_MAX as u8);
}

#[test]
fn mark_exited_appends_banner_once_and_flushes() {
    let mut c = ConsoleView::new();
    c.push_bytes(b"out\npar");
    c.mark_exited(0);
    assert!(c.exited);
    assert_eq!(c.count, 3); // "out", "par" (flushed), banner
    assert_eq!(c.line_at(2).unwrap().text(), b"process exited (code 0)");
    c.mark_exited(0); // idempotent — no second banner
    assert_eq!(c.count, 3);
}

#[test]
fn exit_banner_formats_the_code() {
    let mut b = [0u8; LINE_MAX];
    let n = format_exit_banner(&mut b, 0);
    assert_eq!(&b[..n], b"process exited (code 0)");
    let n = format_exit_banner(&mut b, 1);
    assert_eq!(&b[..n], b"process exited (code 1)");
    let n = format_exit_banner(&mut b, 127);
    assert_eq!(&b[..n], b"process exited (code 127)");
    // Negative codes (traps surfacing a status) keep the sign.
    let n = format_exit_banner(&mut b, -9);
    assert_eq!(&b[..n], b"process exited (code -9)");
    let n = format_exit_banner(&mut b, i32::MIN);
    assert_eq!(&b[..n], b"process exited (code -2147483648)");
    // No recorded code — the bare banner.
    let n = format_exit_banner(&mut b, NO_EXIT_CODE);
    assert_eq!(&b[..n], b"process exited");
}

#[test]
fn scroll_clamps_at_both_ends() {
    let mut c = ConsoleView::new();
    c.scroll_up(); // empty → no-op
    assert_eq!(c.scroll, 0);
    c.push_bytes(b"a\nb\nc\n");
    c.scroll_up();
    c.scroll_up();
    c.scroll_up(); // clamped at count - 1
    assert_eq!(c.scroll, 2);
    c.scroll_down();
    c.scroll_down();
    c.scroll_down(); // clamped at 0 (live)
    assert_eq!(c.scroll, 0);
}

#[test]
fn line_at_orders_oldest_first() {
    let mut c = ConsoleView::new();
    c.push_bytes(b"a\nb\nc\n");
    assert_eq!(c.line_at(0).unwrap().text(), b"a");
    assert_eq!(c.line_at(2).unwrap().text(), b"c");
    assert!(c.line_at(3).is_none());
}

#[test]
fn scroll_buttons_only_hit_bound_windows() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"app");
    s.complete_spawn(0, 3); // bound window at (420, 40), 320×200
    let win = s.windows.iter().flatten().next().unwrap();
    // Bound: the bottom-right buttons win over the resize corner.
    assert_eq!(win.hit(718, 232), Some(HitRegion::ScrollUp));
    assert_eq!(win.hit(732, 232), Some(HitRegion::ScrollDown));
    // Unbound window at the same geometry keeps the corner for resizing.
    let mut unbound = *win; // Window is Copy
    unbound.task = None;
    assert_eq!(unbound.hit(718, 232), Some(HitRegion::Resize));
    assert_eq!(unbound.hit(732, 232), Some(HitRegion::Resize));
    // The strip sits below the text area, inside the window.
    let ta = win.console_text_area();
    assert_eq!(ta.bottom(), win.bottom() - SCROLL_STRIP_H);
    assert!(win.scroll_down_btn().right() <= win.right());
    assert!(win.scroll_up_btn().x >= ta.x);
}

#[test]
fn press_scroll_button_scrolls_the_console() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"app");
    s.complete_spawn(0, 3);
    s.console[0].push_bytes(b"one\ntwo\n");
    s.press(718, 232); // up button
    assert_eq!(s.console[0].scroll, 1);
    s.press(732, 232); // down button
    assert_eq!(s.console[0].scroll, 0);
}

#[test]
fn focus_follows_presses_and_close() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"app");
    s.complete_spawn(0, 3);
    assert_eq!(s.focus_idx, 0); // spawn focuses the new window
    // Pressing the desktop drops focus (keyboard goes back to the shell).
    s.press(5, 400);
    assert_eq!(s.focus_idx, FOCUS_NONE);
    // Pressing the window refocuses it.
    s.press(500, 100);
    assert_eq!(s.focus_idx, 0);
    // Closing the focused window drops focus.
    s.close(0);
    assert_eq!(s.focus_idx, FOCUS_NONE);
}

#[test]
fn note_task_gone_marks_only_bound_windows() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"a");
    s.add_icon(b"b");
    s.complete_spawn(0, 5); // window 0 → task 5
    s.complete_spawn(1, 6); // window 1 → task 6
    s.note_task_gone(5, 0);
    assert!(s.console[0].exited);
    assert!(!s.console[1].exited);
    assert_eq!(
        s.console[0].line_at(0).map_or(false, |l| l.text() == b"process exited (code 0)"),
        true
    );
    s.note_task_gone(5, 0); // idempotent
    assert_eq!(s.console[0].count, 1); // just the banner
    // A task the kernel recorded no code for still gets the bare banner.
    s.note_task_gone(6, NO_EXIT_CODE);
    assert!(s.console[1].exited);
    assert_eq!(
        s.console[1].line_at(0).map_or(false, |l| l.text() == b"process exited"),
        true
    );
}

#[test]
fn console_reset_on_window_reuse() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"a");
    s.complete_spawn(0, 5);
    s.console[0].push_bytes(b"old output\n");
    s.close(0);
    // Slot reuse: the new window starts with an empty scrollback.
    s.complete_spawn(0, 6);
    assert_eq!(s.console[0].count, 0);
    assert!(!s.console[0].exited);
}

// ── DE epic (Sprint 3): GUI window surfaces ───────────────────────────────────
//
// E4 epic (Sprint 4) **deleted** `GUI_APPS` and `gui_native_size`, and with them
// the `gui_native_size_known_and_unknown` test that pinned the name→size table.
// There is no longer a table to pin: an app declares its own window with
// `env.win_open` and the WM discovers it via `env.win_list` (`discover_gui`).
// The protocol's own coverage lives in `userland/test/win_probe.wat` and the
// `surface.rs` tests below; what is *not* host-testable here is the promotion
// itself, which needs a live task — see docs/E4_work.md § Sprint 4.

#[test]
fn letterbox_fits_by_width_then_height() {
    // Source wider than tall relative to the content → fit by width, bars
    // top and bottom (DOOM 640×400 into a 320×240 content rect).
    assert_eq!(letterbox_rect(Rect::new(0, 0, 320, 240), 640, 400), Rect::new(0, 20, 320, 200));
    // Source taller than wide relative to the content → fit by height, bars
    // left and right (NES 256×240 into a 320×100 content rect).
    assert_eq!(letterbox_rect(Rect::new(0, 0, 320, 100), 256, 240), Rect::new(107, 0, 106, 100));
    // Exact aspect → the content rect exactly, no bars.
    assert_eq!(letterbox_rect(Rect::new(0, 0, 256, 240), 256, 240), Rect::new(0, 0, 256, 240));
    // Offsets are honoured (the rect is positioned, not just sized).
    assert_eq!(letterbox_rect(Rect::new(10, 20, 320, 240), 640, 400), Rect::new(10, 40, 320, 200));
}

#[test]
fn letterbox_degenerate_and_tiny() {
    // Any non-positive input → the empty rect (the caller draws no bars).
    assert_eq!(letterbox_rect(Rect::new(0, 0, 320, 240), 0, 240), Rect::new(0, 0, 0, 0));
    assert_eq!(letterbox_rect(Rect::new(0, 0, 320, 240), 256, -1), Rect::new(0, 0, 0, 0));
    assert_eq!(letterbox_rect(Rect::new(0, 0, 0, 240), 256, 240), Rect::new(0, 0, 0, 0));
    assert_eq!(letterbox_rect(Rect::new(0, 0, 320, 0), 256, 240), Rect::new(0, 0, 0, 0));
    // A 1×1 content rect still yields 1×1 — the `.max(1)` clamps keep the
    // composite from asking the kernel for a zero-sized blit.
    assert_eq!(letterbox_rect(Rect::new(0, 0, 1, 1), 640, 400), Rect::new(0, 0, 1, 1));
}

#[test]
fn letterbox_never_exceeds_content() {
    // Contain invariant over a spread of sizes: the result always fits inside
    // the content rect, stays centred, and keeps the source aspect (±1 px from
    // integer division).
    let contents = [
        Rect::new(0, 0, 320, 240),
        Rect::new(40, 60, 100, 400),
        Rect::new(0, 0, 1280, 720),
        Rect::new(5, 5, 33, 33),
    ];
    let natives = [(256i32, 240i32), (640, 400), (160, 144), (1, 1), (999, 3)];
    for &c in contents.iter() {
        for &(nw, nh) in natives.iter() {
            let r = letterbox_rect(c, nw, nh);
            assert!(r.w >= 1 && r.h >= 1, "{:?} -> {:?}", c, r);
            assert!(r.w <= c.w && r.h <= c.h, "{:?} -> {:?}", c, r);
            assert!(r.x >= c.x && r.y >= c.y, "{:?} -> {:?}", c, r);
            assert!(r.right() <= c.right() && r.bottom() <= c.bottom(), "{:?} -> {:?}", c, r);
            // Centred: the two bars on each axis are equal ±1 px.
            let (lx, rx) = (r.x - c.x, c.right() - r.right());
            assert!((lx - rx).abs() <= 1, "{:?} -> {:?}", c, r);
            let (ty, by) = (r.y - c.y, c.bottom() - r.bottom());
            assert!((ty - by).abs() <= 1, "{:?} -> {:?}", c, r);
        }
    }
}

#[test]
fn gui_view_liveness_is_surface_not_slot() {
    let g = GuiView::new();
    assert!(!g.is_gui());
    assert!(!g.has_surface());
    assert_eq!(g.surf, -1);

    let mut s = WmState::new(1280, 720);
    s.add_icon(b"nes");
    s.complete_spawn(0, 7); // window 0 → task 7
    assert!(!s.gui[0].is_gui()); // not marked until lib.rs attaches

    s.mark_gui(0, 2, 256, 240);
    assert!(s.gui[0].is_gui());
    assert!(s.gui[0].has_surface());
    assert_eq!((s.gui[0].native_w, s.gui[0].native_h), (256, 240));
    assert_eq!(s.gui[0].surf, 2);

    // Task dies → the kernel detached the surface: still a GUI window (it keeps
    // its chrome and shows the banner), but nothing left to composite.
    s.mark_gui_exited(0, 3);
    assert!(s.gui[0].is_gui());
    assert!(!s.gui[0].has_surface());
    assert_eq!(s.gui[0].surf, -1);
    assert_eq!(s.gui[0].exit_code, 3);

    // Closing the window frees the slot entirely.
    s.close(0);
    assert!(!s.gui[0].is_gui());
    assert!(!s.gui[0].has_surface());
    assert_eq!(s.gui[0].surf, -1);
}

#[test]
fn note_task_gone_switches_gui_window_to_banner() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"nes");
    s.add_icon(b"hello");
    s.complete_spawn(0, 5); // window 0 → task 5, marked GUI below
    s.complete_spawn(1, 6); // window 1 → task 6, stays a console window
    assert_eq!(s.windows[0].unwrap().task, Some(5));
    assert_eq!(s.windows[1].unwrap().task, Some(6));
    s.mark_gui(0, 1, 256, 240);
    s.dirty.clear();

    s.note_task_gone(5, 0);
    // GUI window: banner state, surface released, no scrollback banner.
    assert!(s.gui[0].exited);
    assert!(!s.gui[0].has_surface());
    assert_eq!(s.gui[0].exit_code, 0);
    assert!(!s.console[0].exited);
    // The content rect is damaged so the banner renders.
    assert!(!s.dirty.is_empty());
    assert_eq!(s.dirty.get(0), Some(s.windows[0].unwrap().content()));
    // Console window: unchanged Sprint-2 behaviour (task 6, not 5).
    s.note_task_gone(6, 0);
    assert!(s.console[1].exited);
    assert!(!s.gui[1].is_gui());
    assert!(s.console[1].line_at(0).map_or(false, |l| l.text() == b"process exited (code 0)"));
    // Idempotent — the exit code is not overwritten by a repeat.
    s.note_task_gone(5, 0);
    assert_eq!(s.gui[0].exit_code, 0);

    // A GUI app the kernel recorded no code for still gets the bare banner.
    let mut s2 = WmState::new(1280, 720);
    s2.add_icon(b"nes");
    s2.complete_spawn(0, 9);
    s2.mark_gui(0, 0, 256, 240);
    s2.note_task_gone(9, NO_EXIT_CODE);
    assert!(s2.gui[0].exited);
    assert_eq!(s2.gui[0].exit_code, NO_EXIT_CODE);
}

#[test]
fn no_surface_alert_is_single_button() {
    // DE epic (Sprint 3): a GUI app that launched but could not get a surface
    // gets its own flavor, so the user is not told the launch failed.
    let r = alert_rect(1280, 720);
    let (_, n) = alert_button_rects(AlertKind::NoSurface, r);
    assert_eq!(n, 1); // not a Confirm (which is 2)
}

// ── DE epic (Sprint 4): input routing & focus ────────────────────────────────
//
// `input_target` is the WM's single answer to "who gets the keyboard and the
// mouse this frame" — `lib.rs` mirrors it onto the kernel's router
// (`input_focus`) and uses it to gate `input_push`.  These tests cover the
// capture matrix and the window-local mouse math; the kernel half (queues,
// routing, auto-clear on death) is `wasm-test/tests/input.rs`.

/// Spawn one app window (task `handle`) and return its content rect.
/// `complete_spawn` focuses the new window, which is what these tests need.
fn spawn_app(s: &mut WmState, name: &[u8], handle: i32) -> Rect {
    s.add_icon(name);
    s.complete_spawn(0, handle);
    s.windows[0].unwrap().content()
}

#[test]
fn input_target_is_the_focused_task_window() {
    let mut s = WmState::new(1280, 720);
    assert_eq!(s.input_target(), None); // nothing focused yet → the shell keeps keys
    let _ = spawn_app(&mut s, b"app", 3);
    assert_eq!(s.input_target(), Some(0)); // spawn focuses + binds task 3
    s.press(5, 400); // desktop → focus dropped, keys go back to the shell
    assert_eq!(s.input_target(), None);
    s.press(500, 100); // back on the window
    assert_eq!(s.input_target(), Some(0));
    s.close(0);
    assert_eq!(s.input_target(), None); // window gone
}

#[test]
fn input_target_needs_a_live_window() {
    let mut s = WmState::new(1280, 720);
    s.focus_idx = 0; // focused, but slot 0 is empty
    assert_eq!(s.input_target(), None);
    s.focus_idx = MAX_WINDOWS as u32; // out of range
    assert_eq!(s.input_target(), None);
    s.focus_idx = FOCUS_NONE;
    assert_eq!(s.input_target(), None);
}

#[test]
fn alert_is_modal_for_input() {
    let mut s = WmState::new(1280, 720);
    spawn_app(&mut s, b"app", 3);
    assert_eq!(s.input_target(), Some(0));
    s.open_alert(AlertKind::Error);
    assert_eq!(s.input_target(), None); // modal: the app gets nothing
    // Dismissing it restores the *same* focus — the rule is derived, so the WM
    // never had to remember what it took away.
    let b = s.alert.as_ref().unwrap().buttons[0];
    s.press(b.x + 1, b.y + 1);
    assert!(s.alert.is_none());
    assert_eq!(s.input_target(), Some(0));
}

#[test]
fn open_dropdown_captures_input() {
    let mut s = WmState::new(1280, 720);
    spawn_app(&mut s, b"app", 3);
    s.open_menu = BAR_FILE;
    assert_eq!(s.input_target(), None); // the menu system owns input
    s.open_menu = MENU_NONE;
    assert_eq!(s.input_target(), Some(0));
}

#[test]
fn dragging_or_resizing_suspends_app_input() {
    let mut s = WmState::new(1280, 720);
    spawn_app(&mut s, b"app", 3);
    let win = s.windows[0].unwrap();
    // Title-bar press (mid-bar, clear of the boxes and the 8 px resize zones)
    // → drag grab, so the press went to chrome and the app is not the target.
    s.press(win.x + win.w / 2, win.y + TITLEBAR_H / 2);
    assert_eq!(s.drag_id, win.id);
    assert_eq!(s.input_target(), None);
    s.release();
    assert_eq!(s.input_target(), Some(0));
    // Left-edge press → resize grab.
    s.press(win.x + 1, win.y + win.h / 2);
    assert_eq!(s.resize_id, win.id);
    assert_eq!(s.input_target(), None);
    s.release();
    assert_eq!(s.input_target(), Some(0));
}

#[test]
fn app_mouse_reports_content_local_move_and_edges() {
    let mut s = WmState::new(1280, 720);
    let c = spawn_app(&mut s, b"app", 3);
    // Move to the content top-left: (0, 0) is just under the title bar.
    s.cursor.x = c.x;
    s.cursor.y = c.y;
    let (handle, evs) = s.app_mouse(true, 0, 0).expect("focused app gets moves");
    assert_eq!(handle, 3);
    assert_eq!(evs[0], AppMouseEvent { kind: EV_MOUSE_MOVE, a: 0, b: 0 });
    assert_eq!(evs[1], NO_MOUSE_EVENT);
    assert_eq!(evs[2], NO_MOUSE_EVENT);
    // A press 10 px in from the content origin, alongside a move.
    s.cursor.x = c.x + 10;
    s.cursor.y = c.y + 6;
    let (_, evs) = s.app_mouse(true, BTN_LEFT, 0).unwrap();
    assert_eq!(evs[0], AppMouseEvent { kind: EV_MOUSE_MOVE, a: 10, b: 6 });
    assert_eq!(evs[1], AppMouseEvent { kind: EV_MOUSE_BUTTON, a: BTN_LEFT as u16, b: 1 });
    assert_eq!(evs[2], NO_MOUSE_EVENT);
    // Release only — no move event, so the button packs into slot 0, and
    // `b` = 0 means "up".
    let (_, evs) = s.app_mouse(false, 0, BTN_LEFT).unwrap();
    assert_eq!(evs[0], AppMouseEvent { kind: EV_MOUSE_BUTTON, a: BTN_LEFT as u16, b: 0 });
    assert_eq!(evs[1], NO_MOUSE_EVENT);
    assert_eq!(evs[2], NO_MOUSE_EVENT);
    // All three at once: the array is exactly `MOUSE_OUT_MAX` wide.
    let (_, evs) = s.app_mouse(true, BTN_RIGHT, BTN_LEFT).unwrap();
    assert_eq!(evs[0].kind, EV_MOUSE_MOVE);
    assert_eq!(evs[1], AppMouseEvent { kind: EV_MOUSE_BUTTON, a: BTN_RIGHT as u16, b: 1 });
    assert_eq!(evs[2], AppMouseEvent { kind: EV_MOUSE_BUTTON, a: BTN_LEFT as u16, b: 0 });
}

#[test]
fn app_mouse_is_suppressed_off_content_and_when_captured() {
    let mut s = WmState::new(1280, 720);
    let win0 = {
        spawn_app(&mut s, b"app", 3);
        s.windows[0].unwrap()
    };
    let c = win0.content();
    // On the title bar (chrome) → nothing, even though the window is focused.
    s.cursor.x = win0.x + win0.w / 2;
    s.cursor.y = win0.y + 4;
    assert!(s.app_mouse(true, 0, 0).is_none());
    // Outside the window entirely (over another window / the desktop).
    s.cursor.x = c.right() + 50;
    s.cursor.y = c.y;
    assert!(s.app_mouse(true, BTN_LEFT, 0).is_none());
    // Back inside, but a dropdown is open → the menu system owns input.
    s.cursor.x = c.x + 4;
    s.cursor.y = c.y + 4;
    s.open_menu = BAR_FILE;
    assert!(s.app_mouse(true, 0, 0).is_none());
    s.open_menu = MENU_NONE;
    // And while dragging the window itself.
    s.drag_id = win0.id;
    assert!(s.app_mouse(true, 0, 0).is_none());
    s.drag_id = NO_DRAG;
    assert!(s.app_mouse(true, 0, 0).is_some());

    // A focused window with no task (a demo / cascade window) has nothing to
    // push to — `input_target` still reports it, `app_mouse` does not.
    let mut s2 = WmState::new(1280, 720);
    s2.add_window(Window {
        id: 1,
        x: 100,
        y: 100,
        w: 200,
        h: 150,
        z: 1,
        title: [0u8; TITLE_MAX],
        title_len: 0,
        zoomed: false,
        minimized: false,
        saved: Rect::new(0, 0, 0, 0),
        task: None,
        kind: WindowKind::User,
    });
    s2.focus_window(0);
    assert_eq!(s2.input_target(), Some(0));
    assert!(s2.app_mouse(true, 0, 0).is_none());
}

#[test]
fn note_task_gone_drops_focus_from_the_dead_window() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"a");
    s.add_icon(b"b");
    s.complete_spawn(0, 5); // window 0 → task 5
    s.complete_spawn(1, 6); // window 1 → task 6
    s.focus_window(0);
    assert_eq!(s.input_target(), Some(0));
    s.note_task_gone(5, 0);
    // The kernel already cleared its routing target on the `destroy` funnel;
    // the WM must stop claiming it too, or the title bar stays "focused".
    assert_eq!(s.focus_idx, FOCUS_NONE);
    assert_eq!(s.input_target(), None);
    // An unfocused window losing its task leaves focus alone.
    s.focus_window(1);
    s.note_task_gone(5, 0); // idempotent
    assert_eq!(s.input_target(), Some(1));
}

#[test]
fn mouse_event_abi_matches_the_kernel() {
    // The WM mirrors the kernel's `env.input_push` kinds because it cannot
    // depend on the kernel; this is the guard that the two stay in step — the
    // same trick `keyboard_routing.rs` uses for the key codes.
    assert_eq!(wm_core::EV_MOUSE_MOVE as u16, kernel_input::EV_MOUSE_MOVE);
    assert_eq!(wm_core::EV_MOUSE_BUTTON as u16, kernel_input::EV_MOUSE_BUTTON);
    assert_eq!(EV_MOUSE_MOVE, 2);
    assert_eq!(EV_MOUSE_BUTTON, 3);
    // And the packed layout `env.input_next` hands back round-trips the fields
    // the WM sends, so an app decoding the i64 sees the same x/y.
    let ev = kernel_input::Event { kind: EV_MOUSE_MOVE, a: 12, b: 34 };
    assert_eq!(ev.pack(), (2i64 << 32) | (12i64 << 16) | 34i64);
    let btn = kernel_input::Event { kind: EV_MOUSE_BUTTON, a: BTN_LEFT as u16, b: 1 };
    assert_eq!(btn.pack() >> 32, 3i64); // kind is the high word
}

// ── DE epic (Sprint 5): task manager ───────────────────────────────────────────

/// A live row as `env.task_list` reports it (handle, name, state, uptime ms).
fn task_row(handle: u32, name: &[u8], state: u8, uptime: u32) -> TaskRow {
    TaskRow::new(handle, name, state, uptime)
}

#[test]
fn task_manager_geometry_fits_the_screen_and_the_columns() {
    let mut s = WmState::new(1280, 720);
    // One row per kernel task slot — the list can never claim a task the engine
    // cannot hold.
    assert_eq!(TM_MAX_ROWS, MAX_WINDOWS);
    let i = s.open_task_manager().unwrap();
    let win = s.windows[i].unwrap();
    assert_eq!(win.kind, WindowKind::System);
    assert_eq!((win.w, win.h), (TM_W, TM_H));
    // Centred on the screen, clear of the menu bar.
    assert!(win.y >= MENUBAR_H);
    assert!(win.right() <= 1280 && win.bottom() <= 720);

    let c = win.content();
    // Header + every row slot fit inside the content area, above the buttons.
    let list = tm_list_rect(c);
    assert_eq!(list.y, c.y + TM_HDR_H);
    assert_eq!(list.h, TM_MAX_ROWS as i32 * TM_ROW_H);
    assert!(list.bottom() < c.bottom());
    for r in 0..TM_MAX_ROWS as u32 {
        let row = tm_row_rect(c, r).unwrap();
        assert_eq!(row.y, list.y + r as i32 * TM_ROW_H);
        assert_eq!(row.h, TM_ROW_H);
        assert!(row.bottom() <= list.bottom());
    }
    assert!(tm_row_rect(c, TM_MAX_ROWS as u32).is_none());
    // The button strip sits between the list and the content's bottom edge.
    let kill = tm_kill_btn(c);
    let refresh = tm_refresh_btn(c);
    assert_eq!(kill.bottom() + TM_PAD, c.bottom());
    assert_eq!(refresh.bottom(), kill.bottom());
    assert_eq!(refresh.x, kill.right() + TM_BTN_GAP);
    assert!(kill.x > c.x && refresh.right() < c.right());
    // Columns are ordered and the last one's 4 glyphs fit the window.
    assert!(TM_COL_ID < TM_COL_NAME && TM_COL_NAME < TM_COL_STATE);
    assert!(TM_COL_STATE < TM_COL_UP && TM_COL_UP < TM_COL_WIN);
    assert!(TM_COL_WIN + 4 * 8 <= c.w);
    // The uptime strip spans the column across exactly `n_rows` rows.
    let up = tm_uptime_rect(c, 3);
    assert_eq!(up.x, c.x + TM_COL_UP);
    assert_eq!(up.h, 3 * TM_ROW_H);
    assert_eq!(tm_uptime_rect(c, 0), Rect::new(c.x + TM_COL_UP, list.y, TM_COL_WIN - TM_COL_UP, 0));
}

#[test]
fn task_manager_row_index_maps_y_to_rows() {
    let c = Rect::new(0, 0, 200, 140);
    assert_eq!(tm_row_index(c, 10, 0), None); // the header row is not a row
    assert_eq!(tm_row_index(c, 10, TM_HDR_H), Some(0));
    assert_eq!(tm_row_index(c, 10, TM_HDR_H + TM_ROW_H - 1), Some(0));
    assert_eq!(tm_row_index(c, 10, TM_HDR_H + TM_ROW_H), Some(1));
    assert_eq!(tm_row_index(c, 10, TM_HDR_H + 7 * TM_ROW_H), Some(7));
    assert_eq!(tm_row_index(c, 10, TM_HDR_H + 8 * TM_ROW_H), None); // past the list
    assert_eq!(tm_row_index(c, 250, TM_HDR_H), None); // outside the window
}

#[test]
fn task_manager_opens_once_and_is_a_system_window() {
    let mut s = WmState::new(1280, 720);
    let i = s.open_task_manager().unwrap();
    assert_eq!(s.task_manager_slot(), Some(i));
    // Idempotent: a second open (menu *and* icon) raises the same window.
    s.open_task_manager();
    assert_eq!(s.window_count(), 1);
    assert_eq!(s.task_manager_slot(), Some(i));
    let win = s.windows[i].unwrap();
    assert_eq!(win.kind, WindowKind::System);
    assert_eq!(win.task, None); // nothing behind it to kill
    assert_eq!(win.title(), b"Task Manager");
    assert_eq!(s.focus_idx, i as u32); // focused → shaded title bar
    // Focused is not "input target": the WM owns it, so the shell keeps keys
    // and no mouse event is delivered anywhere.
    assert_eq!(s.input_target(), None);
    assert!(s.app_mouse(true, BTN_LEFT, 0).is_none());
    // Closing it kills nothing.
    s.close(i);
    assert_eq!(s.pending_kill, NO_ICON);
    assert_eq!(s.window_count(), 0);
    assert_eq!(s.task_manager_slot(), None);
    assert_eq!(s.tm_content(), None);
    // And a closed manager ignores selection / kill requests.
    s.tm_select(0);
    assert_eq!(s.tasks.selected, TM_NO_ROW);
    assert_eq!(s.tm_kill_target(), None);
    s.tm_refresh(); // no content → no damage, no panic
}

#[test]
fn apple_menu_opens_the_task_manager() {
    let mut s = WmState::new(1280, 720);
    s.press(10, 12); // the Apple bar item
    assert_eq!(s.open_menu, BAR_APPLE);
    // E6: the task manager moved here from the (deleted) View menu, alongside
    // the settings window and the power rows.
    let items = menu_items(BAR_APPLE);
    assert_eq!(items.len(), 6);
    assert_eq!(items[1].action, MenuAction::TaskManager);
    let row = drop_row_rect(BAR_APPLE, 1).unwrap();
    s.press(row.x + 4, row.y + 4);
    assert_eq!(s.open_menu, MENU_NONE); // the click fired and closed the menu
    assert_eq!(s.window_count(), 1);
    assert!(s.task_manager_slot().is_some());
}

#[test]
fn apple_menu_settings_and_power_rows() {
    let mut s = WmState::new(1280, 720);
    s.press(10, 12);
    let items = menu_items(BAR_APPLE);
    assert_eq!(items[2].action, MenuAction::Settings);
    assert_eq!(items[3].action, MenuAction::Terminal); // E9
    assert_eq!(items[4].action, MenuAction::Shutdown);
    assert_eq!(items[5].action, MenuAction::Restart);
    // Settings opens the WM-owned window (no task behind it).
    let row = drop_row_rect(BAR_APPLE, 2).unwrap();
    s.press(row.x + 4, row.y + 4);
    assert_eq!(s.window_count(), 1);
    let i = s.settings_slot().unwrap();
    assert_eq!(s.windows[i].unwrap().kind, WindowKind::Settings);
    assert_eq!(s.windows[i].unwrap().task, None);
    assert_eq!(s.input_target(), None); // WM-owned: the shell keeps the keys
    // The power rows only *ask* — the alert's OK is what records the intent.
    // (E9: Terminal took row 3, so Shut Down moved to row 4.)
    s.press(10, 12);
    let row = drop_row_rect(BAR_APPLE, 4).unwrap();
    s.press(row.x + 4, row.y + 4);
    assert_eq!(s.alert.map(|a| a.kind), Some(AlertKind::ConfirmShutdown));
    assert_eq!(s.take_power(), None, "the alert is not yet a decision");
    // Cancel drops it.
    let (_, n) = alert_button_rects(AlertKind::ConfirmShutdown, s.alert.unwrap().rect);
    assert_eq!(n, 2);
    let a = s.alert.unwrap();
    s.press(a.buttons[1].x + 2, a.buttons[1].y + 2); // Cancel
    assert!(s.alert.is_none());
    assert_eq!(s.take_power(), None);
    // OK records it.
    s.press(10, 12);
    let row = drop_row_rect(BAR_APPLE, 5).unwrap();
    s.press(row.x + 4, row.y + 4);
    assert_eq!(s.alert.map(|a| a.kind), Some(AlertKind::ConfirmRestart));
    let a = s.alert.unwrap();
    s.press(a.buttons[0].x + 2, a.buttons[0].y + 2); // OK
    assert!(s.alert.is_none());
    assert_eq!(s.take_power(), Some(PowerAction::Restart));
    assert_eq!(s.take_power(), None, "the intent is taken once");
}

#[test]
fn apple_menu_terminal_uses_the_icon_channel() {
    // E9: Apple ▸ Terminal launches through the icon-spawn channel — with a
    // `term` icon it records the pending spawn (lib.rs executes task_spawn);
    // without one it fails loud with an error alert, never a silent no-op.
    let mut s = WmState::new(1280, 720);
    assert!(s.add_icon(b"term"));
    s.press(10, 12);
    let row = drop_row_rect(BAR_APPLE, 3).unwrap();
    s.press(row.x + 4, row.y + 4);
    assert_eq!(s.open_menu, MENU_NONE);
    assert_eq!(s.take_spawn(), Some(0));

    let mut s2 = WmState::new(1280, 720);
    s2.press(10, 12);
    let row = drop_row_rect(BAR_APPLE, 3).unwrap();
    s2.press(row.x + 4, row.y + 4);
    assert_eq!(s2.take_spawn(), None);
    assert_eq!(s2.alert.map(|a| a.kind), Some(AlertKind::Error));
}

#[test]
fn manifest_parse_skips_comments_blanks_and_crlf() {
    // E9: the desktop.list parse — comments, blank lines, CRLF endings and
    // leading spaces; names are slices of the buffer.
    let buf = b"# registration\n\nterm\r\n  nes  \ngb\ndoom\n";
    let mut out: [&[u8]; MANIFEST_MAX] = [&[]; MANIFEST_MAX];
    let n = parse_manifest(buf, &mut out);
    assert_eq!(n, 4);
    assert_eq!(out[0], b"term");
    assert_eq!(out[1], b"nes");
    assert_eq!(out[2], b"gb");
    assert_eq!(out[3], b"doom");
    // A buffer with no names fills nothing.
    let mut out2: [&[u8]; MANIFEST_MAX] = [&[]; MANIFEST_MAX];
    assert_eq!(parse_manifest(b"# only a comment\n\n", &mut out2), 0);
}

#[test]
fn settings_window_opens_once_with_kernel_defaults() {
    let mut s = WmState::new(1280, 720);
    let i = s.open_settings().unwrap();
    assert_eq!(s.settings_slot(), Some(i));
    s.open_settings(); // idempotent — the menu never stacks windows
    assert_eq!(s.window_count(), 1);
    let win = s.windows[i].unwrap();
    assert_eq!(win.kind, WindowKind::Settings);
    assert_eq!(win.task, None);
    assert_eq!(win.title(), b"System Settings");
    assert_eq!((win.w, win.h), (ST_W, ST_H));
    // The defaults *are* the kernel's defaults, so a fresh WM and a fresh
    // kernel agree without a sync round.
    assert!(!s.settings.pattern);
    assert_eq!(s.settings.mouse_speed, 100);
    assert_eq!(s.settings.repeat_ms, 100);
    assert_eq!(s.settings.volume, 80);
    assert_eq!(s.settings.theme(), Theme::Classic);
    // Closing kills nothing and keeps the values (they outlive the window).
    s.close(i);
    assert_eq!(s.pending_kill, NO_ICON);
    assert_eq!(s.settings.mouse_speed, 100);
    assert_eq!(s.settings_slot(), None);
    assert_eq!(s.st_content(), None);
}

#[test]
fn settings_steps_clamp_and_cycle() {
    let mut sv = SettingsView::new();
    // Mouse: ±25 steps, clamped to the kernel's 25..=400.
    assert!(sv.step(ST_MOUSE, 1));
    assert_eq!(sv.mouse_speed, 125);
    for _ in 0..40 {
        sv.step(ST_MOUSE, -1);
    }
    assert_eq!(sv.mouse_speed, MOUSE_MIN);
    assert!(!sv.step(ST_MOUSE, -1), "at the floor: nothing changes");
    for _ in 0..40 {
        sv.step(ST_MOUSE, 1);
    }
    assert_eq!(sv.mouse_speed, MOUSE_MAX);
    assert!(!sv.step(ST_MOUSE, 1), "at the ceiling: nothing changes");
    // Repeat cycles the presets without wrapping.
    assert_eq!(sv.repeat_ms, 100);
    assert!(sv.step(ST_REPEAT, 1));
    assert_eq!(sv.repeat_ms, 50);
    assert!(!sv.step(ST_REPEAT, 1), "50 ms is the fastest preset");
    assert!(sv.step(ST_REPEAT, -1));
    assert_eq!(sv.repeat_ms, 100);
    assert!(sv.step(ST_REPEAT, -1));
    assert_eq!(sv.repeat_ms, 250);
    assert!(sv.step(ST_REPEAT, -1));
    assert_eq!(sv.repeat_ms, 0);
    assert!(!sv.step(ST_REPEAT, -1), "off is the slowest preset");
    // Volume: ±10, clamped to 0..=100.
    assert_eq!(sv.volume, 80);
    for _ in 0..20 {
        sv.step(ST_VOLUME, -1);
    }
    assert_eq!(sv.volume, VOL_MIN as u32);
    assert!(!sv.step(ST_VOLUME, -1));
    for _ in 0..20 {
        sv.step(ST_VOLUME, 1);
    }
    assert_eq!(sv.volume, VOL_MAX as u32);
    // Theme cycles the three, no wrap.
    assert_eq!(sv.theme, 0);
    assert!(sv.step(ST_THEME, 1));
    assert_eq!(sv.theme(), Theme::Midnight);
    assert!(sv.step(ST_THEME, 1));
    assert_eq!(sv.theme(), Theme::Paper);
    assert!(!sv.step(ST_THEME, 1), "Paper is the last theme");
    assert!(sv.step(ST_THEME, -1));
    assert_eq!(sv.theme(), Theme::Midnight);
    // Pattern toggles; the display rows never change.
    assert!(!sv.pattern);
    assert!(sv.step(ST_PATTERN, 1));
    assert!(sv.pattern);
    assert!(!sv.step(ST_CLOCK, 1), "display rows are read-only");
    assert!(!sv.step(ST_NET, -1));
}

#[test]
fn settings_press_steps_rows_and_damages() {
    let mut s = WmState::new(1280, 720);
    let i = s.open_settings().unwrap();
    let c = s.st_content().unwrap();
    // The hit region and the press agree (the cursor-shape discipline).
    let pb = st_plus_btn(c, ST_MOUSE);
    assert_eq!(s.windows[i].unwrap().hit(pb.x + 2, pb.y + 2), Some(HitRegion::StControl));
    s.dirty.clear();
    s.press(pb.x + 2, pb.y + 2);
    assert_eq!(s.settings.mouse_speed, 125);
    assert_eq!(s.dirty.get(0), Some(st_row_rect(c, ST_MOUSE).unwrap()));
    // The − button steps back down.
    let mb = st_minus_btn(c, ST_MOUSE);
    s.press(mb.x + 2, mb.y + 2);
    assert_eq!(s.settings.mouse_speed, 100);
    // The pattern toggle damages the *whole screen* (desktop-wide), not a row.
    s.dirty.clear();
    let tb = st_toggle_btn(c, ST_PATTERN);
    s.press(tb.x + 2, tb.y + 2);
    assert!(s.settings.pattern);
    assert_eq!(s.dirty.get(0), Some(Rect::new(0, 0, 1280, 720)));
    // The theme row damages the whole screen too.
    s.dirty.clear();
    let tb = st_plus_btn(c, ST_THEME);
    s.press(tb.x + 2, tb.y + 2);
    assert_eq!(s.settings.theme(), Theme::Midnight);
    assert_eq!(s.dirty.get(0), Some(Rect::new(0, 0, 1280, 720)));
    // A press outside every row's buttons changes no value (it only raises):
    // the pattern is still on from the toggle press above, the speed untouched.
    s.press(c.x + 4, c.y + 4); // label area of row 0
    assert!(s.settings.pattern);
    assert_eq!(s.settings.mouse_speed, 100);
}

#[test]
fn fmt_clock_and_net_match_the_kernel_packing() {
    let mut b = [0u8; 24];
    // The kernel's `host_sys_now` packing: sec | min<<8 | hour<<16 |
    // mday<<24 | mon<<32 | (year%100)<<40 | dow<<48 | valid<<56.
    let packed: i64 =
        48 | (23 << 8) | (22 << 16) | (14 << 24) | (12 << 32) | (26 << 40) | (1 << 48) | (1 << 56);
    let n = fmt_clock(&mut b, packed);
    assert_eq!(&b[..n], b"2026-12-14 22:23:48");
    // No valid bit → the placeholder, never a wrong date.
    let n = fmt_clock(&mut b, packed & !(1 << 56));
    assert_eq!(&b[..n], b"no RTC");
    let n = fmt_net(&mut b, 0);
    assert_eq!(&b[..n], b"no network");
    // QEMU's usual 10.0.2.15 (little-endian: low byte first).
    let n = fmt_net(&mut b, 0x0F02_000A);
    assert_eq!(&b[..n], b"IP 10.0.2.15");
    let n = fmt_net(&mut b, u32::MAX);
    assert_eq!(&b[..n], b"IP 255.255.255.255");
}

#[test]
fn task_manager_sync_reports_rows_and_bindings() {
    let mut s = WmState::new(1280, 720);
    // A task the WM launched (bound window) and one the shell launched (no window).
    s.add_icon(b"kbdtest");
    s.complete_spawn(0, 2);
    s.open_task_manager().unwrap();
    let c = s.tm_content().unwrap();
    let live = [
        task_row(1, b"hello", TS_RUNNING, 1234),
        task_row(2, b"kbdtest", TS_SUSPENDED, 99),
    ];
    s.dirty.clear();
    s.sync_tasks(&live, 0);
    assert_eq!(s.tasks.n_rows, 2);
    assert_eq!(s.tasks.rows[0].win, FOCUS_NONE); // hello has no window
    assert_eq!(s.tasks.rows[1].win, 0); // bound to window slot 0
    assert_eq!(s.tasks.rows[1].name(), b"kbdtest");
    assert_eq!(s.tasks.rows[0].state_name(), b"run");
    assert_eq!(s.tasks.rows[1].state_name(), b"wait");
    // Rows appeared from nothing → one whole-list damage, nothing else.
    assert_eq!(s.dirty.len(), 1);
    assert_eq!(s.dirty.get(0), Some(tm_list_rect(c)));
    // The Kill button has no target until a row is selected.
    assert_eq!(s.tm_kill_target(), None);
    s.tm_select(1);
    assert_eq!(s.tm_kill_target(), Some(2));
}

#[test]
fn task_manager_sync_damages_only_what_changed() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"app");
    s.complete_spawn(0, 4);
    s.open_task_manager().unwrap();
    let c = s.tm_content().unwrap();
    // A row appearing from nothing → the whole list, once.
    s.dirty.clear(); // drop the setup damage (icon cell, window focus)
    s.sync_tasks(&[task_row(4, b"app", TS_RUNNING, 100)], 0);
    assert_eq!(s.dirty.len(), 1);
    assert_eq!(s.dirty.get(0), Some(tm_list_rect(c)));
    s.dirty.clear();

    // Only the clock moved → one strip rect, not a per-row rect.
    s.sync_tasks(&[task_row(4, b"app", TS_RUNNING, 600)], TM_POLL_MS);
    assert_eq!(s.dirty.len(), 1);
    assert_eq!(s.dirty.get(0), Some(tm_uptime_rect(c, 1)));
    s.dirty.clear();

    // A state change → that one row's rect.
    s.sync_tasks(&[task_row(4, b"app", TS_SLEEPING, 600)], 2 * TM_POLL_MS);
    assert_eq!(s.dirty.len(), 1);
    assert_eq!(s.dirty.get(0), Some(tm_row_rect(c, 0).unwrap()));
    s.dirty.clear();

    // Nothing changed → nothing damaged (an idle list costs no repaint).
    s.sync_tasks(&[task_row(4, b"app", TS_SLEEPING, 600)], 3 * TM_POLL_MS);
    assert!(s.dirty.is_empty());

    // A second task appears → rows shifted, so the whole list repaints once
    // (per-row damage is skipped when the count changes: it cannot overflow the
    // 8-deep dirty set).
    let two = [
        task_row(4, b"app", TS_SLEEPING, 600),
        task_row(5, b"nes", TS_READY, 1),
    ];
    s.sync_tasks(&two, 4 * TM_POLL_MS);
    assert_eq!(s.dirty.len(), 1);
    assert_eq!(s.dirty.get(0), Some(tm_list_rect(c)));
    assert_eq!(s.tasks.n_rows, 2);
}

#[test]
fn task_manager_poll_is_throttled_and_event_forced() {
    let mut s = WmState::new(1280, 720);
    s.open_task_manager().unwrap(); // the open forced the first poll
    s.sync_tasks(&[task_row(1, b"hello", TS_RUNNING, 10)], 0);
    assert_eq!(s.tasks.n_rows, 1);
    s.dirty.clear();
    // Mid-interval the list is frozen, however fresh the snapshot is.
    s.sync_tasks(&[task_row(1, b"hello", TS_RUNNING, 9999)], 100);
    assert_eq!(s.tasks.rows[0].uptime, 10);
    assert!(s.dirty.is_empty());
    // ...until the interval elapses.
    s.sync_tasks(&[task_row(1, b"hello", TS_RUNNING, 9999)], TM_POLL_MS);
    assert_eq!(s.tasks.rows[0].uptime, 9999);
    // A window event forces an immediate re-poll, mid-interval: spawning the
    // app adds a window, which changes the binding column.
    s.add_icon(b"app");
    s.complete_spawn(0, 7);
    s.sync_tasks(&[task_row(7, b"app", TS_READY, 1)], TM_POLL_MS + 10);
    assert_eq!(s.tasks.n_rows, 1);
    assert_eq!(s.tasks.rows[0].handle, 7);
    assert_eq!(s.tasks.rows[0].win, 1); // the app's window is slot 1
}

#[test]
fn task_manager_lists_exited_tasks_as_rows() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"collatz");
    s.complete_spawn(0, 6);
    s.open_task_manager().unwrap();
    // Alive: listed straight from the snapshot.
    s.sync_tasks(&[task_row(6, b"collatz", TS_RUNNING, 50)], 0);
    assert_eq!(s.tasks.n_rows, 1);
    assert!(s.tasks.rows[0].is_live());
    s.tm_select(0); // Kill targets the *selected* row
    assert_eq!(s.tm_kill_target(), Some(6));
    // The task exits on its own: it leaves `task_list` entirely, but its window
    // stays open showing the banner, so the manager derives an exited row.
    s.note_task_gone(6, 0);
    s.sync_tasks(&[], TM_POLL_MS);
    assert_eq!(s.tasks.n_rows, 1);
    let row = s.tasks.rows[0];
    assert_eq!(row.handle, 6);
    assert_eq!(row.state, TS_EXITED);
    assert_eq!(row.state_name(), b"exit");
    assert_eq!(row.name(), b"collatz"); // the window title is the app name
    assert_eq!(row.win, 0);
    assert!(!row.is_live()); // so Kill ignores it
    assert_eq!(s.tm_kill_target(), None);
    assert!(!s.tm_kill_enabled());
}

#[test]
fn task_manager_row_click_selects_and_focuses() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"app");
    s.complete_spawn(0, 3); // window 0 → task 3
    let tm = s.open_task_manager().unwrap(); // window 1
    s.sync_tasks(&[task_row(3, b"app", TS_RUNNING, 1)], 0);
    let c = s.tm_content().unwrap();
    let row = tm_row_rect(c, 0).unwrap();
    // The manager is focused, so it has no input target; clicking its row hands
    // the keys to the app it names.
    assert_eq!(s.input_target(), None);
    s.press(row.x + 4, row.y + 4);
    assert_eq!(s.tasks.selected, 0);
    assert_eq!(s.focus_idx, 0);
    assert_eq!(s.input_target(), Some(0));
    assert_eq!(s.task_manager_slot(), Some(tm)); // still open, just behind
    // An empty slot below the last row selects nothing.
    let empty = Rect::new(c.x, c.y + TM_HDR_H + TM_ROW_H, c.w, TM_ROW_H);
    s.press(empty.x + 4, empty.y + 4);
    assert_eq!(s.tasks.selected, 0);
}

#[test]
fn task_manager_kill_goes_through_the_confirm_alert() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"app");
    s.complete_spawn(0, 3);
    s.open_task_manager().unwrap();
    s.sync_tasks(&[task_row(3, b"app", TS_RUNNING, 1)], 0);
    let c = s.tm_content().unwrap();
    let row = tm_row_rect(c, 0).unwrap();
    let kill = tm_kill_btn(c);

    // No selection → no target, and the button does nothing.
    assert_eq!(s.tm_kill_target(), None);
    assert!(!s.tm_kill_enabled());
    s.press(kill.x + 4, kill.y + 4);
    assert!(s.alert.is_none());
    assert_eq!(s.kill_confirm, NO_HANDLE);

    // Selecting a live row enables it.
    s.press(row.x + 4, row.y + 4);
    assert_eq!(s.tm_kill_target(), Some(3));
    assert!(s.tm_kill_enabled());

    // Kill asks first: the task is still alive and the intent is only
    // *remembered* — `lib.rs` is the half that calls `task_kill`.
    s.press(kill.x + 4, kill.y + 4);
    assert_eq!(s.alert.map(|a| a.kind), Some(AlertKind::ConfirmKill));
    assert_eq!(s.kill_confirm, 3);
    assert_eq!(s.pending_kill, NO_ICON);
    assert_eq!(s.take_kill(), None);
    // The alert is modal: the row underneath cannot be clicked through it.
    let before = s.tasks.selected;
    s.press(row.x + 4, row.y + 4);
    assert_eq!(s.tasks.selected, before);

    // OK → the intent is recorded and the alert closes.
    let a = s.alert.unwrap();
    s.press(a.buttons[0].x + 2, a.buttons[0].y + 2);
    assert_eq!(s.alert_result, ALERT_OK);
    assert!(s.alert.is_none());
    assert_eq!(s.kill_confirm, NO_HANDLE);
    assert_eq!(s.pending_kill, 3);
    assert_eq!(s.take_kill(), Some(3));
}

#[test]
fn task_manager_kill_cancel_drops_the_intent() {
    let mut s = WmState::new(1280, 720);
    s.ask_kill(9);
    assert_eq!(s.kill_confirm, 9);
    let a = s.alert.unwrap();
    assert_eq!(a.kind, AlertKind::ConfirmKill);
    assert_eq!(a.n_buttons, 2); // OK + Cancel, like Confirm
    s.press(a.buttons[1].x + 2, a.buttons[1].y + 2);
    assert_eq!(s.alert_result, ALERT_CANCEL);
    assert!(s.alert.is_none());
    assert_eq!(s.kill_confirm, NO_HANDLE);
    assert_eq!(s.pending_kill, NO_ICON); // Cancel kills nothing
}

#[test]
fn a_replaced_alert_cannot_kill() {
    let mut s = WmState::new(1280, 720);
    s.ask_kill(5);
    assert_eq!(s.kill_confirm, 5);
    // Only one alert exists at a time; a replacement must not leave a stale
    // handle that the *next* OK would kill.
    s.open_alert(AlertKind::Info);
    assert_eq!(s.kill_confirm, NO_HANDLE);
    let a = s.alert.unwrap();
    s.press(a.buttons[0].x + 2, a.buttons[0].y + 2); // OK
    assert_eq!(s.alert_result, ALERT_OK);
    assert_eq!(s.pending_kill, NO_ICON);
}

#[test]
fn task_manager_refresh_forces_an_immediate_repoll() {
    let mut s = WmState::new(1280, 720);
    s.open_task_manager().unwrap();
    let c = s.tm_content().unwrap();
    s.sync_tasks(&[task_row(1, b"hello", TS_RUNNING, 10)], 0);
    // Mid-interval a plain sync is frozen...
    s.sync_tasks(&[task_row(1, b"hello", TS_RUNNING, 20)], 100);
    assert_eq!(s.tasks.rows[0].uptime, 10);
    // ...but Refresh repaints the list now and polls on the next frame.
    let rb = tm_refresh_btn(c);
    s.dirty.clear();
    s.press(rb.x + 2, rb.y + 2);
    assert_eq!(s.dirty.get(0), Some(tm_list_rect(c)));
    s.sync_tasks(&[task_row(1, b"hello", TS_RUNNING, 20)], 100);
    assert_eq!(s.tasks.rows[0].uptime, 20);
}

#[test]
fn system_icon_opens_the_manager_instead_of_spawning() {
    let mut s = WmState::new(1280, 720);
    assert!(s.add_system_icon(TM_ICON_NAME));
    assert_eq!(s.icon_count, 1);
    assert!(s.icons[0].unwrap().system);
    // A duplicate is refused...
    assert!(!s.add_system_icon(TM_ICON_NAME));
    // ...and an app that owns the name wins (no shadowing a real task).
    let mut s2 = WmState::new(1280, 720);
    s2.add_icon(b"taskmgr");
    assert!(!s2.add_system_icon(TM_ICON_NAME));
    assert!(!s2.icons[0].unwrap().system);

    // Clicking it opens the window and records no spawn intent.
    let cell = icon_cell(0);
    s.press(cell.x + 5, cell.y + 5);
    assert_eq!(s.pressed_icon, 0);
    s.cursor.x = cell.x + 5;
    s.cursor.y = cell.y + 5;
    s.release();
    assert_eq!(s.pending_spawn, NO_ICON);
    assert_eq!(s.window_count(), 1);
    assert!(s.task_manager_slot().is_some());
}

#[test]
fn task_state_codes_match_the_kernel() {
    // `env.task_list` record field 3 maps `task::TaskState` onto these codes
    // (`host_task_list` in kernel/src/wasm/engine.rs); the WM mirrors them
    // because it cannot depend on the kernel.  `task.rs` owns the scheduler's
    // task table so it is not `#[path]`-includable like `input.rs` is — this
    // pins the literals the kernel writes instead.
    assert_eq!(
        (TS_READY, TS_RUNNING, TS_SUSPENDED, TS_SLEEPING),
        (0u8, 1u8, 2u8, 3u8)
    );
    assert_eq!(TS_EXITED, 4); // WM-invented: the kernel has no dead-task state
    assert_eq!(task_row(1, b"x", TS_SUSPENDED, 5).state_name(), b"wait");
    assert_eq!(task_row(1, b"x", TS_RUNNING, 0).state_name(), b"run");
    assert_eq!(task_row(1, b"x", TS_READY, 0).state_name(), b"ready");
    assert_eq!(task_row(1, b"x", TS_SLEEPING, 0).state_name(), b"sleep");
    assert_eq!(task_row(1, b"x", TS_EXITED, 0).state_name(), b"exit");
    // Names are truncated to the column and never overflow it.
    let long = task_row(1, b"a-very-long-task-name", TS_READY, 0);
    assert_eq!(long.name().len(), TM_NAME_MAX);
    assert_eq!(long.name_len, TM_NAME_MAX as u8);
}

#[test]
fn focused_window_of_a_dead_task_is_not_an_input_target() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"app");
    s.complete_spawn(0, 3);
    assert_eq!(s.input_target(), Some(0));
    // The task exits: `note_task_gone` drops focus, but the task manager's row
    // click re-focuses the banner window — which must not become a target (the
    // kernel has no queue for a dead slot).
    s.note_task_gone(3, 0);
    s.focus_window(0);
    assert_eq!(s.input_target(), None);
    assert!(s.app_mouse(true, BTN_LEFT, 0).is_none());
    // Closing the banner window leaves nothing focused.
    s.close(0);
    assert_eq!(s.input_target(), None);
}

#[test]
fn cursor_shape_tracks_resize_edges_and_corners() {
    // E2 Sprint 4 (2.6): the pointer's shape is derived from the same
    // hit-testing the press path uses.
    let mut s = WmState::new(1280, 720);
    s.layout(Layout::Selftest); // win1 (100,100,320,200) z=1; win2 (200,180,320,200) z=2
    // win2 rect (200,180)-(520,380); resize zone is 8 px inside each edge.
    assert_eq!(s.cursor_shape_at(300, 182), CursorShape::ResizeNS);
    assert_eq!(s.cursor_shape_at(300, 376), CursorShape::ResizeNS);
    assert_eq!(s.cursor_shape_at(202, 300), CursorShape::ResizeEW);
    assert_eq!(s.cursor_shape_at(516, 300), CursorShape::ResizeEW);
    // A corner sets two edge bits → diagonal.
    assert_eq!(s.cursor_shape_at(202, 182), CursorShape::ResizeDiag);
    assert_eq!(s.cursor_shape_at(516, 376), CursorShape::ResizeDiag);
    // Inside content (unbound window) and off every window: arrow.
    assert_eq!(s.cursor_shape_at(300, 300), CursorShape::Arrow);
    assert_eq!(s.cursor_shape_at(900, 600), CursorShape::Arrow);
    // The title bar is not a resize edge.
    assert_eq!(s.cursor_shape_at(300, 190), CursorShape::Arrow);
}

#[test]
fn cursor_shape_is_an_ibeam_over_console_text_only() {
    let mut s = WmState::new(1280, 720);
    s.add_icon(b"hello");
    s.complete_spawn(0, 3); // console window bound to task 3
    let idx = s.windows.iter().position(|w| w.is_some()).unwrap();
    let r = s.windows[idx].unwrap().rect();
    let cx = r.x + r.w / 2;
    let cy = r.y + TITLEBAR_H + 5; // inside the console text area
    assert_eq!(s.cursor_shape_at(cx, cy), CursorShape::IBeam);
    // Once the window is a GUI window its content is app pixels, not text.
    s.mark_gui(idx, 0, 160, 144);
    assert_eq!(s.cursor_shape_at(cx, cy), CursorShape::Arrow);
}

#[test]
fn dilate8_grow_preserves_the_shape_and_adds_a_full_border() {
    // E2 Sprint 4 follow-up: the cursor's one-pixel border geometry.
    let mut out = [0u8; (CURSOR_H + 2) as usize];

    // An empty shape dilates to empty.
    let empty = [0u8; CURSOR_H as usize];
    dilate8_grow(&empty, &mut out);
    assert!(out.iter().all(|&b| b == 0));

    // The arrow: every input pixel survives at (row + 1, col), and every
    // output pixel has a set neighbour-or-self in the input — i.e. the ring
    // is exactly the shape dilated, nothing invented.
    dilate8_grow(&CURSOR_ARROW, &mut out);
    for (row, &bits) in CURSOR_ARROW.iter().enumerate() {
        assert_eq!(out[row + 1] & bits, bits, "row {row} lost pixels");
    }
    // The shape touches the sprite's top edge (row 0 = 0x80), so the grown
    // ring must still carry a border above it.
    assert_ne!(out[0], 0, "the top border must exist despite the edge touch");
    for row in 0..out.len() {
        let m = out[row];
        if m == 0 { continue; }
        let r = row as i32 - 1;
        let mut supported = false;
        for col in 0..8 {
            if (m >> (7 - col)) & 1 == 0 { continue; }
            let c = col as i32 - 1;
            for dr in -1..=1 {
                for dc in -1..=1 {
                    let (rr, cc) = (r + dr, c + dc);
                    if rr < 0 || rr >= CURSOR_H as i32 || cc < 0 || cc > 7 { continue; }
                    if (CURSOR_ARROW[rr as usize] >> (7 - cc as u32)) & 1 == 1 {
                        supported = true;
                    }
                }
            }
        }
        assert!(supported, "row {row} of the border has a pixel with no source");
    }
}

#[test]
fn dilate8_grow_of_a_single_pixel_covers_its_neighbourhood() {
    // One pixel at (row 0, col 0) → a 3×3 block in the grown ring, and the
    // block's own corner pixels exist because the ring grows by one side.
    let bits = [0x80u8, 0x00, 0x00];
    let mut out = [0u8; 5];
    dilate8_grow(&bits, &mut out);
    // A single pixel dilates to its 3×3 neighbourhood: in the grown ring that
    // is sprite rows -1..1 → ring rows 0..2, sprite cols -1..1 → ring cols 0..2.
    assert_eq!(out[0], 0xE0);
    assert_eq!(out[1], 0xE0);
    assert_eq!(out[2], 0xE0);
    assert_eq!(out[3], 0x00);
    assert_eq!(out[4], 0x00);
}
