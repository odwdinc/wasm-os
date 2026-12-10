//! WM core state machine — pure logic, no host calls (WM epic).
//!
//! Events in → state out.  No WASM/host dependencies and no allocation: this
//! file is the unit-test surface for Sprints 1–5 (hit-testing, dragging,
//! resizing, menus, alerts).  It compiles and runs on the host via a `#[path]`
//! include from `wasm-test/tests/wm_core.rs`, and as a `no_std` module of the
//! `wm` wasm crate.  The renderer (`lib.rs`) reads this state and issues host
//! draw calls; the input path feeds mouse readings in.
#![allow(dead_code)] // Sprint-1 scaffold (window list, button masks) is filled in by Sprints 2–5.

// ── Constants ────────────────────────────────────────────────────────────────

/// Maximum number of windows (fixed array, no allocation).
pub const MAX_WINDOWS: usize = 8;

/// Height (px) of the menu-bar strip at the top of the screen.
pub const MENUBAR_H: i32 = 24;

/// Cursor-arrow footprint at scale 1 (drawn at [`CURSOR_SCALE`]).
pub const CURSOR_W: i32 = 8;
pub const CURSOR_H: i32 = 11;
pub const CURSOR_SCALE: i32 = 2;

/// Button-mask bits, matching the `env.mouse_state` packing.
pub const BTN_LEFT: u32 = 1;
pub const BTN_RIGHT: u32 = 2;
pub const BTN_MIDDLE: u32 = 4;

/// Maximum dirty rectangles tracked per frame.  Sprint 1 needs only the old
/// and new cursor rect; Sprints 2–5 add window/menubar damage.
pub const MAX_DIRTY: usize = 8;

// ── Geometry ──────────────────────────────────────────────────────────────────

/// Axis-aligned rectangle in framebuffer pixels (top-left origin).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w, h }
    }

    /// True when the rect covers no pixels.
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    /// Right edge (exclusive), saturating.
    pub fn right(&self) -> i32 {
        self.x.saturating_add(self.w)
    }

    /// Bottom edge (exclusive), saturating.
    pub fn bottom(&self) -> i32 {
        self.y.saturating_add(self.h)
    }

    /// Clip to `[0, width) × [0, height)`; `None` when nothing remains.
    pub fn clipped(&self, width: i32, height: i32) -> Option<Rect> {
        let x0 = self.x.max(0);
        let y0 = self.y.max(0);
        let x1 = self.right().min(width);
        let y1 = self.bottom().min(height);
        if x0 >= x1 || y0 >= y1 {
            None
        } else {
            Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
        }
    }
}

/// The mouse cursor, tracked from `env.mouse_state` readings.
#[derive(Clone, Copy, Default, Debug)]
pub struct Cursor {
    pub x: i32,
    pub y: i32,
    pub buttons: u32,
    /// Previous button mask, so the caller can derive press/release edges.
    pub buttons_prev: u32,
}

impl Cursor {
    /// Screen-space rect the cursor arrow occupies (scale applied).
    pub fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, CURSOR_W * CURSOR_SCALE, CURSOR_H * CURSOR_SCALE)
    }
}

/// A window.  Sprint 2 populates and hit-tests these; Sprint 1 keeps the list
/// empty.  `z` is the stacking order — higher is in front.
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub z: i32,
}

// ── Dirty-rectangle set ────────────────────────────────────────────────────────

/// A small fixed-capacity set of dirty rectangles.  Overlapping rects are
/// *not* merged here (kept simple — the renderer redraws each).  Adds past
/// capacity are dropped; callers drain the set every frame.
#[derive(Clone, Copy)]
pub struct DirtySet {
    rects: [Rect; MAX_DIRTY],
    len: usize,
}

impl DirtySet {
    /// An empty set.
    pub fn new() -> Self {
        DirtySet {
            rects: [Rect::new(0, 0, 0, 0); MAX_DIRTY],
            len: 0,
        }
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, i: usize) -> Option<Rect> {
        if i < self.len {
            Some(self.rects[i])
        } else {
            None
        }
    }

    /// Add a rect (ignored if empty; dropped if the set is full).
    pub fn add(&mut self, r: Rect) {
        if r.is_empty() {
            return;
        }
        if self.len < MAX_DIRTY {
            self.rects[self.len] = r;
            self.len += 1;
        }
    }
}

impl Default for DirtySet {
    fn default() -> Self {
        DirtySet::new()
    }
}

// ── WM state ───────────────────────────────────────────────────────────────────

/// The complete window-manager state: cursor, (empty-for-now) window list,
/// and the dirty-rect set the renderer drains each frame.
pub struct WmState {
    pub cursor: Cursor,
    pub windows: [Option<Window>; MAX_WINDOWS],
    pub dirty: DirtySet,
    pub screen_w: i32,
    pub screen_h: i32,
    /// `uptime_ms` at the last full repaint (drives the ~4 Hz insurance
    /// repaint; GUI mode already prevents clobbering, so this is cheap
    /// insurance, not load-bearing).
    pub last_full_repaint_ms: u64,
}

impl WmState {
    /// New state: cursor centred on a `screen_w × screen_h` screen, no windows.
    pub fn new(screen_w: i32, screen_h: i32) -> Self {
        WmState {
            cursor: Cursor {
                x: screen_w / 2,
                y: screen_h / 2,
                buttons: 0,
                buttons_prev: 0,
            },
            windows: [None, None, None, None, None, None, None, None],
            dirty: DirtySet::new(),
            screen_w,
            screen_h,
            last_full_repaint_ms: 0,
        }
    }

    /// Feed a raw `env.mouse_state` reading into the cursor.  Adds the old and
    /// new cursor rects to the dirty set so no ghost trail accumulates.
    /// Returns `(pressed, released)` button-edge masks for the caller.
    ///
    /// `packed` layout (from `env.mouse_state`): bits 0–15 = x, 16–31 = y,
    /// 32–34 = button mask.
    pub fn update_cursor(&mut self, packed: i64) -> (u32, u32) {
        let x = (packed & 0xFFFF) as i32;
        let y = ((packed >> 16) & 0xFFFF) as i32;
        let buttons = ((packed >> 32) & 0x7) as u32;

        let old_rect = self.cursor.rect();
        let max_x = self.screen_w.saturating_sub(1);
        let max_y = self.screen_h.saturating_sub(1);
        let new_x = if x < 0 { 0 } else if x > max_x { max_x } else { x };
        let new_y = if y < 0 { 0 } else if y > max_y { max_y } else { y };
        let moved = new_x != self.cursor.x || new_y != self.cursor.y;
        self.cursor.x = new_x;
        self.cursor.y = new_y;
        let new_rect = self.cursor.rect();

        let pressed = buttons & !self.cursor.buttons_prev;
        let released = !buttons & self.cursor.buttons_prev;
        self.cursor.buttons = buttons;
        self.cursor.buttons_prev = buttons;

        // Only damage when the cursor actually moved — idle frames then cost
        // nothing (the drawn cursor simply persists).  Old *and* new rects so
        // a small move can't leave a ghost of the uncovered part.
        if moved {
            self.dirty.add(old_rect.clipped(self.screen_w, self.screen_h).unwrap_or_else(|| Rect::new(0, 0, 0, 0)));
            self.dirty.add(new_rect.clipped(self.screen_w, self.screen_h).unwrap_or_else(|| Rect::new(0, 0, 0, 0)));
        }
        (pressed, released)
    }

    /// Number of live windows.
    pub fn window_count(&self) -> usize {
        self.windows.iter().filter(|w| w.is_some()).count()
    }
}