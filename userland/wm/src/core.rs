//! WM core state machine — pure logic, no host calls (WM epic).
//!
//! Events in → state out.  No WASM/host dependencies and no allocation: this
//! file is the unit-test surface for Sprints 2–5 (hit-testing, dragging,
//! resizing, menus, alerts).  It compiles and runs on the host via a `#[path]`
//! include from `wasm-test/tests/wm_core.rs`, and as a `no_std` module of the
//! `wm` wasm crate.  The renderer reads this state and issues host draw calls;
//! the input path feeds mouse readings in.
#![allow(dead_code)] // Sprint-2 scaffold: some items land in Sprints 3–5.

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

/// Maximum dirty rectangles tracked per frame.  Overlapping rects are *not*
/// merged (the renderer restores each); adds past capacity are dropped.
pub const MAX_DIRTY: usize = 8;

/// Window title-bar height (px) — the drag handle.
pub const TITLEBAR_H: i32 = 24;
/// Window title capacity in bytes (fixed, no allocation).
pub const TITLE_MAX: usize = 16;
/// Side (px) of the close / zoom boxes in the title bar.
pub const BOX: i32 = 12;
/// Inset (px) of the boxes from the title-bar edges.
pub const BOX_MARGIN: i32 = 4;

/// Sentinel meaning "no drag in progress".
pub const NO_DRAG: u32 = u32::MAX;

/// What a press landed on inside a window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HitRegion {
    /// Close box (left of the title bar) — press closes the window.
    CloseBox,
    /// Zoom box (right of the title bar) — inert until Sprint 3.
    ZoomBox,
    /// Title bar outside the boxes — press raises + begins a drag.
    TitleBar,
    /// Everything below the title bar — press raises only.
    Content,
}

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

    /// Clip to `[0, width) × `[0, height)`; `None` when nothing remains.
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

    /// Contains a point (edges exclusive on right/bottom).
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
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

/// A window.  `z` is the stacking order — higher is in front.  The title is a
/// fixed-size byte array (no allocator); [`Window::title`] slices it.
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub z: i32,
    pub title: [u8; TITLE_MAX],
    pub title_len: u8,
}

impl Window {
    /// The title bytes (never NUL-terminated; length is [`Window::title_len`]).
    pub fn title(&self) -> &[u8] {
        &self.title[..self.title_len as usize]
    }

    /// Set the title from `s` (truncated to [`TITLE_MAX`]).
    pub fn set_title(&mut self, s: &[u8]) {
        let n = s.len().min(TITLE_MAX);
        self.title = [0u8; TITLE_MAX];
        self.title[..n].copy_from_slice(&s[..n]);
        self.title_len = n as u8;
    }

    pub fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, self.h)
    }

    /// Close box: title-bar left.
    pub fn close_box(&self) -> Rect {
        Rect::new(self.x + BOX_MARGIN, self.y + BOX_MARGIN, BOX, BOX)
    }

    /// Zoom box: title-bar right (inert until Sprint 3).
    pub fn zoom_box(&self) -> Rect {
        Rect::new(self.x + self.w - BOX_MARGIN - BOX, self.y + BOX_MARGIN, BOX, BOX)
    }

    /// Title-bar strip (drag handle), spanning the full window width.
    pub fn title_bar(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, TITLEBAR_H)
    }

    /// Content area below the title bar.
    pub fn content(&self) -> Rect {
        Rect::new(self.x, self.y + TITLEBAR_H, self.w, self.h - TITLEBAR_H)
    }

    /// Which region of this window contains `(x, y)`, if any.
    pub fn hit(&self, x: i32, y: i32) -> Option<HitRegion> {
        if !self.rect().contains(x, y) {
            return None;
        }
        if self.close_box().contains(x, y) {
            Some(HitRegion::CloseBox)
        } else if self.zoom_box().contains(x, y) {
            Some(HitRegion::ZoomBox)
        } else if self.title_bar().contains(x, y) {
            Some(HitRegion::TitleBar)
        } else {
            Some(HitRegion::Content)
        }
    }
}

// ── Dirty-rectangle set ────────────────────────────────────────────────────────

