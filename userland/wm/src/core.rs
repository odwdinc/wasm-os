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

// ── DE epic (Sprint 2): console windows ────────────────────────────────────────

/// Sentinel meaning "no window focused" (keyboard stays with the shell).
pub const FOCUS_NONE: u32 = u32::MAX;

/// Height (px) of the scroll-button strip at the bottom of a console window's
/// content area (the ▲/▼ buttons live here; text avoids it).
pub const SCROLL_STRIP_H: i32 = 16;
/// Side (px) of each scroll button.
pub const SCROLL_BTN: i32 = 12;

// ── DE epic (Sprint 4): mouse events handed to a focused app ──────────────────
//
// The ABI is the kernel's `env.input_push(handle, kind, a, b)` (see
// `kernel/src/wasm/input.rs`); the WM cannot depend on the kernel, so the two
// constants are mirrored here and `wasm-test/tests/wm_core.rs` includes both
// modules and asserts they agree (the same guard
// `keyboard_routing.rs` uses for the key codes).

/// Mouse move, window-local: `a` = x, `b` = y.
pub const EV_MOUSE_MOVE: u16 = 2;
/// Mouse button: `a` = button mask (bit0 L, bit1 R, bit2 M), `b` = 1 pressed /
/// 0 released.
pub const EV_MOUSE_BUTTON: u16 = 3;

/// One mouse event for a focused app — exactly the arguments of
/// `env.input_push`.  `kind == 0` is the "no event" filler.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AppMouseEvent {
    pub kind: u16,
    pub a: u16,
    pub b: u16,
}

/// No event (the filler for unused slots of [`WmState::app_mouse`]).
pub const NO_MOUSE_EVENT: AppMouseEvent = AppMouseEvent { kind: 0, a: 0, b: 0 };

/// Capacity of the event array [`WmState::app_mouse`] returns: one move plus
/// the two button edges.  A press and a release cannot normally share a frame,
/// but one `mouse_state` read can report both, so the array has to hold them.
pub const MOUSE_OUT_MAX: usize = 3;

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
/// `Error` (DE epic, Sprint 1) is a single-OK alert for a failed launch.
/// `NoSurface` (DE epic, Sprint 3) is a single-OK alert for a GUI app that
/// launched but could not get a kernel window surface.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AlertKind {
    Info,
    Confirm,
    Error,
    NoSurface,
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

// ── Desktop icons (DE epic, Sprint 1) ──────────────────────────────────────────

/// Maximum desktop icons (fixed array, no allocation).  The FAT root holds
/// ~18 `.wasm` apps; 32 leaves headroom.
pub const MAX_ICONS: usize = 32;
/// Icon name capacity in bytes (basename without `.wasm`; `task_spawn`
/// re-appends it).
pub const ICON_NAME_MAX: usize = 24;
/// Monogram tile side (px).
pub const ICON_TILE: i32 = 48;
/// Icon grid cell: tile + name label + padding.
pub const ICON_CELL_W: i32 = 64;
pub const ICON_CELL_H: i32 = 68;
/// Grid origin (icon 0's top-left), below the menu bar.
pub const ICON_GRID_X: i32 = 12;
pub const ICON_GRID_Y: i32 = MENUBAR_H + 12;
/// Grid columns before wrapping to the next row (column-major fill).
pub const ICON_COLS: i32 = 6;
/// Sentinel: "no icon" (pressed / pending-spawn / pending-kill index).
pub const NO_ICON: u32 = u32::MAX;

/// Tile background palette — fixed, deterministic, dark/saturated so a white
/// monogram reads on every swatch.  Indexed by [`name_hash`] of the app name.
pub const TILE_PALETTE: [u32; 8] = [
    0x2E5A8E, // slate blue
    0x3A7D44, // forest green
    0x9E3A38, // brick red
    0x6A4C93, // violet
    0x2F7E7E, // teal
    0xB06A2C, // amber-brown
    0x5A5A8E, // dusty indigo
    0x8E5A2E, // ochre
];

/// One desktop icon: the app's basename (no `.wasm`), its monogram letter,
/// and a deterministic tile color.  Built once at boot from [`fs_list`] and
/// rendered by `lib.rs` (tile fill + `fb_text` monogram + name label).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AppIcon {
    pub name: [u8; ICON_NAME_MAX],
    pub name_len: u8,
    /// Uppercase monogram (first alphanumeric of the name, else `b'?'`).
    pub letter: u8,
    pub color: u32,
}

impl AppIcon {
    /// The name bytes (never NUL-terminated; length is [`AppIcon::name_len`]).
    pub fn name(&self) -> &[u8] {
        &self.name[..self.name_len as usize]
    }

