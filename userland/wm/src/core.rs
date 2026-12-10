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

// ── Menu model (Sprint 4) ────────────────────────────────────────────────────

/// Sentinel meaning "no menu open" / "no item hovered".
pub const MENU_NONE: u32 = u32::MAX;

/// Menu-bar item ids.
pub const BAR_APPLE: u32 = 0;
pub const BAR_FILE: u32 = 1;
pub const BAR_EDIT: u32 = 2;

/// One menu-bar item: its hit rect, label (empty for the glyph item), and
/// whether it draws the apple bitmap instead of text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BarItem {
    pub id: u32,
    /// Left edge of the hit rect (x of the label, or 0 for the glyph item).
    pub x: i32,
    /// Width of the hit rect: leading pad + label width + trailing pad.
    pub w: i32,
    pub label: &'static [u8],
    pub glyph: bool,
}

/// The menu bar, left to right.  Hit rects match the draw positions in
/// `lib.rs` (apple bitmap at 8, File text at 32, Edit at 112; 16 px glyphs
/// at `MENU_SCALE = 2`).
pub const BAR_ITEMS: [BarItem; 3] = [
    BarItem { id: BAR_APPLE, x: 0, w: 32, label: b"", glyph: true },
    BarItem { id: BAR_FILE, x: 32, w: 80, label: b"File", glyph: false },
    BarItem { id: BAR_EDIT, x: 112, w: 80, label: b"Edit", glyph: false },
];

/// What a dropdown item does when clicked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MenuAction {
    /// Spawn a cascaded window.
    NewWindow,
    /// Close the frontmost window.
    CloseWindow,
    /// Apple ▸ About This WM — opens the info alert (Sprint 5).
    About,
    /// File ▸ Test Alert — opens the OK/Cancel confirm alert (Sprint 5).
    AlertTest,
}

/// One dropdown entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MenuItem {
    pub action: MenuAction,
    pub label: &'static [u8],
    /// Disabled items render grey and ignore clicks (period fidelity for the
    /// Edit menu).
    pub enabled: bool,
}

// ── Alert model (Sprint 5) ───────────────────────────────────────────────────

/// Alert panel size — fixed for the milestone, centered on screen.
pub const ALERT_W: i32 = 320;
pub const ALERT_H: i32 = 120;
/// Button metrics: width/height, gap between buttons, margin from the
/// panel's bottom edge.
pub const ALERT_BTN_W: i32 = 80;
pub const ALERT_BTN_H: i32 = 20;
pub const ALERT_BTN_GAP: i32 = 8;
pub const ALERT_BTN_BOTTOM: i32 = 12;
/// Drop-shadow offset (down-right).  The shadow overhangs the panel by this
/// many pixels, so every damage rect for an alert must be expanded by it or
/// the shadow edge lingers on screen after the alert is dismissed.
pub const ALERT_SHADOW_PX: i32 = 2;

/// The alert's full visual footprint (panel + shadow overhang) — the rect to
/// add to the dirty set so a dismiss repaints everything the alert touched.
pub fn alert_footprint(r: Rect) -> Rect {
    Rect::new(r.x, r.y, r.w + ALERT_SHADOW_PX, r.h + ALERT_SHADOW_PX)
}

/// Alert flavors: `Info` has a single OK button; `Confirm` has OK + Cancel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AlertKind {
    Info,
    Confirm,
}

/// Button indices (also the recorded result: 1 = OK, 2 = Cancel).
pub const ALERT_NONE: u32 = 0;
pub const ALERT_OK: u32 = 1;
pub const ALERT_CANCEL: u32 = 2;

/// An open alert: flavor, centered panel rect, and its button hit rects
/// (computed once on open so draw and hit-testing agree).
#[derive(Clone, Copy, Debug)]
pub struct Alert {
    pub kind: AlertKind,
    pub rect: Rect,
    pub buttons: [Rect; 2],
    pub n_buttons: u32,
}