/// A small fixed-capacity set of dirty rectangles.  Overlapping rects are
/// *not* merged here (kept simple — the renderer restores each).  Adds past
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

/// Initial window arrangement, selected by the launch argument.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    /// One demo window, centred.
    Demo,
    /// `n` cascaded windows (clamped to [`MAX_WINDOWS`]).
    Cascade(u32),
    /// Fixed positions for the deterministic selftest.
    Selftest,
}

/// The complete window-manager state: cursor, window list with z-order and
/// drag state, and the dirty-rect set the renderer drains each frame.
pub struct WmState {
    pub cursor: Cursor,
    pub windows: [Option<Window>; MAX_WINDOWS],
    pub dirty: DirtySet,
    pub screen_w: i32,
    pub screen_h: i32,
    /// Highest z assigned so far; raising assigns `z_top + 1`.
    pub z_top: i32,
    /// Id of the window being dragged, or [`NO_DRAG`].
    pub drag_id: u32,
    /// Cursor-minus-window-origin at drag start (the grab offset).
    pub grab_dx: i32,
    pub grab_dy: i32,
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
            z_top: 0,
            drag_id: NO_DRAG,
            grab_dx: 0,
            grab_dy: 0,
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

    /// The window being dragged, if any.
    pub fn dragging(&self) -> Option<&Window> {
        self.windows.iter().flatten().find(|w| w.id == self.drag_id)
    }

    // ── Window management ────────────────────────────────────────────────────

    /// Insert a window into the first free slot (or replace nothing).  Returns
    /// its index, or `None` when the list is full.
    pub fn add_window(&mut self, mut win: Window) -> Option<usize> {
        for (i, slot) in self.windows.iter_mut().enumerate() {
            if slot.is_none() {
                win.z = self.z_top + 1;
                self.z_top = win.z;
                *slot = Some(win);
                return Some(i);
            }
        }
        None
    }

    /// Raise a window to the top of the z-order and damage its rect (the
    /// pixels it now covers changed).
    pub fn raise(&mut self, idx: usize) {
        if let Some(win) = self.windows[idx].as_mut() {
            self.z_top += 1;
            win.z = self.z_top;
            self.dirty.add(win.rect());
        }
    }

    /// Close a window: remove it and damage its rect so the renderer restores
    /// whatever was underneath.
    pub fn close(&mut self, idx: usize) {
        if let Some(win) = self.windows[idx].take() {
            self.dirty.add(win.rect());
            if self.drag_id == win.id {
                self.drag_id = NO_DRAG;
            }
        }
    }

    /// Window indices ordered back-to-front by z (paint order).  Entries past
    /// the window count are [`MAX_WINDOWS`]-sentinel `usize::MAX`.
    pub fn paint_order(&self) -> [usize; MAX_WINDOWS] {
        let mut order = [usize::MAX; MAX_WINDOWS];
        let mut n = 0;
        // Insertion sort over live windows by z (stable enough for ≤8).
        let mut sorted: [(i32, usize); MAX_WINDOWS] = [(0, usize::MAX); MAX_WINDOWS];
        let mut count = 0;
        for (i, w) in self.windows.iter().enumerate() {
            if let Some(win) = w {
                sorted[count] = (win.z, i);
                count += 1;
            }
        }
        let mut j = count;
        while j > 0 {
            j -= 1;
            let mut k = j;
            while k > 0 && sorted[k - 1].0 > sorted[k].0 {
                sorted.swap(k - 1, k);
                k -= 1;
            }
        }
        for t in 0..count {
            order[n] = sorted[t].1;
            n += 1;
        }
        order
    }

    // ── Mouse input (pure; the renderer feeds edges from mouse_state) ───────

    /// Frontmost window hit at `(x, y)`, with the region pressed.
    pub fn hit(&self, x: i32, y: i32) -> Option<(usize, HitRegion)> {
        let mut best: Option<(usize, HitRegion, i32)> = None;
        for (i, w) in self.windows.iter().enumerate() {
            if let Some(win) = w {
                if let Some(region) = win.hit(x, y) {
                    match best {
                        Some((_, _, bz)) if bz >= win.z => {}
                        _ => best = Some((i, region, win.z)),
                    }
                }
            }
        }
        best.map(|(i, r, _)| (i, r))
    }