    /// Build an icon from a basename (computes monogram + tile color).
    pub fn from_name(name: &[u8]) -> AppIcon {
        let n = name.len().min(ICON_NAME_MAX);
        let mut buf = [0u8; ICON_NAME_MAX];
        buf[..n].copy_from_slice(&name[..n]);
        AppIcon {
            name: buf,
            name_len: n as u8,
            letter: monogram_letter(name),
            color: tile_color(name),
        }
    }
}

/// FNV-1a over the name bytes — deterministic, dependency-free name hash.
pub fn name_hash(name: &[u8]) -> u32 {
    let mut h: u32 = 0x811C9DC5;
    for &b in name {
        h ^= b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    h
}

/// The monogram: first ASCII alphanumeric of `name`, uppercased; `b'?'` if
/// the name has none.  Rendered by the WM via `fb_text` at scale (a deviation
/// from the plan's embedded 5×7 table — same "no deps, deterministic" goal,
/// less code; see `docs/de_work.md`).
pub fn monogram_letter(name: &[u8]) -> u8 {
    for &b in name {
        if b.is_ascii_alphanumeric() {
            return b.to_ascii_uppercase();
        }
    }
    b'?'
}

/// Deterministic tile color for a name (palette index from the name hash).
pub fn tile_color(name: &[u8]) -> u32 {
    TILE_PALETTE[(name_hash(name) % TILE_PALETTE.len() as u32) as usize]
}

/// Grid cell rect for icon `index` — column-major fill (down [`ICON_COLS`]
/// rows, then the next column).
pub fn icon_cell(index: usize) -> Rect {
    let col = (index as i32) % ICON_COLS;
    let row = (index as i32) / ICON_COLS;
    Rect::new(
        ICON_GRID_X + col * ICON_CELL_W,
        ICON_GRID_Y + row * ICON_CELL_H,
        ICON_CELL_W,
        ICON_CELL_H,
    )
}

/// Bounding box of the first `count` icons (empty when `count == 0`).
pub fn icon_area(count: usize) -> Rect {
    if count == 0 {
        return Rect::new(0, 0, 0, 0);
    }
    let rows = (count as i32 + ICON_COLS - 1) / ICON_COLS;
    Rect::new(
        ICON_GRID_X,
        ICON_GRID_Y,
        ICON_COLS * ICON_CELL_W,
        rows * ICON_CELL_H,
    )
}

/// Format `n` as decimal into `buf`, returning the byte count (the app
/// window's "running / task N" placeholder; no allocator).
pub fn fmt_u32(buf: &mut [u8; 12], n: u32) -> usize {
    if n == 0 {
        buf[0] = b'0';
        return 1;
    }
    let mut tmp = [0u8; 12];
    let mut len = 0;
    let mut v = n;
    while v > 0 && len < tmp.len() {
        tmp[len] = b'0' + (v % 10) as u8;
        v /= 10;
        len += 1;
    }
    let mut out = 0;
    while len > 0 {
        len -= 1;
        buf[out] = tmp[len];
        out += 1;
    }
    out
}

// ── Console view (DE epic, Sprint 2) ───────────────────────────────────────────

/// Sentinel meaning "the kernel recorded no exit code" for a finished task —
/// it trapped, was killed, or its pool slot was already reused.  Mirrors the
/// `-1` returned by `env.task_exit_code`.
pub const NO_EXIT_CODE: i32 = -1;

/// Prefix shared by both exit-banner forms.
const EXIT_BANNER: &[u8] = b"process exited";

/// Format the exit banner into `buf`, returning the byte count.
///
/// `"process exited (code N)"` when the kernel recorded a status, plain
/// `"process exited"` when it did not ([`NO_EXIT_CODE`]).  Pure and
/// allocation-free so the host unit tests can pin both forms.
pub fn format_exit_banner(buf: &mut [u8; LINE_MAX], code: i32) -> usize {
    if code == NO_EXIT_CODE {
        let n = EXIT_BANNER.len().min(buf.len());
        buf[..n].copy_from_slice(&EXIT_BANNER[..n]);
        return n;
    }
    let mut out = 0;
    let p = EXIT_BANNER.len().min(buf.len());
    buf[..p].copy_from_slice(&EXIT_BANNER[..p]);
    out += p;
    // " (code "
    for &b in b" (code " {
        if out >= buf.len() { return out; }
        buf[out] = b;
        out += 1;
    }
    // Signed decimal — `i32::MIN` has no positive counterpart, so the
    // magnitude is built in `i64` and written one digit at a time.
    let mut v = code as i64;
    if v < 0 {
        if out >= buf.len() { return out; }
        buf[out] = b'-';
        out += 1;
        v = -v;
    }
    let mut digits = [0u8; 20];
    let mut n = 0;
    if v == 0 {
        digits[n] = b'0';
        n += 1;
    }
    while v > 0 && n < digits.len() {
        digits[n] = b'0' + (v % 10) as u8;
        v /= 10;
        n += 1;
    }
    while n > 0 {
        if out >= buf.len() { return out; }
        n -= 1;
        buf[out] = digits[n];
        out += 1;
    }
    if out < buf.len() {
        buf[out] = b')';
        out += 1;
    }
    out
}

/// Bytes of text kept per scrollback line (longer lines are truncated).
pub const LINE_MAX: usize = 60;
/// Scrollback depth per window (oldest lines drop off the front).
pub const MAX_LINES: usize = 64;

/// One complete scrollback line (fixed array, no allocation).
#[derive(Clone, Copy, Debug)]
pub struct Line {
    pub text: [u8; LINE_MAX],
    pub len: u8,
}

impl Line {
    pub fn text(&self) -> &[u8] {
        &self.text[..self.len as usize]
    }
}

/// A window's console scrollback: complete lines in a fixed ring plus the
/// in-progress partial line.  Pure — `lib.rs` feeds it bytes drained from the
/// task's capture ring and renders it.
#[derive(Clone, Copy, Debug)]
pub struct ConsoleView {
    pub lines: [Line; MAX_LINES],
    /// Number of complete lines held (<= [`MAX_LINES`]).
    pub count: u32,
    /// Ring write index for `lines` (oldest sits at `head` once full).
    pub head: u32,
    /// Bytes of the not-yet-terminated last line.
    pub partial: [u8; LINE_MAX],
    pub partial_len: u8,
    /// Lines scrolled up from the newest (0 = live bottom).
    pub scroll: u32,
    /// Set once the bound task has exited (banner appended).
    pub exited: bool,
}

impl ConsoleView {
    pub fn new() -> Self {
        ConsoleView {
            lines: [Line { text: [0; LINE_MAX], len: 0 }; MAX_LINES],
            count: 0,
            head: 0,
            partial: [0; LINE_MAX],
            partial_len: 0,
            scroll: 0,
            exited: false,
        }
    }

    /// Append drained bytes, splitting on `\n` (CR ignored).  A full partial
    /// line is truncated rather than split.
    pub fn push_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if b == b'\n' {
                self.commit();
            } else if b != b'\r' && (self.partial_len as usize) < LINE_MAX {
                self.partial[self.partial_len as usize] = b;
                self.partial_len += 1;
            }
        }
    }

    /// Commit the partial line (if any) as a complete line, dropping the
    /// oldest when the ring is full.
    fn commit(&mut self) {
        if self.partial_len == 0 && self.count == 0 {
            return; // nothing pending and nothing to push
        }
        let l = Line { text: self.partial, len: self.partial_len };
        self.lines[self.head as usize] = l;
        self.head = (self.head + 1) % MAX_LINES as u32;
        if self.count < MAX_LINES as u32 {
            self.count += 1;
        }
        self.partial = [0; LINE_MAX];
        self.partial_len = 0;
    }

    /// Commit any trailing partial line (call when the stream ends).
    pub fn flush(&mut self) {
        if self.partial_len > 0 {
            self.commit();
        }
    }

    /// Push a complete line directly (used for banners).
    fn push_line(&mut self, s: &[u8]) {
        let n = s.len().min(LINE_MAX);
        let mut t = [0u8; LINE_MAX];
        t[..n].copy_from_slice(&s[..n]);
        self.lines[self.head as usize] = Line { text: t, len: n as u8 };
        self.head = (self.head + 1) % MAX_LINES as u32;
        if self.count < MAX_LINES as u32 {
            self.count += 1;
        }
    }

    /// Record task exit: flush the partial line and append the banner once.
    /// `code` is the task's exit status from `env.task_exit_code`, or
    /// [`NO_EXIT_CODE`] when the kernel recorded none (trapped, killed, or
    /// the slot was already reused) — the banner then reads "process exited".
    pub fn mark_exited(&mut self, code: i32) {
        if self.exited {
            return;
        }
        self.exited = true;
        self.flush();
        let mut buf = [0u8; LINE_MAX];
        let n = format_exit_banner(&mut buf, code);
        self.push_line(&buf[..n]);
    }

    /// The `j`-th line, `j = 0` oldest … `count - 1` newest; `None` past the end.
    pub fn line_at(&self, j: u32) -> Option<&Line> {
        if j >= self.count {
            return None;
        }
        let oldest = if self.count == MAX_LINES as u32 { self.head } else { 0 };
        Some(&self.lines[((oldest + j) % MAX_LINES as u32) as usize])
    }

    /// Scroll one line toward the oldest (clamped so the oldest stays visible).
    pub fn scroll_up(&mut self) {
        if self.count > 0 && self.scroll + 1 < self.count {
            self.scroll += 1;
        }
    }

    /// Scroll one line toward the newest (0 = live).
    pub fn scroll_down(&mut self) {
        if self.scroll > 0 {
            self.scroll -= 1;
        }
    }

    pub fn clear(&mut self) {
        *self = ConsoleView::new();
    }
}