/// The centered alert panel for a screen.
pub fn alert_rect(screen_w: i32, screen_h: i32) -> Rect {
    Rect::new(
        (screen_w - ALERT_W) / 2,
        (screen_h - ALERT_H) / 2,
        ALERT_W,
        ALERT_H,
    )
}

/// Button hit rects for a kind inside panel `r`, centered as a group along
/// the panel's bottom edge.  Returns the rects (unused slots empty) and the
/// button count.
pub fn alert_button_rects(kind: AlertKind, r: Rect) -> ([Rect; 2], u32) {
    let n = if kind == AlertKind::Confirm { 2 } else { 1 };
    let total = n as i32 * ALERT_BTN_W + (n as i32 - 1) * ALERT_BTN_GAP;
    let start = r.x + (r.w - total) / 2;
    let y = r.y + r.h - ALERT_BTN_BOTTOM - ALERT_BTN_H;
    let mut btns = [Rect::new(0, 0, 0, 0); 2];
    for i in 0..n {
        btns[i] = Rect::new(
            start + i as i32 * (ALERT_BTN_W + ALERT_BTN_GAP),
            y,
            ALERT_BTN_W,
            ALERT_BTN_H,
        );
    }
    (btns, n as u32)
}

/// The dropdown contents of a menu-bar item.
pub fn menu_items(menu: u32) -> &'static [MenuItem] {
    match menu {
        BAR_APPLE => &[MenuItem { action: MenuAction::About, label: b"About This WM", enabled: true }],
        BAR_FILE => &[
            MenuItem { action: MenuAction::NewWindow, label: b"New Window", enabled: true },
            MenuItem { action: MenuAction::CloseWindow, label: b"Close Window", enabled: true },
            MenuItem { action: MenuAction::AlertTest, label: b"Test Alert", enabled: true },
        ],
        BAR_EDIT => &[
            MenuItem { action: MenuAction::CloseWindow, label: b"Cut", enabled: false },
            MenuItem { action: MenuAction::CloseWindow, label: b"Copy", enabled: false },
            MenuItem { action: MenuAction::CloseWindow, label: b"Paste", enabled: false },
        ],
        _ => &[],
    }
}

/// Dropdown metrics: row height, top/bottom padding, horizontal padding.
/// Text is 8 px glyphs (scale 1) centred in each row.
pub const DROP_PAD: i32 = 8;
pub const DROP_ROW_H: i32 = 16;
pub const DROP_TEXT_PAD: i32 = 8;

/// Dropdown rect for a menu-bar item: below the item, width = longest label
/// + padding, height = rows + padding.
pub fn dropdown_rect(menu: u32) -> Rect {
    let bar = BAR_ITEMS.iter().find(|b| b.id == menu).copied();
    let x = bar.map_or(0, |b| b.x);
    let mut widest = 0;
    for it in menu_items(menu) {
        widest = widest.max(it.label.len());
    }
    let w = widest as i32 * 8 + 2 * DROP_TEXT_PAD;
    let h = menu_items(menu).len() as i32 * DROP_ROW_H + 2 * DROP_PAD;
    Rect::new(x, MENUBAR_H, w, h)
}