    /// Left-button press at `(x, y)`: close box closes, title bar raises +
    /// grabs for dragging, content raises, zoom box is inert (Sprint 3).
    pub fn press(&mut self, x: i32, y: i32) {
        let (idx, region) = match self.hit(x, y) {
            Some(h) => h,
            None => return,
        };
        match region {
            HitRegion::CloseBox => self.close(idx),
            HitRegion::ZoomBox => {} // inert until Sprint 3
            HitRegion::TitleBar => {
                self.raise(idx);
                if let Some(win) = self.windows[idx].as_ref() {
                    self.drag_id = win.id;
                    self.grab_dx = x - win.x;
                    self.grab_dy = y - win.y;
                }
            }
            HitRegion::Content => self.raise(idx),
        }
    }

    /// Cursor motion: while dragging, move the grabbed window with the cursor
    /// (grab offset preserved), clamped to the screen and to `y ≥ MENUBAR_H`.
    /// Damages the old and new rects so no ghost trail accumulates.
    pub fn move_to(&mut self, x: i32, y: i32) {
        let drag = self.drag_id;
        if drag == NO_DRAG {
            return;
        }
        let idx = match self.windows.iter().position(|w| w.map_or(false, |w| w.id == drag)) {
            Some(i) => i,
            None => return,
        };
        let win = self.windows[idx].unwrap();
        let old = win.rect();
        let nx = (x - self.grab_dx).max(0).min(self.screen_w.saturating_sub(win.w).max(0));
        let ny = (y - self.grab_dy).max(MENUBAR_H).min(self.screen_h.saturating_sub(win.h).max(MENUBAR_H));
        if nx == win.x && ny == win.y {
            return; // clamped into the same place — nothing changed
        }
        let mut win = win;
        win.x = nx;
        win.y = ny;
        self.windows[idx] = Some(win);
        self.dirty.add(old);
        self.dirty.add(win.rect());
    }

    /// Left-button release: end the drag.
    pub fn release(&mut self) {
        self.drag_id = NO_DRAG;
    }

    // ── Initial layouts ──────────────────────────────────────────────────────

    /// Build the initial window arrangement for a launch mode.
    pub fn layout(&mut self, mode: Layout) {
        self.windows = [None; MAX_WINDOWS];
        self.z_top = 0;
        self.drag_id = NO_DRAG;
        self.dirty.clear();
        let (ww, wh) = (320, 200);
        match mode {
            Layout::Demo => {
                let win = self.blank_window(1);
                self.add_window(win_at(win, (self.screen_w - ww) / 2, (self.screen_h - wh) / 2, b"Demo Window"));
            }
            Layout::Cascade(n) => {
                for i in 0..n.min(MAX_WINDOWS as u32) {
                    let x = MENUBAR_H + 32 + i as i32 * 24;
                    let y = MENUBAR_H + 32 + i as i32 * 24;
                    let mut win = win_at(self.blank_window(i + 1), x, y, b"");
                    let label = cascade_title(i + 1);
                    win.set_title(label);
                    self.add_window(win);
                }
            }
            Layout::Selftest => {
                self.add_window(win_at(self.blank_window(1), 100, 100, b"Alpha"));
                self.add_window(win_at(self.blank_window(2), 200, 180, b"Beta"));
            }
        }
    }

    fn blank_window(&self, id: u32) -> Window {
        Window {
            id,
            x: 0,
            y: 0,
            w: 320,
            h: 200,
            z: 0,
            title: [0u8; TITLE_MAX],
            title_len: 0,
        }
    }
}

/// A blank window placed at `(x, y)`.
fn win_at(mut win: Window, x: i32, y: i32, title: &[u8]) -> Window {
    win.x = x;
    win.y = y;
    win.set_title(title);
    win
}

/// `Window 1`-style titles for cascade mode (digits only, no formatting deps).
fn cascade_title(n: u32) -> &'static [u8] {
    match n {
        1 => b"Window 1",
        2 => b"Window 2",
        3 => b"Window 3",
        4 => b"Window 4",
        5 => b"Window 5",
        6 => b"Window 6",
        7 => b"Window 7",
        _ => b"Window 8",
    }
}