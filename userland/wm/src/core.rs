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

/// Sentinel meaning "no drag / resize in progress".
pub const NO_DRAG: u32 = u32::MAX;

/// Width (px) of the resize hot zone inside each window edge (Sprint 3).
pub const RESIZE_ZONE: i32 = 8;
/// Minimum window size (px) — a window can never be resized smaller than this.
pub const MIN_W: i32 = 96;
pub const MIN_H: i32 = 64;

/// Resize-edge bit masks (a press in a corner sets two bits).
pub const EDGE_LEFT: u32 = 1;
pub const EDGE_RIGHT: u32 = 2;
pub const EDGE_TOP: u32 = 4;
pub const EDGE_BOTTOM: u32 = 8;

/// What a press landed on inside a window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HitRegion {
    /// Close box (left of the title bar) — press closes the window.
    CloseBox,
    /// Zoom box (right of the title bar) — press toggles maximize/restore.
    ZoomBox,
    /// Within [`RESIZE_ZONE`] of an edge/corner (outside the boxes) — press
    /// begins a live resize of the grabbed edge(s).
    Resize,
    /// Title bar outside the boxes and resize zones — press raises + drags.
    TitleBar,
    /// Everything else — press raises only.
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
    /// True while the window is maximized (zoomed) by [`WmState::toggle_zoom`].
    pub zoomed: bool,
    /// The window's rect before the last zoom (what "restore" puts back);
    /// meaningless when [`Window::zoomed`] is false.
    pub saved: Rect,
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

    /// Right edge (exclusive), saturating.
    pub fn right(&self) -> i32 {
        self.rect().right()
    }

    /// Bottom edge (exclusive), saturating.
    pub fn bottom(&self) -> i32 {
        self.rect().bottom()
    }

    /// Close box: title-bar left.
    pub fn close_box(&self) -> Rect {
        Rect::new(self.x + BOX_MARGIN, self.y + BOX_MARGIN, BOX, BOX)
    }

    /// Zoom box: title-bar right — press toggles maximize/restore.
    pub fn zoom_box(&self) -> Rect {
        Rect::new(self.x + self.w - BOX_MARGIN - BOX, self.y + BOX_MARGIN, BOX, BOX)
    }

    /// Bit mask of the resize edges/corners whose [`RESIZE_ZONE`] strip
    /// contains `(x, y)` (0 when the point is in the middle of the window).
    /// Meaningful only for points inside the window rect.
    pub fn resize_mask(&self, x: i32, y: i32) -> u32 {
        let mut m = 0u32;
        if x < self.x + RESIZE_ZONE {
            m |= EDGE_LEFT;
        }
        if x >= self.right() - RESIZE_ZONE {
            m |= EDGE_RIGHT;
        }
        if y < self.y + RESIZE_ZONE {
            m |= EDGE_TOP;
        }
        if y >= self.bottom() - RESIZE_ZONE {
            m |= EDGE_BOTTOM;
        }
        m
    }

    /// Title-bar strip (drag handle), spanning the full window width.
    pub fn title_bar(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, TITLEBAR_H)
    }

    /// Content area below the title bar.
    pub fn content(&self) -> Rect {
        Rect::new(self.x, self.y + TITLEBAR_H, self.w, self.h - TITLEBAR_H)
    }

    /// Which region of this window contains `(x, y)`, if any.  The title-bar
    /// boxes win over the resize zones they overlap; resize zones win over
    /// the title bar / content strips they sit inside.
    pub fn hit(&self, x: i32, y: i32) -> Option<HitRegion> {
        if !self.rect().contains(x, y) {
            return None;
        }
        if self.close_box().contains(x, y) {
            Some(HitRegion::CloseBox)
        } else if self.zoom_box().contains(x, y) {
            Some(HitRegion::ZoomBox)
        } else if self.resize_mask(x, y) != 0 {
            Some(HitRegion::Resize)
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
    /// Id of the window being resized, or [`NO_DRAG`].
    pub resize_id: u32,
    /// Edge/corner bits grabbed at resize start (see [`EDGE_LEFT`] & friends).
    pub resize_edges: u32,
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
            resize_id: NO_DRAG,
            resize_edges: 0,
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
            if self.resize_id == win.id {
                self.resize_id = NO_DRAG;
                self.resize_edges = 0;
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

    /// Left-button press at `(x, y)`: close box closes, zoom box raises +
    /// toggles maximize, an edge resize zone raises + grabs for resizing, the
    /// title bar raises + grabs for dragging, content raises.
    pub fn press(&mut self, x: i32, y: i32) {
        let (idx, region) = match self.hit(x, y) {
            Some(h) => h,
            None => return,
        };
        match region {
            HitRegion::CloseBox => self.close(idx),
            HitRegion::ZoomBox => {
                self.raise(idx);
                self.toggle_zoom(idx);
            }
            HitRegion::Resize => {
                self.raise(idx);
                if let Some(win) = self.windows[idx].as_ref() {
                    self.resize_id = win.id;
                    self.resize_edges = win.resize_mask(x, y);
                }
            }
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

    /// Cursor motion: dispatches to [`WmState::drag_to`] (move) or
    /// [`WmState::resize_to`] depending on what the last press grabbed.
    pub fn move_to(&mut self, x: i32, y: i32) {
        if self.drag_id != NO_DRAG {
            self.drag_to(x, y);
        } else if self.resize_id != NO_DRAG {
            self.resize_to(x, y);
        }
    }

    /// Move the dragged window with the cursor (grab offset preserved),
    /// clamped to the screen and to `y ≥ MENUBAR_H`.  Damages the old and new
    /// rects so no ghost trail accumulates.
    pub fn drag_to(&mut self, x: i32, y: i32) {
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

    /// Resize the grabbed window: each grabbed edge follows the cursor, the
    /// opposite edge stays fixed.  Clamped to the minimum size
    /// ([`MIN_W`]×[`MIN_H`]) and to the screen (`y ≥ MENUBAR_H`, right/bottom
    /// inside the screen).  Damages the old and new rects each step.
    pub fn resize_to(&mut self, x: i32, y: i32) {
        let rid = self.resize_id;
        if rid == NO_DRAG {
            return;
        }
        let idx = match self.windows.iter().position(|w| w.map_or(false, |w| w.id == rid)) {
            Some(i) => i,
            None => return,
        };
        let win = self.windows[idx].unwrap();
        let old = win.rect();
        let mask = self.resize_edges;
        let mut nx = win.x;
        let mut ny = win.y;
        let mut nr = win.right();
        let mut nb = win.bottom();
        if mask & EDGE_LEFT != 0 {
            // Origin follows the cursor; never past the fixed right edge minus
            // the minimum width, nor off the left of the screen.
            nx = x.max(0).min(nr - MIN_W);
        }
        if mask & EDGE_RIGHT != 0 {
            // Right edge follows the cursor; never inside the minimum width,
            // nor past the right of the screen.
            nr = x.max(nx + MIN_W).min(self.screen_w);
        }
        if mask & EDGE_TOP != 0 {
            ny = y.max(MENUBAR_H).min(nb - MIN_H);
        }
        if mask & EDGE_BOTTOM != 0 {
            nb = y.max(ny + MIN_H).min(self.screen_h);
        }
        let new = Rect::new(nx, ny, nr - nx, nb - ny);
        if new == old {
            return; // clamped into the same place — nothing changed
        }
        let mut win = win;
        win.x = nx;
        win.y = ny;
        win.w = nr - nx;
        win.h = nb - ny;
        self.windows[idx] = Some(win);
        self.dirty.add(old);
        self.dirty.add(new);
    }

    /// Toggle maximize/restore for a window (zoom box press).  Maximize fills
    /// the screen below the menu bar; restore puts back the exact rect from
    /// before the zoom.  Instant — no animation (System-1 fidelity).
    pub fn toggle_zoom(&mut self, idx: usize) {
        let win = match self.windows[idx].as_mut() {
            Some(w) => w,
            None => return,
        };
        let old = win.rect();
        if win.zoomed {
            let r = win.saved;
            win.x = r.x;
            win.y = r.y;
            win.w = r.w;
            win.h = r.h;
            win.zoomed = false;
        } else {
            win.saved = old;
            win.x = 0;
            win.y = MENUBAR_H;
            win.w = self.screen_w;
            win.h = self.screen_h - MENUBAR_H;
            win.zoomed = true;
        }
        let new = win.rect();
        self.dirty.add(old);
        self.dirty.add(new);
    }

    /// Left-button release: end any drag or resize.
    pub fn release(&mut self) {
        self.drag_id = NO_DRAG;
        self.resize_id = NO_DRAG;
        self.resize_edges = 0;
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
            zoomed: false,
            saved: Rect::new(0, 0, 0, 0),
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