impl Default for ConsoleView {
    fn default() -> Self {
        ConsoleView::new()
    }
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
    /// Console-window scroll button (task-bound windows only) — press scrolls
    /// the scrollback one line toward the oldest.
    ScrollUp,
    /// Console-window scroll button — press scrolls one line toward the newest.
    ScrollDown,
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

// ── DE epic (Sprint 3): GUI window surfaces ───────────────────────────────────

/// Known GUI apps and their native render size.  An icon whose name matches
/// gets a window surface (`env.win_attach`) at launch; every other task-bound
/// app stays a Sprint-2 console window.  Sizes match what each app blits:
/// NES 256×240, DOOM 640×400 (internal 320×200 scaled 2×), GB 160×144.
const GUI_APPS: &[(&[u8], i32, i32)] = &[
    (b"nes", 256, 240),
    (b"doom", 640, 400),
    (b"gb", 160, 144),
];

/// The native `(w, h)` of a GUI app by icon name, or `None` for console apps.
pub fn gui_native_size(name: &[u8]) -> Option<(i32, i32)> {
    GUI_APPS.iter().find(|(n, _, _)| *n == name).map(|(_, w, h)| (*w, *h))
}

/// One GUI window's surface state (parallel to [`ConsoleView`]).
#[derive(Clone, Copy, Debug)]
pub struct GuiView {
    /// Kernel surface index, or -1 when there is nothing to composite: never
    /// attached, or the bound task died and `engine::destroy` detached it.
    pub surf: i32,
    /// Native render size — the surface's logical size, set at attach.  Also
    /// the "this slot is a GUI window" marker ([`GuiView::is_gui`]).
    pub native_w: i32,
    pub native_h: i32,
    /// Last `win_version` value composited; a change means a new app frame.
    pub last_version: u32,
    /// Set once the bound task has exited ([`WmState::note_task_gone`]): the
    /// kernel detached the surface, so the window stops compositing and shows
    /// the exit banner over the content area instead.
    pub exited: bool,
    /// Exit status the kernel recorded for the dead task ([`NO_EXIT_CODE`]
    /// when it trapped, was killed, or its pool slot was already reused).
    pub exit_code: i32,
}

impl GuiView {
    pub const fn new() -> Self {
        GuiView {
            surf: -1,
            native_w: 0,
            native_h: 0,
            last_version: 0,
            exited: false,
            exit_code: 0,
        }
    }
    /// True when this slot backs a GUI window — set by [`WmState::mark_gui`]
    /// at launch, cleared on close *or* task exit.  Stays true after exit (the
    /// window keeps its GUI chrome and shows the banner), so this is **not** a
    /// liveness test — use [`GuiView::has_surface`] for that.
    pub const fn is_gui(&self) -> bool {
        self.native_w > 0 && self.native_h > 0
    }
    /// True when a live kernel surface is attached and can be composited.
    pub const fn has_surface(&self) -> bool {
        self.surf >= 0 && !self.exited
    }
    pub fn clear(&mut self) {
        *self = GuiView::new();
    }
}

impl Default for GuiView {
    fn default() -> Self {
        GuiView::new()
    }
}

/// Letterbox a `native_w × native_h` frame into a `content` rect, preserving
/// aspect ratio and centring; the leftover bars show the window background.
/// Pure (fixed-point, no float) so the layout is unit-testable.
pub fn letterbox_rect(content: Rect, native_w: i32, native_h: i32) -> Rect {
    if native_w <= 0 || native_h <= 0 || content.w <= 0 || content.h <= 0 {
        return Rect::new(0, 0, 0, 0);
    }
    // Fit by width first; if too tall, fit by height instead.  Cross-products
    // avoid float rounding.
    let mut dw = content.w as i64;
    let mut dh = (dw * native_h as i64) / native_w as i64;
    if dh > content.h as i64 {
        dh = content.h as i64;
        dw = (dh * native_w as i64) / native_h as i64;
    }
    let dw = (dw.max(1)) as i32;
    let dh = (dh.max(1)) as i32;
    let x = content.x + (content.w - dw) / 2;
    let y = content.y + (content.h - dh) / 2;
    Rect::new(x, y, dw, dh)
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
    /// DE epic (Sprint 1): the engine pool handle of the task this window
    /// launches and is bound to, or `None` for an unbound demo/cascade window.
    /// Closing a bound window records a pending kill for that handle.
    pub task: Option<u32>,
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

    /// Scroll-up button: bottom-right strip of the content area, left of the
    /// scroll-down button.  Meaningful for task-bound (console) windows —
    /// [`Window::hit`] only reports it when [`Window::task`] is `Some`.
    pub fn scroll_up_btn(&self) -> Rect {
        Rect::new(
            self.right() - 2 - 2 * SCROLL_BTN - 2,
            self.bottom() - 2 - SCROLL_BTN,
            SCROLL_BTN,
            SCROLL_BTN,
        )
    }

    /// Scroll-down button: bottom-right corner of the content area.
    pub fn scroll_down_btn(&self) -> Rect {
        Rect::new(self.right() - 2 - SCROLL_BTN, self.bottom() - 2 - SCROLL_BTN, SCROLL_BTN, SCROLL_BTN)
    }

    /// The console text area: the content rect minus the scroll-button strip.
    /// Console lines render here; height is a multiple of the 8 px font row.
    pub fn console_text_area(&self) -> Rect {
        let c = self.content();
        Rect::new(c.x, c.y, c.w, (c.h - SCROLL_STRIP_H).max(0))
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
        } else if self.task.is_some()
            && self.scroll_up_btn().contains(x, y)
        {
            // Console windows only: the scroll buttons sit in the bottom-right
            // resize corner, so they win over the resize zone here (unbound
            // windows keep the full corner for resizing).
            Some(HitRegion::ScrollUp)
        } else if self.task.is_some()
            && self.scroll_down_btn().contains(x, y)
        {
            Some(HitRegion::ScrollDown)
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
    /// DE-epic selftest mode (`wm de`): exercises the desktop-icon launch path
    /// with golden pixels.  A mode signal only — `layout()` is a no-op for it.
    De,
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
    // ── DE epic (Sprint 1): desktop icons + launch/kill intents ──────────────
    /// The desktop icon grid (fixed array; [`WmState::icon_count`] live).
    pub icons: [Option<AppIcon>; MAX_ICONS],
    /// Number of live icons.
    pub icon_count: u32,
    /// Icon currently highlighted by a press ([`NO_ICON`] when none), or the
    /// icon a pending spawn/kill refers to.
    pub pressed_icon: u32,
    /// Icon index of a recorded spawn intent (executed by `lib.rs` via
    /// `task_spawn`), or [`NO_ICON`].
    pub pending_spawn: u32,
    /// Pool handle of a recorded kill intent (executed by `lib.rs` via
    /// `task_kill`), or [`NO_ICON`] (reused as the "none" sentinel).
    pub pending_kill: u32,
    // ── DE epic (Sprint 2): console windows ──────────────────────────────────
    /// Per-window-slot console scrollback.  Only meaningful for task-bound
    /// windows; reset by [`WmState::add_window`] / [`WmState::close`] so a
    /// reused slot never shows a dead task's output.
    pub console: [ConsoleView; MAX_WINDOWS],
    /// Per-window-slot GUI surface state (DE epic, Sprint 3).  Only meaningful
    /// for windows backed by a kernel surface; reset by [`WmState::add_window`]
    /// / [`WmState::close`].
    pub gui: [GuiView; MAX_WINDOWS],
    /// Index of the focused window (keyboard routes to its task), or
    /// [`FOCUS_NONE`].  Set by a window press / spawn; cleared by closing the
    /// focused window or pressing the desktop.
    pub focus_idx: u32,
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
            icons: [None; MAX_ICONS],
            icon_count: 0,
            pressed_icon: NO_ICON,
            pending_spawn: NO_ICON,
            pending_kill: NO_ICON,
            console: [ConsoleView::new(); MAX_WINDOWS],
            gui: [GuiView::new(); MAX_WINDOWS],
            focus_idx: FOCUS_NONE,
        }
    }