/// Dropdown row `(i)` rect, or `None` when the index is out of range.
pub fn drop_row_rect(menu: u32, i: u32) -> Option<Rect> {
    let r = dropdown_rect(menu);
    if i >= menu_items(menu).len() as u32 {
        return None;
    }
    Some(Rect::new(
        r.x,
        r.y + DROP_PAD + i as i32 * DROP_ROW_H,
        r.w,
        DROP_ROW_H,
    ))
}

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
    /// Performance-audit layout (same windows as [`Layout::Selftest`]).
    Perf,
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
    /// Menu-bar item of the open dropdown, or [`MENU_NONE`].
    pub open_menu: u32,
    /// Hovered dropdown item index (highlight), or [`MENU_NONE`].
    pub hover_item: u32,
    /// The open modal alert, if any (Sprint 5).  Only one at a time; while
    /// `Some`, all input except its buttons is ignored.
    pub alert: Option<Alert>,
    /// Result of the last dismissed alert: [`ALERT_NONE`], [`ALERT_OK`] or
    /// [`ALERT_CANCEL`].
    pub alert_result: u32,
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
            open_menu: MENU_NONE,
            hover_item: MENU_NONE,
            alert: None,
            alert_result: ALERT_NONE,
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

    /// Menu-bar item whose hit rect contains `(x, y)`, if any.
    pub fn bar_hit(&self, x: i32, y: i32) -> Option<u32> {
        if y >= MENUBAR_H {
            return None;
        }
        BAR_ITEMS
            .iter()
            .find(|b| Rect::new(b.x, 0, b.w, MENUBAR_H).contains(x, y))
            .map(|b| b.id)
    }

    /// Open a dropdown (damage its rect so the renderer restores underneath).
    fn open_menu_at(&mut self, menu: u32) {
        self.open_menu = menu;
        self.hover_item = MENU_NONE;
        self.dirty.add(dropdown_rect(menu));
    }

    /// Close the open dropdown (damage its rect so what was underneath is
    /// restored).
    fn close_menu(&mut self) {
        if self.open_menu != MENU_NONE {
            let r = dropdown_rect(self.open_menu);
            self.open_menu = MENU_NONE;
            self.hover_item = MENU_NONE;
            self.dirty.add(r);
        }
    }

    /// Press handling while a menu is open: the menu **captures input** —
    /// window hit-testing is suspended.  Clicking an enabled item fires its
    /// action and closes; a disabled item is a no-op; another bar item
    /// switches menus; anything else closes without touching windows.
    fn menu_press(&mut self, x: i32, y: i32) {
        let open = self.open_menu;
        if dropdown_rect(open).contains(x, y) {
            if let Some(i) = self.row_hit(open, x, y) {
                let item = menu_items(open)[i as usize];
                if item.enabled {
                    self.fire(item.action);
                    self.close_menu();
                }
                // Disabled items: stay open, do nothing.
            }
            return;
        }
        match self.bar_hit(x, y) {
            Some(id) if id != open => {
                self.close_menu();
                self.open_menu_at(id);
            }
            Some(_) => self.close_menu(), // same item: toggle closed
            None => self.close_menu(),    // outside: capture-and-close
        }
    }

    /// Row index under `(x, y)` inside a menu's dropdown, if any.  The top
    /// padding is *not* a row (guard the offset: integer division truncates
    /// toward zero, so a negative offset would otherwise read as row 0).
    fn row_hit(&self, menu: u32, x: i32, y: i32) -> Option<u32> {
        let r = dropdown_rect(menu);
        if !r.contains(x, y) {
            return None;
        }
        let off = y - r.y - DROP_PAD;
        if off < 0 {
            return None;
        }
        let i = off / DROP_ROW_H;
        if drop_row_rect(menu, i as u32).is_some() {
            Some(i as u32)
        } else {
            None
        }
    }

    /// Run a menu action.  Pure: window spawn/close happen in state, so the
    /// whole menu path is host-testable.
    fn fire(&mut self, action: MenuAction) {
        match action {
            MenuAction::NewWindow => {
                let n = self.window_count() as u32;
                let x = MENUBAR_H + 32 + n as i32 * 24;
                let mut win = win_at(self.blank_window(self.z_top as u32 + 1), x, x, b"");
                win.set_title(cascade_title(n + 1));
                self.add_window(win);
            }
            MenuAction::CloseWindow => {
                // Frontmost = highest z.
                let mut best: Option<(usize, i32)> = None;
                for (i, w) in self.windows.iter().enumerate() {
                    if let Some(win) = w {
                        match best {
                            Some((_, bz)) if bz >= win.z => {}
                            _ => best = Some((i, win.z)),
                        }
                    }
                }
                if let Some((i, _)) = best {
                    self.close(i);
                }
            }
            MenuAction::About => self.open_alert(AlertKind::Info),
            MenuAction::AlertTest => self.open_alert(AlertKind::Confirm),
        }
    }

    /// Open a modal alert of the given kind, centered on the screen (Sprint
    /// 5).  Only one alert exists at a time — opening a second replaces the
    /// first.  Closes any open menu: a dropdown under an alert must not
    /// survive the modal.
    pub fn open_alert(&mut self, kind: AlertKind) {
        self.close_menu();
        let r = alert_rect(self.screen_w, self.screen_h);
        let (buttons, n_buttons) = alert_button_rects(kind, r);
        self.alert = Some(Alert {
            kind,
            rect: r,
            buttons,
            n_buttons,
        });
        self.alert_result = ALERT_NONE;
        self.dirty.add(alert_footprint(r));
    }

    /// Index of the alert button under `(x, y)`, or `None` if no button
    /// (alert closed or point outside all buttons).
    pub fn alert_button_at(&self, x: i32, y: i32) -> Option<u32> {
        let a = self.alert.as_ref()?;
        for i in 0..a.n_buttons as usize {
            if a.buttons[i].contains(x, y) {
                return Some(i as u32);
            }
        }
        None
    }

    /// Left-button press at `(x, y)`: an open alert captures *all* input —
    /// a button hit records the result ([`ALERT_OK`]/[`ALERT_CANCEL`]) and
    /// dismisses, anything else is ignored (modal blocking, Sprint 5).
    /// Otherwise, with a menu open the menu captures input; else the menu bar
    /// opens dropdowns, and window regions close-box closes, zoom box raises +
    /// toggles maximize, an edge resize zone raises + grabs for resizing, the
    /// title bar raises + grabs for dragging, content raises.
    pub fn press(&mut self, x: i32, y: i32) {
        if self.alert.is_some() {
            if let Some(i) = self.alert_button_at(x, y) {
                self.alert_result = i + 1; // 0-based button → 1=OK, 2=Cancel
                if let Some(a) = self.alert {
                    self.dirty.add(alert_footprint(a.rect));
                    self.alert = None;
                }
            }
            return;
        }
        if self.open_menu != MENU_NONE {
            self.menu_press(x, y);
            return;
        }
        if let Some(id) = self.bar_hit(x, y) {
            self.open_menu_at(id);
            return;
        }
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

    /// Cursor motion: an open alert blocks all motion (modal, Sprint 5);
    /// with a menu open the menu captures input — motion only updates the
    /// hover highlight, windows never move.  Otherwise motion dispatches to
    /// [`WmState::drag_to`] (move) or [`WmState::resize_to`] depending on what
    /// the last press grabbed.
    pub fn move_to(&mut self, x: i32, y: i32) {
        if self.alert.is_some() {
            return;
        }
        if self.open_menu != MENU_NONE {
            let new = self.row_hit(self.open_menu, x, y).unwrap_or(MENU_NONE);
            if new != self.hover_item {
                self.hover_item = new;
                // Highlight moved: the whole dropdown needs a repaint.
                self.dirty.add(dropdown_rect(self.open_menu));
            }
            return;
        }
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

    /// Left-button release: end any drag or resize.  Releasing *outside the
    /// menu system* cancels the open dropdown (press-open-then-release-
    /// elsewhere is the System-1 cancel gesture); releasing inside the
    /// dropdown — or back on the bar, which is the click-to-open gesture —
    /// keeps it open.  While an alert is open the alert swallows input, so
    /// release is a no-op (modal blocking, Sprint 5).
    pub fn release(&mut self) {
        if self.alert.is_some() {
            return;
        }
        self.drag_id = NO_DRAG;
        self.resize_id = NO_DRAG;
        self.resize_edges = 0;
        if self.open_menu != MENU_NONE {
            let inside = dropdown_rect(self.open_menu).contains(self.cursor.x, self.cursor.y)
                || self.bar_hit(self.cursor.x, self.cursor.y).is_some();
            if !inside {
                self.close_menu();
            }
        }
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
            Layout::Selftest | Layout::Perf => {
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