    /// Feed a raw `env.mouse_state` reading into the cursor.  Adds the old and
    /// new cursor rects to the dirty set so no ghost trail accumulates.
    /// Returns `(pressed, released, moved)` — the button-edge masks plus
    /// whether the position changed (DE epic, Sprint 4: the app mouse path
    /// only reports a move when the cursor actually moved).
    ///
    /// `packed` layout (from `env.mouse_state`): bits 0–15 = x, 16–31 = y,
    /// 32–34 = button mask.
    pub fn update_cursor(&mut self, packed: i64) -> (u32, u32, bool) {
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
        (pressed, released, moved)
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
                // DE epic (Sprint 2): a fresh window gets a fresh scrollback.
                self.console[i] = ConsoleView::new();
                // DE epic (Sprint 3): and a fresh (non-GUI) surface slot.
                self.gui[i] = GuiView::new();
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
            // DE epic (Sprint 1): closing a task-bound window records a kill
            // intent for `lib.rs` to execute via `task_kill`.
            if let Some(task) = win.task {
                self.pending_kill = task;
            }
            // DE epic (Sprint 2): free the scrollback and drop focus.
            self.console[idx] = ConsoleView::new();
            // DE epic (Sprint 3): release the GUI surface slot.  The kernel
            // surface itself is freed by `engine::destroy` when the bound task
            // dies (the close records the kill intent above).
            self.gui[idx] = GuiView::new();
            if self.focus_idx == idx as u32 {
                self.focus_idx = FOCUS_NONE;
            }
        }
    }

    /// DE epic (Sprint 3): mark window slot `idx` as a GUI surface window backed
    /// by kernel surface `surf` at native size `nw × nh`.  Called by `lib.rs`
    /// right after `task_spawn` succeeds for a known GUI app; the WM then
    /// composites `surf` into the window each time its version changes.
    pub fn mark_gui(&mut self, idx: usize, surf: i32, nw: i32, nh: i32) {
        if idx < MAX_WINDOWS {
            self.gui[idx] = GuiView {
                surf,
                native_w: nw,
                native_h: nh,
                last_version: 0,
                exited: false,
                exit_code: 0,
            };
        }
    }

    /// DE epic (Sprint 3): the task bound to GUI window slot `idx` has died.
    /// `engine::destroy` detached its kernel surface, so there is nothing left
    /// to composite — stop polling its version and let the renderer show the
    /// exit banner over the content area.  The window itself stays open (the
    /// Sprint-2 terminal convention) until the user closes it.
    pub fn mark_gui_exited(&mut self, idx: usize, code: i32) {
        if idx >= MAX_WINDOWS {
            return;
        }
        let mut g = self.gui[idx];
        g.exited = true;
        g.exit_code = code;
        g.surf = -1;
        self.gui[idx] = g;
        if let Some(win) = self.windows[idx] {
            self.dirty.add(win.content());
        }
    }

    // ── DE epic (Sprint 2): focus, exit banners, console scroll ───────────────

    /// Focus the window at slot `idx` (or [`FOCUS_NONE`]).  Damages the old
    /// and new window rects so the focus indicator (title-bar shade) repaints.
    /// No-op when focus is already there.
    pub fn focus_window(&mut self, idx: u32) {
        if idx == self.focus_idx {
            return;
        }
        let old = self.focus_idx;
        self.focus_idx = idx;
        if (old as usize) < MAX_WINDOWS {
            if let Some(w) = self.windows[old as usize] {
                self.dirty.add(w.rect());
            }
        }
        if (idx as usize) < MAX_WINDOWS {
            if let Some(w) = self.windows[idx as usize] {
                self.dirty.add(w.rect());
            }
        }
    }

    // ── DE epic (Sprint 4): input routing & capture ───────────────────────────

    /// The window slot that should receive keyboard **and** mouse input this
    /// frame, or `None` when input belongs to the window manager.
    ///
    /// Capture rules, in priority order:
    ///
    /// * an open **alert** is modal — it swallows everything but its buttons;
    /// * an open **dropdown** captures input for the menu system;
    /// * a **drag or resize** in progress means the press landed on window
    ///   chrome, so the app under the cursor is not the input target;
    /// * otherwise the **focused** window, provided it still exists.
    ///
    /// `None` makes `lib.rs` call `input_focus(-1)`: the shell keeps the keys
    /// and no mouse event is delivered.  Note this is *derived*, not stored —
    /// closing a menu or finishing a drag restores focus to the same window
    /// without the WM having to remember what it took away.
    pub fn input_target(&self) -> Option<usize> {
        if self.alert.is_some() || self.open_menu != MENU_NONE {
            return None;
        }
        if self.drag_id != NO_DRAG || self.resize_id != NO_DRAG {
            return None;
        }
        let idx = self.focus_idx as usize;
        if idx < MAX_WINDOWS && self.windows[idx].is_some() {
            Some(idx)
        } else {
            None
        }
    }

    /// The focused app's input this frame (DE epic, Sprint 4): its pool handle
    /// plus the mouse events to hand it via `env.input_push`.  `None` when
    /// nothing should be delivered — the capture rules of
    /// [`WmState::input_target`], a focused window with no task (a demo /
    /// cascade window), or a cursor that is not over that window.
    ///
    /// Coordinates are the window's **content-local** pixels: `(0, 0)` is the
    /// top-left of the content area, just under the title bar.  The cursor is
    /// only reported while it is inside that rect — a move or click that lands
    /// on the title bar, a scroll button, the menu bar or another window is
    /// suppressed rather than clamped, so an app never has to reason about
    /// coordinates it cannot see.  Apps that render a letterboxed surface map
    /// these to their own native pixels themselves (the WM keeps the
    /// letterbox rect for compositing only).
    ///
    /// A move is only reported when the cursor actually moved this frame
    /// (`moved`, from [`WmState::update_cursor`]); button edges become
    /// [`EV_MOUSE_BUTTON`] with `b` = 1 pressed / 0 released and `a` = the
    /// [`BTN_LEFT`] / [`BTN_RIGHT`] / [`BTN_MIDDLE`] mask.
    ///
    /// Events are packed from slot 0 in a fixed order — move, press, release —
    /// so they stay contiguous (no gaps for the consumer to skip); unused
    /// slots hold [`NO_MOUSE_EVENT`].  `MOUSE_OUT_MAX` is exactly three wide,
    /// one per case, so nothing can overflow.
    pub fn app_mouse(
        &self,
        moved: bool,
        pressed: u32,
        released: u32,
    ) -> Option<(u32, [AppMouseEvent; MOUSE_OUT_MAX])> {
        let idx = match self.input_target() {
            Some(i) => i,
            None => return None,
        };
        let win = self.windows[idx]?;
        let handle = win.task?;
        let content = win.content();
        if !content.contains(self.cursor.x, self.cursor.y) {
            return None; // over chrome, the menu bar, or another window
        }
        let lx = (self.cursor.x - content.x) as u16;
        let ly = (self.cursor.y - content.y) as u16;
        let mut out = [NO_MOUSE_EVENT; MOUSE_OUT_MAX];
        let mut n = 0;
        if moved {
            out[n] = AppMouseEvent { kind: EV_MOUSE_MOVE, a: lx, b: ly };
            n += 1;
        }
        if pressed != 0 {
            out[n] = AppMouseEvent { kind: EV_MOUSE_BUTTON, a: pressed as u16, b: 1 };
            n += 1;
        }
        if released != 0 {
            out[n] = AppMouseEvent { kind: EV_MOUSE_BUTTON, a: released as u16, b: 0 };
        }
        // Slots are filled in a fixed order (move, press, release) and
        // `MOUSE_OUT_MAX` is exactly three wide, so the running index is never
        // read again — the array itself is the count's carrier.
        let _ = n;
        Some((handle, out))
    }

    /// Record that the task at pool handle `handle` is gone (it dropped out of
    /// `task_list`): every window bound to it gets its exit banner appended to
    /// the scrollback (once) and is damaged so the banner renders.  `code` is
    /// the task's exit status from `env.task_exit_code` (or [`NO_EXIT_CODE`]).
    /// Idempotent.
    ///
    /// DE epic (Sprint 3): a **GUI** window has no scrollback to append to —
    /// the kernel detached its surface on the `destroy` funnel, so it switches
    /// to the exit-banner state instead ([`WmState::mark_gui_exited`]).
    ///
    /// DE epic (Sprint 4): a window whose task just died also **loses focus**.
    /// The kernel has already cleared its routing target on the `destroy`
    /// funnel, so the WM must stop claiming it — otherwise the title bar stays
    /// shaded as focused and [`WmState::input_target`] would keep handing input
    /// to a handle that no longer exists.  The window itself stays open (the
    /// Sprint-2 exit-banner convention) until the user closes it.
    pub fn note_task_gone(&mut self, handle: u32, code: i32) {
        for i in 0..MAX_WINDOWS {
            let win = match self.windows[i] {
                Some(w) => w,
                None => continue,
            };
            if win.task != Some(handle) {
                continue;
            }
            if self.gui[i].is_gui() {
                if !self.gui[i].exited {
                    self.mark_gui_exited(i, code);
                }
            } else if !self.console[i].exited {
                self.console[i].mark_exited(code);
                self.dirty.add(win.console_text_area());
            }
            if self.focus_idx == i as u32 {
                self.focus_window(FOCUS_NONE);
            }
        }
    }

    /// Scroll a console window's scrollback one line (toward the oldest for
    /// `up`, toward the newest otherwise); clamped by [`ConsoleView`].  Damages
    /// the text area so the renderer repaints it.
    pub fn scroll_console(&mut self, idx: usize, up: bool) {
        if let Some(con) = self.console.get_mut(idx) {
            if up {
                con.scroll_up();
            } else {
                con.scroll_down();
            }
        }
        if let Some(win) = self.windows[idx] {
            self.dirty.add(win.console_text_area());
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

    // ── Desktop icons (DE epic, Sprint 1) ────────────────────────────────────

    /// Append an icon built from `name` (basename, no `.wasm`).  Returns
    /// false when the icon array is full.  Damages the grid area so the
    /// renderer redraws it.
    pub fn add_icon(&mut self, name: &[u8]) -> bool {
        let i = self.icon_count as usize;
        if i >= MAX_ICONS {
            return false;
        }
        self.icons[i] = Some(AppIcon::from_name(name));
        self.icon_count += 1;
        self.dirty.add(icon_area(self.icon_count as usize));
        true
    }

    /// Drop all icons (damage the old grid area, clear any highlight/intent).
    pub fn clear_icons(&mut self) {
        let area = icon_area(self.icon_count as usize);
        self.icons = [None; MAX_ICONS];
        self.icon_count = 0;
        self.pressed_icon = NO_ICON;
        self.pending_spawn = NO_ICON;
        self.dirty.add(area);
    }

    /// Cell rect of icon `index`, or `None` if out of range.
    pub fn icon_rect(&self, index: usize) -> Option<Rect> {
        if index < self.icon_count as usize {
            Some(icon_cell(index))
        } else {
            None
        }
    }

    /// Icon whose cell contains `(x, y)`, or `None` (icons never overlap, so
    /// the first hit wins).
    pub fn icon_at(&self, x: i32, y: i32) -> Option<usize> {
        (0..self.icon_count as usize)
            .find(|&i| icon_cell(i).contains(x, y))
    }

    /// Set (or clear, with [`NO_ICON`]) the pressed-icon highlight, damaging
    /// the old and new cells so the inversion leaves no ghost.
    pub fn set_pressed_icon(&mut self, icon: u32) {
        if icon == self.pressed_icon {
            return;
        }
        if let Some(r) = self.icon_rect(self.pressed_icon as usize) {
            self.dirty.add(r);
        }
        self.pressed_icon = icon;
        if let Some(r) = self.icon_rect(icon as usize) {
            self.dirty.add(r);
        }
    }

    /// Take the pending spawn intent (icon index), clearing it.  `lib.rs`
    /// executes it via `task_spawn`, then calls [`WmState::complete_spawn`].
    pub fn take_spawn(&mut self) -> Option<usize> {
        let i = self.pending_spawn;
        self.pending_spawn = NO_ICON;
        if i == NO_ICON {
            None
        } else {
            Some(i as usize)
        }
    }

    /// Take the pending kill intent (pool handle), clearing it.  `lib.rs`
    /// executes it via `task_kill`.
    pub fn take_kill(&mut self) -> Option<u32> {
        let h = self.pending_kill;
        self.pending_kill = NO_ICON;
        if h == NO_ICON {
            None
        } else {
            Some(h)
        }
    }

    /// Finalize a spawn intent: on success (`result ≥ 0`) open a bound window
    /// for the icon's app; on failure open the launch-failed alert.  Clears
    /// the pressed-icon highlight.  Pure — `lib.rs` has already called
    /// `task_spawn` and passes its result.
    pub fn complete_spawn(&mut self, icon: usize, result: i32) {
        self.set_pressed_icon(NO_ICON);
        if result >= 0 {
            let name = match self.icons.get(icon).and_then(|o| o.as_ref()) {
                Some(ic) => ic.name(),
                None => return,
            };
            // Cascade to the right of the icon grid so the desktop stays visible.
            let n = self.window_count() as u32;
            let x = ICON_GRID_X + ICON_COLS * ICON_CELL_W + 24 + n as i32 * 28;
            let y = MENUBAR_H + 16 + n as i32 * 28;
            let mut win = win_at(self.blank_window(self.z_top as u32 + 1), x, y, name);
            win.task = Some(result as u32);
            // DE epic (Sprint 2): a freshly launched app's window takes focus
            // (keyboard routes to it via `input_focus` in `lib.rs`).
            if let Some(idx) = self.add_window(win) {
                self.focus_window(idx as u32);
            }
        } else {
            self.open_alert(AlertKind::Error);
        }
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
            // Desktop (no window): an icon press highlights it — the spawn
            // intent is recorded on release (a click).  Any other desktop
            // press clears a stale highlight.
            None => {
                match self.icon_at(x, y) {
                    Some(i) => self.set_pressed_icon(i as u32),
                    None => self.set_pressed_icon(NO_ICON),
                }
                // DE epic (Sprint 2): clicking the desktop drops window focus
                // (the keyboard goes back to the shell).
                self.focus_window(FOCUS_NONE);
                return;
            }
        };
        // A window press moves focus off any highlighted icon.
        self.set_pressed_icon(NO_ICON);
        // DE epic (Sprint 2): the pressed window takes keyboard focus.
        self.focus_window(idx as u32);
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
            HitRegion::ScrollUp => self.scroll_console(idx, true),
            HitRegion::ScrollDown => self.scroll_console(idx, false),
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
        // DE epic (Sprint 1): a click — press then release on the same icon —
        // records the spawn intent; releasing off the icon cancels it.  Either
        // way the highlight clears.  (pressed_icon is only ever set by an icon
        // press, which a menu/alert can't have, so this can't collide above.)
        if self.pressed_icon != NO_ICON {
            let on_icon = self
                .icon_rect(self.pressed_icon as usize)
                .map_or(false, |r| r.contains(self.cursor.x, self.cursor.y));
            if on_icon {
                self.pending_spawn = self.pressed_icon;
            }
            self.set_pressed_icon(NO_ICON);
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
            // DE-epic selftest sets up its own state; never reached via main().
            Layout::De => {}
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
            task: None,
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