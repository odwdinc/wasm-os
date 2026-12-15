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

/// Cursor bitmaps (E2 epic, Sprint 4): 8 wide × [`CURSOR_H`] tall, bit 7 =
/// leftmost pixel — the same "raw pixel rows drawn as `fb_rect` blocks" trick
/// as the 5×7 monogram font.  They live here (not in the draw half) so the
/// border geometry ([`dilate8_grow`]) and the shapes are one host-tested
/// source; the WM's draw half only paints them.
///
/// A wedge pointing up-left (the classic pointer head); rows 8–10 are
/// headroom for a tail.
pub const CURSOR_ARROW: [u8; 11] = [
    0x80, 0xC0, 0xE0, 0xF0, 0xF8, 0xFC, 0xFE, 0xFF, 0x00, 0x00, 0x00,
];
/// I-beam — over a console window's text content.
pub const CURSOR_IBAR: [u8; 11] = [
    0x3C, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00,
];
/// Vertical double arrow — top/bottom resize edges.
pub const CURSOR_RESIZE_NS: [u8; 11] = [
    0x18, 0x3C, 0x7E, 0x18, 0x18, 0x18, 0x18, 0x7E, 0x3C, 0x18, 0x00,
];
/// Horizontal double arrow — left/right resize edges.
pub const CURSOR_RESIZE_EW: [u8; 11] = [
    0x00, 0x00, 0x66, 0x7E, 0xFF, 0x7E, 0x66, 0x00, 0x00, 0x00, 0x00,
];
/// Diagonal double arrow — resize corners.
pub const CURSOR_RESIZE_DIAG: [u8; 11] = [
    0xC0, 0x80, 0x20, 0x10, 0x10, 0x08, 0x08, 0x04, 0x02, 0x03, 0x01,
];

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
/// `lib.rs` (apple bitmap at 8, File text at 32, Edit at 112; 16 px glyphs at
/// `MENU_SCALE = 2`).  E6 epic: the DE-epic `View` item is gone — its only
/// entry moved to the Apple menu.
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
    /// File ▸ Refresh Icons — re-run `fs_list` and rebuild the icon grid so
    /// `.wasm` files added since boot appear without a reboot (E6, plan 6.14).
    /// The rescan is host I/O, so the action only records the intent; `lib.rs`
    /// executes it (same pattern as [`WmState::pending_power`]).
    RefreshIcons,
    /// File ▸ Files — opens (or raises) the WM's file-manager window (E6 plan
    /// 6.3).  The `fs_list` re-read is host I/O: `open_files` records the
    /// `files_refresh` intent for `lib.rs` to execute.
    Files,
    /// Apple ▸ About This WM — opens the info alert (Sprint 5).
    About,
    /// File ▸ Test Alert — opens the OK/Cancel confirm alert (Sprint 5).
    AlertTest,
    /// Apple ▸ Task Manager — opens (or raises) the WM's task-manager window
    /// (DE epic, Sprint 5; moved out of the DE-epic `View` menu by E6).
    TaskManager,
    /// Apple ▸ System Settings — opens (or raises) the settings window (E6).
    Settings,
    /// Apple ▸ Terminal (E9) — launches the `term` app through the
    /// icon-spawn channel (the icon exists iff `desktop.list` registered it
    /// and `term.wasm` is on disk); without the icon, a loud error alert.
    Terminal,
    /// Apple ▸ Shut Down — confirm alert, then `sys.shutdown` (E6).
    Shutdown,
    /// Apple ▸ Restart — confirm alert, then `sys.reboot` (E6).
    Restart,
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
/// `ConfirmKill` (DE epic, Sprint 5) is `Confirm`'s two-button shape with the
/// task manager's wording — its OK turns the remembered handle into a kill
/// intent ([`WmState::ask_kill`]).
/// `ConfirmShutdown` / `ConfirmRestart` (E6 epic) are the Apple-menu power
/// actions' two-button shape — their OK records [`WmState::pending_power`],
/// which `lib.rs` executes via `sys.shutdown` / `sys.reboot`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AlertKind {
    Info,
    Confirm,
    Error,
    NoSurface,
    ConfirmKill,
    ConfirmShutdown,
    ConfirmRestart,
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
    let n = if kind == AlertKind::Confirm
        || kind == AlertKind::ConfirmKill
        || kind == AlertKind::ConfirmShutdown
        || kind == AlertKind::ConfirmRestart
    {
        2
    } else {
        1
    };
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
        // E6 epic: the Apple menu is the system menu — About, the task manager
        // (moved here from the DE-epic `View` menu, which is now gone), the
        // settings window, and the power actions.  Both system windows are
        // WM-owned; neither ever spawns a task.
        BAR_APPLE => &[
            MenuItem { action: MenuAction::About, label: b"About This WM", enabled: true },
            MenuItem { action: MenuAction::TaskManager, label: b"Task Manager", enabled: true },
            MenuItem { action: MenuAction::Settings, label: b"System Settings", enabled: true },
            MenuItem { action: MenuAction::Terminal, label: b"Terminal", enabled: true },
            MenuItem { action: MenuAction::Shutdown, label: b"Shut Down", enabled: true },
            MenuItem { action: MenuAction::Restart, label: b"Restart", enabled: true },
        ],
        BAR_FILE => &[
            MenuItem { action: MenuAction::NewWindow, label: b"New Window", enabled: true },
            MenuItem { action: MenuAction::CloseWindow, label: b"Close Window", enabled: true },
            MenuItem { action: MenuAction::RefreshIcons, label: b"Refresh Icons", enabled: true },
            MenuItem { action: MenuAction::AlertTest, label: b"Test Alert", enabled: true },
            MenuItem { action: MenuAction::Files, label: b"Files", enabled: true },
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

/// E9 desktop registration: the manifest (`desktop.list`, FAT root) holds one
/// app basename per line; only listed apps get desktop icons.  Pure parse so
/// the host tests cover it — `lib.rs` feeds it the `fs_read` bytes.
pub const MANIFEST_MAX: usize = 16;

/// Parse a `desktop.list` buffer: each line trimmed of spaces/`\r`, empty
/// lines and `#` comments skipped.  Names are slices of `buf`; fills up to
/// `out.len()` slots and returns how many.
pub fn parse_manifest<'a>(buf: &'a [u8], out: &mut [&'a [u8]; MANIFEST_MAX]) -> usize {
    let mut n = 0;
    let mut off = 0;
    while off < buf.len() && n < MANIFEST_MAX {
        let mut end = off;
        while end < buf.len() && buf[end] != b'\n' {
            end += 1;
        }
        let mut line = &buf[off..end];
        while matches!(line.last(), Some(&b'\r') | Some(&b' ')) {
            line = &line[..line.len() - 1];
        }
        while line.first() == Some(&b' ') {
            line = &line[1..];
        }
        if !line.is_empty() && line[0] != b'#' {
            out[n] = line;
            n += 1;
        }
        off = end + 1;
    }
    n
}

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
    /// DE epic (Sprint 5): a **WM-owned utility** icon (the task manager)
    /// rather than an app discovered on disk.  Clicking it opens the WM's own
    /// system window instead of recording a spawn intent, so the name is never
    /// passed to `task_spawn`.
    pub system: bool,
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
            system: false,
        }
    }

    /// A WM-owned utility icon (DE epic, Sprint 5) — see [`AppIcon::system`].
    pub fn system_icon(name: &[u8]) -> AppIcon {
        let mut ic = AppIcon::from_name(name);
        ic.system = true;
        ic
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

/// Cursor shape (E2 epic, Sprint 4, item 2.6): the pointer's appearance is
/// derived from the same hit-testing the press path uses, so a shape can never
/// disagree with what pressing there would do.  Rendering lives in the WM's
/// draw half; this is the pure decision.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CursorShape {
    /// Default arrow.
    Arrow,
    /// Vertical double arrow — top/bottom resize edges.
    ResizeNS,
    /// Horizontal double arrow — left/right resize edges.
    ResizeEW,
    /// Diagonal double arrow — resize corners (both edge bits set).
    ResizeDiag,
    /// I-beam — over a console window's text content.
    IBeam,
}

/// One-pixel dilation, grown by one row/column on every side (E2 Sprint 4
/// follow-up): a pixel is set in the result if it or any of its eight
/// neighbours is set in `bits`.  This is the cursor's border geometry — the
/// WM paints the dilated shape in black *under* the shape's fill, so the
/// pointer stays legible on both the gray desktop and white window content
/// (a white shape on a white window was invisible).  Growing the box means
/// the border survives where the shape touches the sprite's edge.
///
/// Pure and host-tested (`wasm-test/tests/wm_core.rs`); width fixed at
/// [`CURSOR_W`] = 8, height is `bits.len()`, and `out` must be
/// `bits.len() + 2` bytes.  The caller draws `out` at `(x - scale, y - scale)`
/// so its extra ring lands around `bits` at `(x, y)`.
pub fn dilate8_grow(bits: &[u8], out: &mut [u8]) {
    let h = bits.len() as i32;
    for row in 0..out.len() {
        let r = row as i32 - 1; // `out`'s row 0 is the sprite's row -1
        let mut m = 0u8;
        for col in 0..8 {
            let c = col as i32 - 1;
            let mut set = false;
            for dr in -1..=1 {
                for dc in -1..=1 {
                    let rr = r + dr;
                    let cc = c + dc;
                    if rr < 0 || rr >= h || cc < 0 || cc > 7 { continue; }
                    if (bits[rr as usize] >> (7 - cc as u32)) & 1 == 1 {
                        set = true;
                        break;
                    }
                }
                if set { break; }
            }
            if set { m |= 1u8 << (7 - col as u32); }
        }
        out[row] = m;
    }
}

/// What a press landed on inside a window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HitRegion {
    /// Close box (left of the title bar) — press closes the window.
    CloseBox,
    /// Zoom box (right of the title bar) — press toggles maximize/restore.
    ZoomBox,
    /// Minimize box (just left of the zoom box, E6 item 6.4) — press collapses
    /// the window to its title bar, docked at the bottom of the screen
    /// ([`WmState::minimize`]).
    MinBox,
    /// A minimized window's docked title bar — press restores the window
    /// (the whole bar is the restore button).
    DockBar,
    /// File-manager window (E6 plan 6.3): a row of the FAT listing — press
    /// launches the row's app if it is one (`.wasm`); other rows are inert.
    FileRow,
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
    /// Task-manager window (DE epic, Sprint 5): a row of the task list — press
    /// selects the row and focuses the window bound to that task, if any.  The
    /// row index is recovered from `y` by [`WmState::tm_row_at`]; a press below
    /// the last row (the list rect covers all [`TM_MAX_ROWS`] rows) selects
    /// nothing.
    TmRow,
    /// Task-manager window: the **Kill** button — press asks to terminate the
    /// selected task (a confirm alert, then [`WmState::take_kill`]).
    TmKill,
    /// Task-manager window: the **Refresh** button — press forces an immediate
    /// re-poll of `task_list` and repaints the list.
    TmRefresh,
    /// Settings window: a row's −/+ or toggle button — the row is recovered
    /// from the y coordinate at press time (the region carries no index).
    StControl,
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
    /// Screen-space rect the cursor occupies (scale applied), **including the
    /// one-pixel outline border** (E2 Sprint 4 follow-up).  The drawn cursor
    /// is the fill at `(x, y)` *plus* the dilated ring painted at
    /// `(x - scale, y - scale)`, so the damage rect has to cover the ring or
    /// its overhang survives a cursor move as dirty pixels — the ring reaches
    /// `scale` px left/top/bottom of the fill and `CURSOR_H + 2` rows tall.
    pub fn rect(&self) -> Rect {
        Rect::new(
            self.x - CURSOR_SCALE,
            self.y - CURSOR_SCALE,
            (CURSOR_W + 1) * CURSOR_SCALE,
            (CURSOR_H + 2) * CURSOR_SCALE,
        )
    }
}

// ── DE epic (Sprint 3): GUI window surfaces ───────────────────────────────────

/// **E4 epic (Sprint 4): the `GUI_APPS` table and `gui_native_size` are gone.**
///
/// They used to be the WM's only source of "is this app a GUI app, and at what
/// native size" — which meant adding a framebuffer app was a WM source edit.
/// Every app now declares its own window with `env.win_open` (self-attach), and
/// the WM discovers it by polling `env.win_list` (`discover_gui` in `lib.rs`).
/// GUI-ness is a property the **app** declares, not one the WM looks up.
///
/// `nes`, `gb` and `doom` have all migrated.  If a future app needs a window and
/// does not get one, the fix is in *that app* — call `win_present()` then
/// `win_open(w, h)` at startup — not here.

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

/// What a window *is* (DE epic, Sprint 5).
///
/// A [`WindowKind::System`] window is WM-owned — the task manager.  It has no
/// bound task, so the kernel's keyboard router never targets it and no mouse
/// events are delivered to it ([`WmState::input_target`] returns `None` for it);
/// its keys stay with the shell.  Its close box closes the window and kills
/// nothing, because there is no task behind it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WindowKind {
    /// A normal window: an unbound cascade window, or one bound to a task.
    User,
    /// A WM-owned system window (the task manager).
    System,
    /// A WM-owned settings window (E6 epic) — same no-task semantics as
    /// [`WindowKind::System`], a separate kind so the two windows' lookups
    /// (`task_manager_slot` / `settings_slot`) stay unambiguous.
    Settings,
    /// A WM-owned file-manager window (E6 plan 6.3) — same no-task semantics;
    /// lists the FAT root and launches `.wasm` apps on a row click.
    Files,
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
    /// E6 epic (item 6.4): true while minimized — the window is off-screen
    /// ([`WmState::hit`] and [`WmState::paint_order`] skip it), but its task
    /// keeps running.  The task-manager row (or the Apple-menu open path for a
    /// system window) restores it.
    pub minimized: bool,
    /// The window's rect before the last zoom (what "restore" puts back);
    /// meaningless when [`Window::zoomed`] is false.
    pub saved: Rect,
    /// DE epic (Sprint 1): the engine pool handle of the task this window
    /// launches and is bound to, or `None` for an unbound demo/cascade window.
    /// Closing a bound window records a pending kill for that handle.
    pub task: Option<u32>,
    /// DE epic (Sprint 5): what kind of window this is (see [`WindowKind`]).
    pub kind: WindowKind,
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

    /// Minimize box (E6 6.4): 2 px left of the zoom box — press minimizes.
    /// At [`MIN_W`] it clears the close box (166..178 vs 104..116 on win1).
    pub fn min_box(&self) -> Rect {
        Rect::new(self.zoom_box().x - 2 - BOX, self.y + BOX_MARGIN, BOX, BOX)
    }

    /// Whether this window offers a minimize box (E6 6.4): only where a
    /// restore path exists — task-bound windows come back via a task-manager
    /// row, system windows via their Apple-menu open path.  An unbound
    /// (demo / New Window) window would strand, so it gets no box.
    pub fn can_minimize(&self) -> bool {
        self.task.is_some() || self.kind == WindowKind::System || self.kind == WindowKind::Settings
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
        } else if self.can_minimize() && self.min_box().contains(x, y) {
            Some(HitRegion::MinBox)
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
        } else if self.kind == WindowKind::System {
            // Task manager (DE epic, Sprint 5): its Kill / Refresh buttons sit
            // in the bottom resize corner, so — like a console window's scroll
            // buttons — they win over the resize zone; then the list rows.
            let c = self.content();
            if tm_kill_btn(c).contains(x, y) {
                Some(HitRegion::TmKill)
            } else if tm_refresh_btn(c).contains(x, y) {
                Some(HitRegion::TmRefresh)
            } else if tm_list_rect(c).contains(x, y) {
                Some(HitRegion::TmRow)
            } else {
                Some(HitRegion::Content)
            }
        } else if self.kind == WindowKind::Settings {
            // Settings window (E6): the row buttons, like the task manager's,
            // win over the resize corner.  The row index is recovered from `y`
            // at press time (`st_row_index`), so one region covers all rows;
            // the checked rects mirror `st_press` exactly (only the pattern
            // row has a toggle) so a shape never disagrees with a press.
            let c = self.content();
            for i in 0..ST_ROWS {
                let toggle_hit = i == ST_PATTERN && st_toggle_btn(c, i).contains(x, y);
                if st_plus_btn(c, i).contains(x, y)
                    || st_minus_btn(c, i).contains(x, y)
                    || toggle_hit
                {
                    return Some(HitRegion::StControl);
                }
            }
            Some(HitRegion::Content)
        } else if self.kind == WindowKind::Files {
            // File manager (E6 6.3): one region covers all rows (the index is
            // recovered from `y` at press time, like the task manager's).
            if fl_list_rect(self.content()).contains(x, y) {
                Some(HitRegion::FileRow)
            } else {
                Some(HitRegion::Content)
            }
        } else if self.resize_mask(x, y) != 0 {
            Some(HitRegion::Resize)
        } else if self.title_bar().contains(x, y) {
            Some(HitRegion::TitleBar)
        } else {
            Some(HitRegion::Content)
        }
    }
}

// ── DE epic (Sprint 5): task manager ───────────────────────────────────────────

/// The task manager's desktop-icon name.  WM-owned: clicking the icon opens
/// the WM's own system window, and the name is never passed to `task_spawn`.
pub const TM_ICON_NAME: &[u8] = b"taskmgr";

/// Rows the list can show — one per kernel task slot ([`MAX_WINDOWS`] == the
/// engine's `MAX_INSTANCES`); exited-but-windowed tasks share the same cap.
pub const TM_MAX_ROWS: usize = MAX_WINDOWS;
/// Name-field capacity in bytes (13 × 8 px glyphs fill the 104 px column).
pub const TM_NAME_MAX: usize = 13;
/// Sentinel row index: no row selected.
pub const TM_NO_ROW: u32 = u32::MAX;
/// Sentinel handle: no task awaiting a kill confirmation.
pub const NO_HANDLE: u32 = u32::MAX;
/// Idle re-poll interval (ms).  Window events (spawn / close / focus / select /
/// Refresh) force an immediate re-poll, so this only bounds the idle case.
pub const TM_POLL_MS: u32 = 500;

/// Kernel task-state codes as reported by `env.task_list` (record field 3) —
/// mirrored from `kernel/src/wasm/engine.rs` `host_task_list`, which maps
/// `task::TaskState::{Ready, Running, Suspended, Sleeping}` onto 0..=3.  A host
/// test pins the mapping so the WM cannot drift from the kernel silently.
pub const TS_READY: u8 = 0;
pub const TS_RUNNING: u8 = 1;
pub const TS_SUSPENDED: u8 = 2;
pub const TS_SLEEPING: u8 = 3;
/// WM-invented state: the task is **gone** — it has left `task_list` — but its
/// window is still open showing the exit banner.  The kernel has no such state
/// (a dead task is removed from the queue), so the WM derives the row from the
/// window it still has.
pub const TS_EXITED: u8 = 4;

/// One task-list row: everything the manager shows about a task.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TaskRow {
    /// Engine pool handle (the same currency `task_kill` / `input_focus` use).
    pub handle: u32,
    pub name: [u8; TM_NAME_MAX],
    pub name_len: u8,
    /// A [`TS_*`] code.
    pub state: u8,
    /// Uptime in **milliseconds** — the kernel's PIT ticks are 1 ms
    /// (`PIT_DIVISOR = 1193` ≈ 1 kHz) and `task_list` reports `ticks - spawned`.
    /// Rendered as seconds (the column is 5 glyphs wide).
    pub uptime: u32,
    /// The window slot bound to this task, or [`FOCUS_NONE`] when it has no
    /// window (spawned from the shell, or before its window opened).
    pub win: u32,
}

/// The all-zero row the list is built from (and the filler past [`TaskManagerView::n_rows`]).
const EMPTY_ROW: TaskRow = TaskRow {
    handle: 0,
    name: [0u8; TM_NAME_MAX],
    name_len: 0,
    state: TS_READY,
    uptime: 0,
    win: FOCUS_NONE,
};

impl TaskRow {
    /// The zero row — filler past [`TaskManagerView::n_rows`], and the value an
    /// unparsed record decodes to.
    pub const fn empty() -> TaskRow {
        EMPTY_ROW
    }

    /// The name bytes (never NUL-terminated; length is [`TaskRow::name_len`]).
    pub fn name(&self) -> &[u8] {
        &self.name[..self.name_len as usize]
    }

    /// Build a row from raw fields (name truncated to [`TM_NAME_MAX`]).
    pub fn new(handle: u32, name: &[u8], state: u8, uptime: u32) -> TaskRow {
        let n = name.len().min(TM_NAME_MAX);
        let mut buf = [0u8; TM_NAME_MAX];
        buf[..n].copy_from_slice(&name[..n]);
        TaskRow {
            handle,
            name: buf,
            name_len: n as u8,
            state,
            uptime,
            win: FOCUS_NONE,
        }
    }

    /// The STATE-column label for this row's state code.
    pub fn state_name(&self) -> &'static [u8] {
        match self.state {
            TS_READY => b"ready",
            TS_RUNNING => b"run",
            TS_SUSPENDED => b"wait",
            TS_SLEEPING => b"sleep",
            _ => b"exit",
        }
    }

    /// True when the kernel still has this task — i.e. when **Kill** applies.
    /// An exited row's window already shows its banner, and killing a dead pool
    /// slot is a no-op in the kernel, so the button ignores it.
    pub fn is_live(&self) -> bool {
        self.state != TS_EXITED
    }
}

/// Task-manager metrics: header row, list rows, the gap above the buttons, and
/// the button strip.  All geometry derives from these, so hit-testing and
/// drawing cannot disagree.
pub const TM_HDR_H: i32 = 12;
pub const TM_ROW_H: i32 = 12;
pub const TM_GAP_H: i32 = 6;
pub const TM_BTN_H: i32 = 18;
pub const TM_PAD: i32 = 8;
pub const TM_KILL_W: i32 = 56;
pub const TM_REFRESH_W: i32 = 72;
pub const TM_BTN_GAP: i32 = 8;
/// Column x offsets inside the content rect (8 px glyphs at scale 1):
/// ID (3 chars) · NAME (13) · STATE (6) · UP s (5) · WIN (4).
pub const TM_COL_ID: i32 = 6;
pub const TM_COL_NAME: i32 = 34;
pub const TM_COL_STATE: i32 = 138;
pub const TM_COL_UP: i32 = 190;
pub const TM_COL_WIN: i32 = 244;

/// The column headers, paired with their x offsets — the renderer draws these
/// once above the rows so the columns are self-describing, and the offsets are
/// the same constants the row geometry uses, so labels and cells cannot drift.
pub const TM_HEADERS: [(&[u8], i32); 5] = [
    (b"ID", TM_COL_ID),
    (b"NAME", TM_COL_NAME),
    (b"STATE", TM_COL_STATE),
    (b"UP s", TM_COL_UP),
    (b"WIN", TM_COL_WIN),
];
/// Default task-manager window size — wide enough for every column plus the
/// button strip, tall enough for [`TM_MAX_ROWS`] rows.
pub const TM_W: i32 = 288;
pub const TM_H: i32 = TITLEBAR_H + TM_HDR_H + TM_MAX_ROWS as i32 * TM_ROW_H
    + TM_GAP_H + TM_BTN_H + TM_PAD;

/// The list area inside a content rect: the header row plus [`TM_MAX_ROWS`] row
/// slots (slots past the last task render empty).
pub fn tm_list_rect(content: Rect) -> Rect {
    Rect::new(
        content.x,
        content.y + TM_HDR_H,
        content.w,
        TM_MAX_ROWS as i32 * TM_ROW_H,
    )
}

/// Row `i`'s rect, or `None` when the index is out of range.
pub fn tm_row_rect(content: Rect, i: u32) -> Option<Rect> {
    if i >= TM_MAX_ROWS as u32 {
        return None;
    }
    let l = tm_list_rect(content);
    Some(Rect::new(l.x, l.y + i as i32 * TM_ROW_H, l.w, TM_ROW_H))
}

/// The uptime column's strip inside the list area — one rect covering every
/// row's uptime cells, so a poll that only advanced the clock damages once
/// instead of once per row (the dirty set is [`MAX_DIRTY`] deep).
pub fn tm_uptime_rect(content: Rect, n_rows: u32) -> Rect {
    let l = tm_list_rect(content);
    Rect::new(
        content.x + TM_COL_UP,
        l.y,
        TM_COL_WIN - TM_COL_UP,
        n_rows.min(TM_MAX_ROWS as u32) as i32 * TM_ROW_H,
    )
}

/// Button index → rect: 0 = **Kill**, 1 = **Refresh**.  `None` out of range.
pub fn tm_btn_rect(content: Rect, i: u32) -> Option<Rect> {
    let y = content.bottom() - TM_PAD - TM_BTN_H;
    match i {
        0 => Some(Rect::new(content.x + TM_PAD, y, TM_KILL_W, TM_BTN_H)),
        1 => Some(Rect::new(
            content.x + TM_PAD + TM_KILL_W + TM_BTN_GAP,
            y,
            TM_REFRESH_W,
            TM_BTN_H,
        )),
        _ => None,
    }
}

/// The **Kill** button's rect.
pub fn tm_kill_btn(content: Rect) -> Rect {
    tm_btn_rect(content, 0).unwrap_or_else(|| Rect::new(0, 0, 0, 0))
}

/// The **Refresh** button's rect.
pub fn tm_refresh_btn(content: Rect) -> Rect {
    tm_btn_rect(content, 1).unwrap_or_else(|| Rect::new(0, 0, 0, 0))
}

// ── E6 epic (plan 6.3): file-manager window ────────────────────────────────────

/// File-manager window width; height = title bar + header + [`FL_MAX_ROWS`]
/// rows.  Centred on open like the other system windows.
pub const FL_W: i32 = 320;
pub const FL_ROW_H: i32 = 12;
pub const FL_HDR_H: i32 = 12;
/// The FAT root holds ~30 entries; the list shows the first [`FL_MAX_ROWS`].
pub const FL_MAX_ROWS: usize = 24;
pub const FL_H: i32 = TITLEBAR_H + FL_HDR_H + FL_MAX_ROWS as i32 * FL_ROW_H;
/// Name column: pad inside the content; names truncate to [`FL_NAME_MAX`]
/// glyphs (8 px each) so the size column can never collide.
pub const FL_NAME_PAD: i32 = 4;
pub const FL_NAME_MAX: usize = 24;
/// Size column: right-aligned, this many px from the content's right edge.
pub const FL_SIZE_PAD: i32 = 4;

/// One file-manager row (E6 6.3): a FAT root entry as `fs_list` reports it.
/// E9 sprint 4: names are relative to [`FilesView::cwd`], and a row can be a
/// derived directory instead of a disk entry.
#[derive(Clone, Copy)]
pub struct FileRow {
    pub name: [u8; 32],
    pub name_len: u8,
    pub size: u32,
    /// `fs_list` flags bit1 — a `.wasm` app, i.e. launchable by a row click.
    pub is_app: bool,
    /// A derived directory row (the first `/` component of a path-qualified
    /// name); `fs_list` reports no dirs, so entering one is the only way in.
    pub is_dir: bool,
}

impl FileRow {
    pub fn name(&self) -> &[u8] {
        &self.name[..self.name_len as usize]
    }
}

/// The file-manager list (E6 6.3).  Filled by `lib.rs` from `fs_list` when the
/// window opens (the `files_refresh` intent) — between opens the disk only
/// changes as far as the shell is concerned.  E9 sprint 4: it browses one
/// directory at a time ([`Self::cwd`]); a row click on a dir row or `..`
/// rewrites the cwd and re-fires the refresh intent.
#[derive(Clone, Copy)]
pub struct FilesView {
    pub rows: [FileRow; FL_MAX_ROWS],
    pub n_rows: u32,
    /// The directory being browsed (empty = the FAT root).  Row names are
    /// relative to it; a click re-joins them back into path-qualified names
    /// with [`join_path`].
    pub cwd: [u8; FL_PATH_MAX],
    pub cwd_len: u8,
}

/// Path-length cap for [`FilesView::cwd`] (FAT 8.3 plus subdirs stays far
/// below; a longer path is truncated, never split).
pub const FL_PATH_MAX: usize = 32;

/// One `fs_list` record as [`FilesView::fill`] consumes it (E9 sprint 4): the
/// path-qualified name plus the two bits `lib.rs` decodes from the raw bytes.
#[derive(Clone, Copy)]
pub struct FileRec {
    pub name: [u8; 32],
    pub name_len: u8,
    pub size: u32,
    pub is_app: bool,
}

/// A taken name-keyed spawn intent (E9 sprint 4) — an owned copy of the name
/// bytes so the caller can hand them to `task_spawn` and to
/// [`WmState::complete_spawn_name`] without borrowing the state.
#[derive(Clone, Copy)]
pub struct SpawnName {
    pub buf: [u8; 32],
    pub len: u8,
}

impl SpawnName {
    pub fn bytes(&self) -> &[u8] {
        &self.buf[..self.len as usize]
    }
}

impl FilesView {
    pub const fn new() -> Self {
        FilesView {
            rows: [
                FileRow {
                    name: [0; 32],
                    name_len: 0,
                    size: 0,
                    is_app: false,
                    is_dir: false,
                };
                FL_MAX_ROWS
            ],
            n_rows: 0,
            cwd: [0; FL_PATH_MAX],
            cwd_len: 0,
        }
    }

    pub fn cwd(&self) -> &[u8] {
        &self.cwd[..self.cwd_len as usize]
    }

    pub fn set_cwd(&mut self, path: &[u8]) {
        let n = path.len().min(FL_PATH_MAX);
        self.cwd = [0; FL_PATH_MAX];
        self.cwd[..n].copy_from_slice(&path[..n]);
        self.cwd_len = n as u8;
    }

    /// E9 sprint 4: return to the parent directory (no-op at the root).  The
    /// path is copied locally first — passing a borrowed slice of `self.cwd`
    /// into `set_cwd` would borrow `self` twice.
    pub fn go_up(&mut self) {
        let cl = self.cwd_len as usize;
        let mut cur = [0u8; FL_PATH_MAX];
        cur[..cl].copy_from_slice(&self.cwd[..cl]);
        let up = parent_path(&cur[..cl]);
        self.set_cwd(up);
    }

    /// E9 sprint 4 (pure): rebuild the rows for the current cwd from `fs_list`
    /// records.  A record whose name starts with the cwd contributes the rest
    /// as a row; the first `/` component of the rest becomes a deduped dir row;
    /// a non-empty cwd gets a leading `..` row.  Names stay relative, so the
    /// renderer needs no prefix stripping and the cwd is the only state that
    /// moves.
    pub fn fill(&mut self, recs: &[FileRec]) {
        // Local copy: the row assignments below would conflict with a borrow of
        // `self.cwd` kept alive by a slice.
        let cl = self.cwd_len as usize;
        let mut cwd_buf = [0u8; FL_PATH_MAX];
        cwd_buf[..cl].copy_from_slice(&self.cwd[..cl]);
        let cwd = &cwd_buf[..cl];
        let mut n = 0usize;
        if !cwd.is_empty() {
            self.rows[n] = FileRow {
                name: {
                    let mut d = [0u8; 32];
                    d[..2].copy_from_slice(b"..");
                    d
                },
                name_len: 2,
                size: 0,
                is_app: false,
                is_dir: false,
            };
            n += 1;
        }
        // Two passes, dirs first: the row list is capped and a dir discovered
        // after a dozen root files would otherwise sit below the fold with no
        // scroll to reach it.  Dirs keep first-seen order; files keep record
        // order.
        for rec in recs {
            if n >= FL_MAX_ROWS {
                break;
            }
            let name = &rec.name[..rec.name_len as usize];
            let Some(rest) = name.strip_prefix(cwd) else { continue };
            let rest = rest.strip_prefix(b"/").unwrap_or(rest);
            let Some(p) = rest.iter().position(|&b| b == b'/') else { continue };
            let dir = &rest[..p];
            let dup = self.rows[..n].iter().any(|r| r.is_dir && r.name() == dir);
            if !dup {
                let l = dir.len().min(32);
                let mut dn = [0u8; 32];
                dn[..l].copy_from_slice(&dir[..l]);
                self.rows[n] = FileRow {
                    name: dn,
                    name_len: l as u8,
                    size: 0,
                    is_app: false,
                    is_dir: true,
                };
                n += 1;
            }
        }
        for rec in recs {
            if n >= FL_MAX_ROWS {
                break;
            }
            let name = &rec.name[..rec.name_len as usize];
            let Some(rest) = name.strip_prefix(cwd) else { continue };
            let rest = rest.strip_prefix(b"/").unwrap_or(rest);
            if rest.is_empty() || rest.contains(&b'/') {
                continue;
            }
            let l = rest.len().min(32);
            let mut fn_ = [0u8; 32];
            fn_[..l].copy_from_slice(&rest[..l]);
            self.rows[n] = FileRow {
                name: fn_,
                name_len: l as u8,
                size: rec.size,
                is_app: rec.is_app,
                is_dir: false,
            };
            n += 1;
        }
        self.n_rows = n as u32;
    }
}

/// E9 sprint 4: `cwd` + "/" + `name` (an empty cwd yields just `name`) — the
/// join that turns a relative row back into the path-qualified name the host
/// fns want.  Returns the bytes and their length.
pub fn join_path(cwd: &[u8], name: &[u8]) -> ([u8; 64], usize) {
    let mut out = [0u8; 64];
    let mut l = 0;
    if !cwd.is_empty() {
        let n = cwd.len().min(63);
        out[..n].copy_from_slice(&cwd[..n]);
        l = n;
        out[l] = b'/';
        l += 1;
    }
    let n = name.len().min(64 - l);
    out[l..l + n].copy_from_slice(&name[..n]);
    (out, l + n)
}

/// The parent directory of `cwd`, or empty for a one-component path.
pub fn parent_path(cwd: &[u8]) -> &[u8] {
    match cwd.iter().rposition(|&b| b == b'/') {
        Some(p) => &cwd[..p],
        None => &[],
    }
}

/// The list area inside a content rect: header row + [`FL_MAX_ROWS`] slots.
pub fn fl_list_rect(content: Rect) -> Rect {
    Rect::new(
        content.x,
        content.y + FL_HDR_H,
        content.w,
        FL_MAX_ROWS as i32 * FL_ROW_H,
    )
}

/// Row `i`'s rect, or `None` when the index is out of range.
pub fn fl_row_rect(content: Rect, i: u32) -> Option<Rect> {
    if i >= FL_MAX_ROWS as u32 {
        return None;
    }
    let l = fl_list_rect(content);
    Some(Rect::new(l.x, l.y + i as i32 * FL_ROW_H, l.w, FL_ROW_H))
}

/// Row index under `(x, y)` inside the file list, or `None` outside it.
pub fn fl_row_index(content: Rect, x: i32, y: i32) -> Option<u32> {
    let l = fl_list_rect(content);
    if !l.contains(x, y) {
        return None;
    }
    let i = (y - l.y) / FL_ROW_H;
    if i >= FL_MAX_ROWS as i32 {
        return None;
    }
    Some(i as u32)
}

/// Row index under `(x, y)` inside the list area, or `None`.  The header row is
/// not a row; neither is the gap above the buttons.
pub fn tm_row_index(content: Rect, x: i32, y: i32) -> Option<u32> {
    let l = tm_list_rect(content);
    if !l.contains(x, y) {
        return None;
    }
    let off = y - l.y;
    if off < 0 {
        return None;
    }
    let i = off / TM_ROW_H;
    if i >= TM_MAX_ROWS as i32 {
        return None;
    }
    Some(i as u32)
}

/// The task manager's row table and selection.  Fed by
/// [`WmState::sync_tasks`] from an `env.task_list` snapshot; the renderer reads
/// it, [`WmState::tm_kill_target`] turns the selection into a handle.
#[derive(Clone, Copy, Debug)]
pub struct TaskManagerView {
    pub rows: [TaskRow; TM_MAX_ROWS],
    /// Live row count (`rows[n_rows..]` is [`EMPTY_ROW`] filler).
    pub n_rows: u32,
    /// Selected row index (the Kill button's target), or [`TM_NO_ROW`].
    pub selected: u32,
    /// `uptime_ms` of the last re-poll — the throttle's clock.
    last_poll: u32,
    /// Set by a window event or Refresh: re-poll next frame regardless of the
    /// throttle, so the list is never a frame stale after something changed.
    poll_now: bool,
}

impl TaskManagerView {
    /// An empty, closed-manager view (polls on the first frame it is shown).
    pub const fn new() -> Self {
        TaskManagerView {
            rows: [EMPTY_ROW; TM_MAX_ROWS],
            n_rows: 0,
            selected: TM_NO_ROW,
            last_poll: 0,
            poll_now: true,
        }
    }

    /// Row `i`, or `None` past the live count.
    pub fn row(&self, i: u32) -> Option<&TaskRow> {
        if i < self.n_rows {
            Some(&self.rows[i as usize])
        } else {
            None
        }
    }

    /// True when the list should be re-read this frame: an event asked for it,
    /// or [`TM_POLL_MS`] have elapsed since the last poll.
    pub fn poll_due(&self, now_ms: u32) -> bool {
        self.poll_now || now_ms.wrapping_sub(self.last_poll) >= TM_POLL_MS
    }

    /// Record a poll at `now_ms` (clears the event request).
    pub fn mark_poll(&mut self, now_ms: u32) {
        self.last_poll = now_ms;
        self.poll_now = false;
    }

    /// Ask for an immediate re-poll (window events, Refresh).
    pub fn request_poll(&mut self) {
        self.poll_now = true;
    }

    /// The handle the **Kill** button would terminate: the selected row's task,
    /// when the kernel still has it.  `None` when nothing is selected, the list
    /// is empty, or the selection is an exited task — the renderer greys the
    /// button out on `None`, and [`WmState::press`] ignores the click.
    pub fn kill_target(&self) -> Option<u32> {
        self.row(self.selected).and_then(|r| {
            if r.is_live() {
                Some(r.handle)
            } else {
                None
            }
        })
    }
}

impl Default for TaskManagerView {
    fn default() -> Self {
        TaskManagerView::new()
    }
}

// ── E6 epic: themes ───────────────────────────────────────────────────────────
//
// The settings window's Appearance row picks a [`Theme`]; every draw site
// reads its colours from [`Theme::palette`] instead of hard-coded constants.
// The constants that remain in `draw.rs`/`lib.rs` (`WIN_BG`, `HI_BG`, …) are
// the **Classic** values — the selftests assert against them and the default
// theme *is* Classic, so they cannot drift from what a fresh boot draws.

/// A colour set, one per theme.  Every draw site reads its colours from here.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Palette {
    /// Desktop fill.
    pub desktop: u32,
    /// Desktop dither squares (the pattern setting's second colour).
    pub dither: u32,
    /// Menu-bar strip background / text.
    pub bar_bg: u32,
    pub bar_fg: u32,
    /// Window interior / text / border ring.
    pub win_bg: u32,
    pub win_fg: u32,
    pub win_line: u32,
    /// Focused window's title bar.
    pub focus_bar: u32,
    /// Console terminal background / text, scroll-button fill.
    pub con_bg: u32,
    pub con_fg: u32,
    pub btn_bg: u32,
    /// Inverted-video highlight (menu hover, selected row, default button).
    pub hi_bg: u32,
    pub hi_fg: u32,
    /// Disabled text.
    pub disabled_fg: u32,
    /// Alert drop shadow.
    pub shadow: u32,
}

/// The selectable appearance themes (the settings window's Theme row cycles
/// through them; [`THEME_COUNT`] is its length).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Theme {
    /// The WM-epic System-1 look: 50 % gray desktop, white windows, black bar.
    Classic,
    /// A dark desktop with charcoal windows — the same System-1 geometry.
    Midnight,
    /// Warm paper tones — a cream desktop-side, tan windows.
    Paper,
}

pub const THEME_COUNT: u32 = 3;

/// The theme's display name (the settings window's value label).
pub fn theme_name(t: Theme) -> &'static [u8] {
    match t {
        Theme::Classic => b"Classic",
        Theme::Midnight => b"Midnight",
        Theme::Paper => b"Paper",
    }
}

impl Theme {
    /// The palette this theme draws with.  `Classic` is byte-identical to the
    /// pre-E6 constants (see the section note above).  `const` so the draw
    /// path's `static mut PAL` can initialize to it.
    pub const fn palette(self) -> Palette {
        match self {
            Theme::Classic => Palette {
                desktop: 0x55_55_55,
                dither: 0x4A_4A_4A,
                bar_bg: 0x00_00_00,
                bar_fg: 0xFF_FF_FF,
                win_bg: 0xFF_FF_FF,
                win_fg: 0x00_00_00,
                win_line: 0x00_00_00,
                focus_bar: 0x80_80_80,
                con_bg: 0x00_00_00,
                con_fg: 0xC0_C0_C0,
                btn_bg: 0x55_55_55,
                hi_bg: 0x00_00_00,
                hi_fg: 0xFF_FF_FF,
                disabled_fg: 0x80_80_80,
                shadow: 0x22_22_22,
            },
            Theme::Midnight => Palette {
                desktop: 0x1A_1A_24,
                dither: 0x24_24_30,
                bar_bg: 0x05_05_0A,
                bar_fg: 0xE0_E0_E0,
                win_bg: 0x26_26_2E,
                win_fg: 0xE8_E8_E8,
                win_line: 0x0A_0A_0E,
                focus_bar: 0x3C_3C_48,
                con_bg: 0x10_10_14,
                con_fg: 0xB8_B8_B8,
                btn_bg: 0x3A_3A_44,
                hi_bg: 0xE8_E8_E8,
                hi_fg: 0x26_26_2E,
                disabled_fg: 0x70_70_78,
                shadow: 0x0C_0C_10,
            },
            Theme::Paper => Palette {
                desktop: 0x8B_85_78,
                dither: 0x7E_78_69,
                bar_bg: 0x2E_2A_22,
                bar_fg: 0xF2_EE_DC,
                win_bg: 0xF5_F1_E2,
                win_fg: 0x2A_24_1A,
                win_line: 0x2A_24_1A,
                focus_bar: 0xD8_D2_BC,
                con_bg: 0x20_1C_14,
                con_fg: 0xCF_C8_B0,
                btn_bg: 0xD8_D2_BC,
                hi_bg: 0x2A_24_1A,
                hi_fg: 0xF5_F1_E2,
                disabled_fg: 0x9A_94_84,
                shadow: 0x4A_44_38,
            },
        }
    }
}

// ── E6 epic: the settings window ──────────────────────────────────────────────
//
// A WM-owned system window (like the task manager: no task behind it, keys
// stay with the shell) holding the desktop's basic controls.  Pure state here;
// the host half in `lib.rs` reads the values back each frame and pushes the
// kernel-side ones (`sys.mouse_speed`, `sys.key_repeat`, `audio.volume`) and
// the two display rows (`sys.now`, `net.get_ip`).  Nothing persists across a
// reboot — the defaults below are the kernel's own defaults, so a fresh boot
// and a fresh WM agree.

/// Settings window size.
pub const ST_W: i32 = 340;
pub const ST_H: i32 = 184;
/// Row metrics: height, top/bottom padding, and the square -/+ button side.
pub const ST_ROW_H: i32 = 20;
pub const ST_PAD: i32 = 8;
pub const ST_BTN: i32 = 16;
/// Wide toggle button (the Desktop row's Solid/Dither switch).
pub const ST_TOGGLE_W: i32 = 72;
/// Row count and row ids.
pub const ST_ROWS: u32 = 7;
pub const ST_PATTERN: u32 = 0;
pub const ST_MOUSE: u32 = 1;
pub const ST_REPEAT: u32 = 2;
pub const ST_VOLUME: u32 = 3;
pub const ST_CLOCK: u32 = 4;
pub const ST_THEME: u32 = 5;
pub const ST_NET: u32 = 6;

/// Key-repeat presets the row cycles through (ms between repeats; 0 = off).
/// Mirrors the kernel's `sys.key_repeat` clamp (30..=500).
pub const REPEAT_PRESETS: [u32; 4] = [0, 250, 100, 50];
/// Mouse-speed step (percent) and bounds — the kernel clamps to the same.
pub const MOUSE_STEP: i32 = 25;
pub const MOUSE_MIN: i32 = 25;
pub const MOUSE_MAX: i32 = 400;
/// Volume step and bounds (the kernel's `audio.volume` clamps to 0..=100).
pub const VOL_STEP: i32 = 10;
pub const VOL_MIN: i32 = 0;
pub const VOL_MAX: i32 = 100;

/// The settings window's state: the control values plus the two display rows'
/// text buffers (`lib.rs` fills them from `sys.now` / `net.get_ip`).
#[derive(Clone, Copy, Debug)]
pub struct SettingsView {
    /// Desktop dither on/off (the pattern setting).
    pub pattern: bool,
    /// Cursor speed, percent.
    pub mouse_speed: i32,
    /// Key-repeat interval in ms (0 = off); always one of [`REPEAT_PRESETS`].
    pub repeat_ms: u32,
    /// Speaker volume, 0–100.
    pub volume: u32,
    /// Index into the theme list (0 = [`Theme::Classic`]).
    pub theme: u8,
    /// "YYYY-MM-DD HH:MM:SS" (or the invalid-RTC placeholder), `clock_len` bytes.
    pub clock: [u8; 24],
    pub clock_len: u8,
    /// "IP 10.0.2.15" / "no network", `net_len` bytes.
    pub net: [u8; 24],
    pub net_len: u8,
}

impl SettingsView {
    /// Defaults — equal to the kernel's own defaults, so a fresh WM and a
    /// fresh kernel agree without a sync round.
    pub const fn new() -> Self {
        SettingsView {
            pattern: false,
            mouse_speed: 100,
            repeat_ms: 100,
            volume: 80,
            theme: 0,
            clock: [0u8; 24],
            clock_len: 0,
            net: [0u8; 24],
            net_len: 0,
        }
    }

    /// The theme index as a [`Theme`].
    pub fn theme(&self) -> Theme {
        match self.theme {
            1 => Theme::Midnight,
            2 => Theme::Paper,
            _ => Theme::Classic,
        }
    }

    /// Step the control on row `i` by `dir` (-1 / +1; the toggle row flips
    /// regardless).  Returns true when a value changed — the caller damages
    /// the row (or, for the desktop-wide rows, the whole screen).
    pub fn step(&mut self, row: u32, dir: i32) -> bool {
        match row {
            ST_PATTERN => {
                self.pattern = !self.pattern;
                true
            }
            ST_MOUSE => {
                let v = (self.mouse_speed + dir * MOUSE_STEP).clamp(MOUSE_MIN, MOUSE_MAX);
                if v == self.mouse_speed {
                    false
                } else {
                    self.mouse_speed = v;
                    true
                }
            }
            ST_REPEAT => {
                let cur = REPEAT_PRESETS
                    .iter()
                    .position(|&p| p == self.repeat_ms)
                    .unwrap_or(2);
                let next = cur as i32 + dir;
                if next < 0 || next >= REPEAT_PRESETS.len() as i32 {
                    false
                } else {
                    self.repeat_ms = REPEAT_PRESETS[next as usize];
                    true
                }
            }
            ST_VOLUME => {
                let v = (self.volume as i32 + dir * VOL_STEP).clamp(VOL_MIN, VOL_MAX);
                if v == self.volume as i32 {
                    false
                } else {
                    self.volume = v as u32;
                    true
                }
            }
            ST_THEME => {
                let next = self.theme as i32 + dir;
                if next < 0 || next >= THEME_COUNT as i32 {
                    false
                } else {
                    self.theme = next as u8;
                    true
                }
            }
            // Clock and network rows are display-only.
            _ => false,
        }
    }
}

impl Default for SettingsView {
    fn default() -> Self {
        SettingsView::new()
    }
}

/// Row `i`'s rect inside a content rect, or `None` past the last row.
pub fn st_row_rect(content: Rect, i: u32) -> Option<Rect> {
    if i >= ST_ROWS {
        return None;
    }
    Some(Rect::new(
        content.x,
        content.y + ST_PAD + i as i32 * ST_ROW_H,
        content.w,
        ST_ROW_H,
    ))
}

/// The row whose band contains `y`, or `None` outside the rows.  The button
/// rects sit inside their row's band, so a button press recovers its row this
/// way — the hit region carries no index.
pub fn st_row_index(content: Rect, y: i32) -> Option<u32> {
    let off = y - content.y - ST_PAD;
    if off < 0 {
        return None;
    }
    let i = off / ST_ROW_H;
    if i < ST_ROWS as i32 {
        Some(i as u32)
    } else {
        None
    }
}

/// The **+** button of row `i` (16×16, right-aligned in the row).
pub fn st_plus_btn(content: Rect, i: u32) -> Rect {
    let row = st_row_rect(content, i).unwrap_or(content);
    Rect::new(
        content.right() - 8 - ST_BTN,
        row.y + (ST_ROW_H - ST_BTN) / 2,
        ST_BTN,
        ST_BTN,
    )
}

/// The **−** button of row `i` (left of the **+**, 4 px gap).
pub fn st_minus_btn(content: Rect, i: u32) -> Rect {
    let p = st_plus_btn(content, i);
    Rect::new(p.x - 4 - ST_BTN, p.y, ST_BTN, ST_BTN)
}

/// The row's wide toggle button (the Desktop row's Solid/Dither switch).
pub fn st_toggle_btn(content: Rect, i: u32) -> Rect {
    let row = st_row_rect(content, i).unwrap_or(content);
    Rect::new(
        content.right() - 8 - ST_TOGGLE_W,
        row.y + (ST_ROW_H - ST_BTN) / 2,
        ST_TOGGLE_W,
        ST_BTN,
    )
}

/// Format a packed `sys.now` reading into `buf` as "YYYY-MM-DD HH:MM:SS", or
/// the invalid-RTC placeholder.  The packing (see the kernel's
/// `host_sys_now`): `sec | min<<8 | hour<<16 | mday<<24 | mon<<32 |
/// (year%100)<<40 | dow<<48 | valid<<56`.  Returns the byte count.  Pure so a
/// host test pins the layout against the kernel's packer.
pub fn fmt_clock(buf: &mut [u8; 24], packed: i64) -> usize {
    if packed & (1 << 56) == 0 {
        let msg = b"no RTC";
        buf[..msg.len()].copy_from_slice(msg);
        return msg.len();
    }
    let sec = (packed & 0xFF) as u32;
    let min = ((packed >> 8) & 0xFF) as u32;
    let hour = ((packed >> 16) & 0xFF) as u32;
    let mday = ((packed >> 24) & 0xFF) as u32;
    let mon = ((packed >> 32) & 0xFF) as u32;
    let year = 2000 + ((packed >> 40) & 0xFF) as u32;
    let mut n = 0usize;
    /// Write `v` as exactly `digits` decimal digits at `buf[n..]`,
    /// most-significant first.
    fn put(buf: &mut [u8; 24], n: &mut usize, v: u32, digits: usize) {
        for i in 0..digits {
            let p = 10u32.pow((digits - 1 - i) as u32);
            buf[*n + i] = b'0' + (v / p % 10) as u8;
        }
        *n += digits;
    }
    put(buf, &mut n, year, 4);
    buf[n] = b'-';
    n += 1;
    put(buf, &mut n, mon, 2);
    buf[n] = b'-';
    n += 1;
    put(buf, &mut n, mday, 2);
    buf[n] = b' ';
    n += 1;
    put(buf, &mut n, hour, 2);
    buf[n] = b':';
    n += 1;
    put(buf, &mut n, min, 2);
    buf[n] = b':';
    n += 1;
    put(buf, &mut n, sec, 2);
    n
}

/// Format a `net.get_ip` reading (kernel IP as u32 little-endian, 0 = not
/// bound) as "IP a.b.c.d" or "no network".  Returns the byte count.
pub fn fmt_net(buf: &mut [u8; 24], ip: u32) -> usize {
    if ip == 0 {
        let msg = b"no network";
        buf[..msg.len()].copy_from_slice(msg);
        return msg.len();
    }
    buf[..3].copy_from_slice(b"IP ");
    let mut n = 3;
    for i in 0..4 {
        if i > 0 {
            buf[n] = b'.';
            n += 1;
        }
        let v = (ip >> (i * 8)) & 0xFF;
        // Octets are 0..=255: one to three digits.
        if v >= 100 {
            buf[n] = b'0' + (v / 100) as u8;
            buf[n + 1] = b'0' + ((v / 10) % 10) as u8;
            buf[n + 2] = b'0' + (v % 10) as u8;
            n += 3;
        } else if v >= 10 {
            buf[n] = b'0' + (v / 10) as u8;
            buf[n + 1] = b'0' + (v % 10) as u8;
            n += 2;
        } else {
            buf[n] = b'0' + v as u8;
            n += 1;
        }
    }
    n
}

/// A power action awaiting execution (the Apple menu's confirm alerts record
/// one; `lib.rs` runs it via `sys.shutdown` / `sys.reboot`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PowerAction {
    Shutdown,
    Restart,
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

    /// Bounding box of every rect in the set — the region a partial present has
    /// to cover.  Empty set → zero rect.
    pub fn bounding_box(&self) -> Rect {
        if self.len == 0 {
            return Rect::new(0, 0, 0, 0);
        }
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for i in 0..self.len {
            let r = self.rects[i];
            x0 = x0.min(r.x);
            y0 = y0.min(r.y);
            x1 = x1.max(r.right());
            y1 = y1.max(r.bottom());
        }
        Rect::new(x0, y0, x1 - x0, y1 - y0)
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
    /// `wm` with no arguments (E6 epic): the desktop alone — icons, menu bar,
    /// no windows.  The WM-epic demo window is gone; apps arrive by icon click.
    Desktop,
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
    /// E9 sprint 4: name-keyed spawn intent (Files-window rows, where an icon
    /// index names nothing) — path-qualified, `.wasm` already stripped; zero
    /// length = none.  `lib.rs` checks it before [`Self::pending_spawn`].
    pub pending_spawn_name: [u8; 32],
    pub pending_name_len: u8,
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
    // ── DE epic (Sprint 5): task manager ──────────────────────────────────────
    /// The task-list rows, selection and poll bookkeeping (fed by
    /// [`WmState::sync_tasks`]); only meaningful while a [`WindowKind::System`]
    /// window is open.
    pub tasks: TaskManagerView,
    /// Pool handle awaiting a `ConfirmKill` alert's OK, or [`NO_HANDLE`].  The
    /// alert's OK turns it into [`WmState::pending_kill`] for `lib.rs` to
    /// execute; Cancel (or any other alert) drops it.
    pub kill_confirm: u32,
    // ── E6 epic: settings window + power intents ───────────────────────────────
    /// The settings values — **persist while the window is closed too** (the
    /// desktop pattern and theme outlive the window that edits them).  The
    /// kernel-side ones (`mouse_speed`, `repeat_ms`, `volume`) are diff-applied
    /// to the host fns by `lib.rs` each frame.
    pub settings: SettingsView,
    /// E6 (6.3): the file-manager window's list, filled on open.
    pub files: FilesView,
    /// Power action awaiting execution: a `ConfirmShutdown`/`ConfirmRestart`
    /// alert's OK records one; `lib.rs` runs it via `sys.shutdown`/`sys.reboot`.
    pub pending_power: Option<PowerAction>,
    /// Icon-rescan intent (File ▸ Refresh Icons, E6 plan 6.14): `lib.rs`
    /// clears the grid and re-runs `discover_icons` when this is set.
    pub icon_refresh: bool,
    /// E6 (6.3): set by `open_files`; `lib.rs` re-reads `fs_list` into
    /// [`WmState::files`] and clears it (same intent pattern as
    /// [`WmState::icon_refresh`]).
    pub files_refresh: bool,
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
            pending_spawn_name: [0; 32],
            pending_name_len: 0,
            pending_kill: NO_ICON,
            console: [ConsoleView::new(); MAX_WINDOWS],
            gui: [GuiView::new(); MAX_WINDOWS],
            focus_idx: FOCUS_NONE,
            tasks: TaskManagerView::new(),
            kill_confirm: NO_HANDLE,
            settings: SettingsView::new(),
            files: FilesView::new(),
            pending_power: None,
            icon_refresh: false,
            files_refresh: false,
        }
    }

    /// Take the recorded power intent (executed by `lib.rs`), leaving `None`.
    pub fn take_power(&mut self) -> Option<PowerAction> {
        self.pending_power.take()
    }

    /// Take the recorded icon-rescan intent (executed by `lib.rs`).
    pub fn take_icon_refresh(&mut self) -> bool {
        core::mem::replace(&mut self.icon_refresh, false)
    }

    /// Take the file-list refresh intent (E6 6.3), clearing it.
    pub fn take_files_refresh(&mut self) -> bool {
        core::mem::replace(&mut self.files_refresh, false)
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
                // DE epic (Sprint 5): the window-binding column just changed.
                self.tasks.request_poll();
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
            // DE epic (Sprint 5): a closed window may have been the binding for
            // a listed task, so the manager re-reads the list next frame.
            self.tasks.request_poll();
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
    /// * a **system window** ([`WindowKind::System`] / [`WindowKind::Settings`]
    ///   — the task manager and the settings window) is WM-owned and has no
    ///   task, so its keys stay with the shell even while it is frontmost and
    ///   focused;
    /// * a window whose **bound task has exited** is a banner, not a target —
    ///   the kernel has no queue for a dead slot, and the task manager makes it
    ///   easy to land on one by clicking an exited row;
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
        if idx < MAX_WINDOWS {
            if let Some(win) = self.windows[idx] {
                // DE epic (Sprint 5) / E6: a system window (the task manager,
                // the settings window) is WM-owned — it has no task, so its keys
                // stay with the shell rather than being routed to a handle that
                // does not exist.
                if matches!(win.kind, WindowKind::System | WindowKind::Settings) {
                    return None;
                }
                // DE epic (Sprint 5): a window whose bound task has exited is
                // a banner, not an input target — the kernel has no queue for a
                // dead slot (`input_focus` would reject it), and the task
                // manager makes it easy to land on one by clicking an exited
                // row.  An *unbound* window (taskless demo/cascade) is still a
                // target: it simply has nothing to deliver to.
                let dead = win.task.is_some()
                    && (self.console[idx].exited || self.gui[idx].exited);
                if dead {
                    return None;
                }
                return Some(idx);
            }
        }
        None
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
            // DE epic (Sprint 5): the task just became an exited row.
            self.tasks.request_poll();
        }
    }

    // ── DE epic (Sprint 5): task manager ──────────────────────────────────────

    /// The slot of the open task-manager window, if any.  There is at most one
    /// ([`WmState::open_task_manager`] is idempotent), so the first hit wins.
    pub fn task_manager_slot(&self) -> Option<usize> {
        self.windows
            .iter()
            .position(|w| w.map_or(false, |w| w.kind == WindowKind::System))
    }

    /// The content rect of the open task-manager window — the input to every
    /// [`tm_*`] geometry helper — or `None` while it is closed.
    pub fn tm_content(&self) -> Option<Rect> {
        self.task_manager_slot()
            .map(|i| self.windows[i].unwrap().content())
    }

    /// Open the task manager: raise + focus the open window, else create one
    /// centred on the screen.  Idempotent — `View ▸ Task Manager` and its
    /// desktop icon both land here, and neither ever spawns a task.  Returns
    /// `None` only when the window list is full.
    pub fn open_task_manager(&mut self) -> Option<usize> {
        if let Some(i) = self.task_manager_slot() {
            self.restore(i); // E6 6.4: the Apple menu un-minimizes it
            self.raise(i);
            self.focus_window(i as u32);
            return Some(i);
        }
        let mut win = win_at(
            self.blank_window(self.z_top as u32 + 1),
            (self.screen_w - TM_W) / 2,
            (self.screen_h - TM_H) / 2,
            b"Task Manager",
        );
        win.w = TM_W;
        win.h = TM_H;
        win.kind = WindowKind::System;
        let i = self.add_window(win)?;
        self.focus_window(i as u32);
        self.tasks.request_poll();
        Some(i)
    }

    // ── E6 epic: settings window ───────────────────────────────────────────────

    /// The slot of the open settings window, if any (at most one —
    /// [`WmState::open_settings`] is idempotent).
    pub fn settings_slot(&self) -> Option<usize> {
        self.windows
            .iter()
            .position(|w| w.map_or(false, |w| w.kind == WindowKind::Settings))
    }

    /// The content rect of the open settings window — the input to every
    /// [`st_*`] geometry helper — or `None` while it is closed.
    pub fn st_content(&self) -> Option<Rect> {
        self.settings_slot()
            .map(|i| self.windows[i].unwrap().content())
    }

    /// Open the settings window: raise + focus the open window, else create one
    /// centred on the screen.  Idempotent — the Apple menu's *System Settings*
    /// row lands here, and it never spawns a task.
    pub fn open_settings(&mut self) -> Option<usize> {
        if let Some(i) = self.settings_slot() {
            self.restore(i); // E6 6.4: the Apple menu un-minimizes it
            self.raise(i);
            self.focus_window(i as u32);
            return Some(i);
        }
        let mut win = win_at(
            self.blank_window(self.z_top as u32 + 1),
            (self.screen_w - ST_W) / 2,
            (self.screen_h - ST_H) / 2,
            b"System Settings",
        );
        win.w = ST_W;
        win.h = ST_H;
        win.kind = WindowKind::Settings;
        let i = self.add_window(win)?;
        self.focus_window(i as u32);
        Some(i)
    }

    /// The slot of the open file-manager window, if any (at most one).
    pub fn files_slot(&self) -> Option<usize> {
        self.windows
            .iter()
            .position(|w| w.map_or(false, |w| w.kind == WindowKind::Files))
    }

    /// The content rect of the open file-manager window (E6 6.3) — the input
    /// to the `fl_*` geometry helpers — or `None` while it is closed.
    pub fn files_content(&self) -> Option<Rect> {
        self.files_slot().map(|i| self.windows[i].unwrap().content())
    }

    /// Open the file manager: raise + focus the open window, else create one
    /// centred on the screen.  Idempotent, like the other system windows.
    /// Records the refresh intent so `lib.rs` re-reads `fs_list` (both paths —
    /// a re-open may see files added since).  Returns `None` only when the
    /// window list is full.
    pub fn open_files(&mut self) -> Option<usize> {
        if let Some(i) = self.files_slot() {
            self.raise(i);
            self.focus_window(i as u32);
            self.files_refresh = true;
            return Some(i);
        }
        let mut win = win_at(
            self.blank_window(self.z_top as u32 + 1),
            (self.screen_w - FL_W) / 2,
            (self.screen_h - FL_H) / 2,
            b"Files",
        );
        win.w = FL_W;
        win.h = FL_H;
        win.kind = WindowKind::Files;
        let i = self.add_window(win)?;
        self.focus_window(i as u32);
        self.files_refresh = true;
        Some(i)
    }

    /// Row index under `(x, y)` in the open file-manager's list, bounded by
    /// `n_rows` (mirrors [`WmState::tm_row_at`]).
    pub fn files_row_at(&self, x: i32, y: i32) -> Option<u32> {
        let content = self.files_content()?;
        let i = fl_row_index(content, x, y)?;
        if i < self.files.n_rows {
            Some(i)
        } else {
            None
        }
    }

    /// A settings row's control was pressed.  `x, y` are the press point; the
    /// row is recovered from `y` and the button from its rect (the hit region
    /// carries no index).  A changed value damages its row — except the
    /// desktop-wide rows (pattern, theme), which damage the whole screen.
    fn st_press(&mut self, x: i32, y: i32) {
        let Some(c) = self.st_content() else {
            return;
        };
        let Some(row) = st_row_index(c, y) else {
            return;
        };
        let dir = if st_plus_btn(c, row).contains(x, y) {
            1
        } else if st_minus_btn(c, row).contains(x, y) {
            -1
        } else if row == ST_PATTERN && st_toggle_btn(c, row).contains(x, y) {
            1 // the toggle flips regardless of which side was hit
        } else {
            return;
        };
        if !self.settings.step(row, dir) {
            return;
        }
        if matches!(row, ST_PATTERN | ST_THEME) {
            // Desktop-wide: the whole screen behind the window changes.
            self.dirty.add(Rect::new(0, 0, self.screen_w, self.screen_h));
        } else {
            self.dirty.add(st_row_rect(c, row).unwrap_or(c));
        }
    }

    /// Feed a fresh `env.task_list` snapshot (live tasks, kernel order) into the
    /// rows and damage what changed.
    ///
    /// Re-polls only when due — [`TaskManagerView::poll_due`]: an event asked
    /// for it, or [`TM_POLL_MS`] elapsed.  `now_ms` is `env.uptime_ms`, passed
    /// in so the throttle is deterministic under test.
    ///
    /// Damage is **per row**, except where a rect would be cheaper: a row whose
    /// identity changed (handle / name / state / window binding) damages its own
    /// row rect; a poll that only advanced the clock damages the uptime column
    /// strip once for every row; a change in the row *count* damages the whole
    /// list.  That keeps the common single-task change to one small rect while
    /// never exceeding [`MAX_DIRTY`] (drops past capacity would leave a stale
    /// row on screen).
    ///
    /// Exited tasks are appended as [`TS_EXITED`] rows: the kernel drops a dead
    /// task from `task_list` entirely, but its window stays open showing the
    /// banner, so the manager derives the row from the window it still has.
    pub fn sync_tasks(&mut self, live: &[TaskRow], now_ms: u32) {
        if !self.tasks.poll_due(now_ms) {
            return;
        }
        let content = match self.tm_content() {
            Some(c) => c,
            None => return, // closed: nothing to show, and no reason to consume the poll
        };
        self.tasks.mark_poll(now_ms);

        // ── Build the new table ───────────────────────────────────────────────
        let mut rows = [EMPTY_ROW; TM_MAX_ROWS];
        let mut n = 0usize;
        for r in live.iter() {
            if n >= TM_MAX_ROWS {
                break;
            }
            let mut row = *r;
            // Window binding: the slot whose window is bound to this handle.
            row.win = self
                .windows
                .iter()
                .position(|w| w.map_or(false, |w| w.task == Some(row.handle)))
                .map_or(FOCUS_NONE, |i| i as u32);
            rows[n] = row;
            n += 1;
        }
        // Exited-but-windowed tasks (see the doc comment).
        for i in 0..MAX_WINDOWS {
            if n >= TM_MAX_ROWS {
                break;
            }
            let handle = match self.windows[i].and_then(|w| w.task) {
                Some(h) => h,
                None => continue,
            };
            if live.iter().any(|r| r.handle == handle) {
                continue; // still listed — not exited
            }
            if !(self.console[i].exited || self.gui[i].exited) {
                continue; // the WM has not noticed it is gone yet
            }
            let win = self.windows[i].unwrap();
            let mut row = TaskRow::new(handle, win.title(), TS_EXITED, 0);
            row.win = i as u32;
            rows[n] = row;
            n += 1;
        }

        // ── Diff against the previous table, damage what changed ──────────────
        let prev = self.tasks;
        let count_changed = n != prev.n_rows as usize;
        let mut rows_changed = 0usize;
        let mut uptime_changed = false;
        for i in 0..n {
            if i < prev.n_rows as usize && prev.rows[i] == rows[i] {
                continue; // identical — no damage
            }
            // A row is "the same shape" when only its clock moved; anything else
            // (new handle, name, state or window binding) repaints the whole row.
            let same_shape = i < prev.n_rows as usize
                && prev.rows[i].handle == rows[i].handle
                && prev.rows[i].name_len == rows[i].name_len
                && prev.rows[i].state == rows[i].state
                && prev.rows[i].win == rows[i].win;
            if same_shape {
                uptime_changed = true;
            } else {
                rows_changed += 1;
                // Skipped when the count changed: the whole-list rect below
                // covers every row, and per-row adds could overflow the set.
                if !count_changed {
                    if let Some(r) = tm_row_rect(content, i as u32) {
                        self.dirty.add(r);
                    }
                }
            }
        }
        if count_changed {
            // Rows appeared, disappeared or shifted: one rect for the whole list
            // (cheaper than per-row damage, and it cannot overflow the set).
            self.dirty.add(tm_list_rect(content));
        } else if rows_changed == 0 && uptime_changed {
            // Only the clock moved: one strip rect covers every row's uptime.
            self.dirty.add(tm_uptime_rect(content, n as u32));
        }

        self.tasks.rows = rows;
        self.tasks.n_rows = n as u32;
        // A vanished selection (killed task, reused slot) deselects; the count
        // change above already damaged the list it lived in.
        if self.tasks.selected >= n as u32 {
            self.tasks.selected = TM_NO_ROW;
        }
    }

    /// Row index under `(x, y)` inside the open manager's list area, or `None`
    /// (also `None` for an empty slot below the last row, and while closed).
    pub fn tm_row_at(&self, x: i32, y: i32) -> Option<u32> {
        let content = self.tm_content()?;
        let i = tm_row_index(content, x, y)?;
        if i < self.tasks.n_rows {
            Some(i)
        } else {
            None
        }
    }

    /// Select a row (the Kill button's target), damaging the old and new row so
    /// the highlight moves cleanly.  No-op when already selected or closed.
    pub fn tm_select(&mut self, row: u32) {
        if row >= TM_MAX_ROWS as u32 || row == self.tasks.selected {
            return;
        }
        let content = match self.tm_content() {
            Some(c) => c,
            None => return,
        };
        if let Some(r) = tm_row_rect(content, self.tasks.selected) {
            self.dirty.add(r);
        }
        self.tasks.selected = row;
        if let Some(r) = tm_row_rect(content, row) {
            self.dirty.add(r);
        }
        // The selection decides whether Kill applies, so re-read the list.
        self.tasks.request_poll();
    }

    /// The handle the **Kill** button would terminate: the selected row's task,
    /// when the kernel still has it.  `None` when nothing is selected, the list
    /// is empty, or the selection is an exited task.
    pub fn tm_kill_target(&self) -> Option<u32> {
        self.tasks.kill_target()
    }

    /// True when the **Kill** button has a target (drawn inverted vs grey).
    pub fn tm_kill_enabled(&self) -> bool {
        self.tm_kill_target().is_some()
    }

    /// **Refresh**: ask for an immediate re-poll of `task_list` and repaint the
    /// whole list now, so a click always has a visible effect even when the
    /// previous poll was moments ago.
    pub fn tm_refresh(&mut self) {
        self.tasks.request_poll();
        if let Some(content) = self.tm_content() {
            self.dirty.add(tm_list_rect(content));
        }
    }

    /// Ask to terminate the task at `handle`: open the confirm alert and
    /// remember the handle.  The alert's OK button turns it into
    /// [`WmState::pending_kill`] (executed by `lib.rs` via `task_kill`);
    /// Cancel drops it.  Opening any other alert drops it too.
    pub fn ask_kill(&mut self, handle: u32) {
        self.open_alert(AlertKind::ConfirmKill);
        self.kill_confirm = handle;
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
                if win.minimized {
                    continue; // E6 6.4: off-screen windows are never painted
                }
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

    /// Append a **WM-owned utility** icon (DE epic, Sprint 5) — the task
    /// manager's.  Same grid-slot rules as [`WmState::add_icon`]; clicking it
    /// opens the WM's own system window instead of recording a spawn intent, so
    /// its name is never passed to `task_spawn`.  Returns false (and adds
    /// nothing) when an app already owns the name, so a `taskmgr.wasm` on disk
    /// can never be shadowed by the WM's own icon.
    pub fn add_system_icon(&mut self, name: &[u8]) -> bool {
        if self.icons.iter().flatten().any(|ic| ic.name() == name) {
            return false;
        }
        let i = self.icon_count as usize;
        if i >= MAX_ICONS {
            return false;
        }
        self.icons[i] = Some(AppIcon::system_icon(name));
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

    /// Record a name-keyed spawn intent (E9 sprint 4, Files-window rows).
    pub fn set_spawn_name(&mut self, name: &[u8]) {
        let n = name.len().min(32);
        self.pending_spawn_name = [0; 32];
        self.pending_spawn_name[..n].copy_from_slice(&name[..n]);
        self.pending_name_len = n as u8;
    }

    /// Take the pending name-keyed spawn intent, clearing it (E9 sprint 4).
    /// `lib.rs` checks it before the icon intent.
    pub fn take_spawn_name(&mut self) -> Option<SpawnName> {
        if self.pending_name_len == 0 {
            return None;
        }
        let sn = SpawnName {
            buf: self.pending_spawn_name,
            len: self.pending_name_len,
        };
        self.pending_spawn_name = [0; 32];
        self.pending_name_len = 0;
        Some(sn)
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
        let mut nb = [0u8; 32];
        let nlen = match self.icons.get(icon).and_then(|o| o.as_ref()) {
            Some(ic) => {
                let n = ic.name().len().min(32);
                nb[..n].copy_from_slice(&ic.name()[..n]);
                n
            }
            None => {
                self.set_pressed_icon(NO_ICON);
                return;
            }
        };
        self.finish_spawn(&nb[..nlen], result);
    }

    /// E9 sprint 4: the name-keyed half of [`Self::complete_spawn`] — the same
    /// window cascade, the name from the spawn intent instead of an icon slot.
    pub fn complete_spawn_name(&mut self, name: &[u8], result: i32) {
        self.finish_spawn(name, result);
    }

    fn finish_spawn(&mut self, name: &[u8], result: i32) {
        self.set_pressed_icon(NO_ICON);
        if result >= 0 {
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
        // E6 6.4: a minimized window's docked title bar paints above every
        // window, so it wins the hit too — before the z-ordered pass.
        for (i, w) in self.windows.iter().enumerate() {
            if w.map_or(false, |w| w.minimized) {
                if let Some(r) = self.dock_rect(i) {
                    if r.contains(x, y) {
                        return Some((i, HitRegion::DockBar));
                    }
                }
            }
        }
        let mut best: Option<(usize, HitRegion, i32)> = None;
        for (i, w) in self.windows.iter().enumerate() {
            if let Some(win) = w {
                if win.minimized {
                    continue; // E6 6.4: the full window is off-screen
                }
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

    /// The cursor shape at `(x, y)` (E2 epic, Sprint 4, item 2.6).
    ///
    /// Pure, and driven by the *same* hit-testing the press path uses —
    /// [`WmState::hit`] plus [`Window::resize_mask`] — so the shape a press
    /// would act on is the shape the user sees.  Inside a window's resize
    /// zone: NS on the top/bottom edges, EW on left/right, diagonal on
    /// corners (both edge bits set).  Over a console window's content (a
    /// task-bound, non-GUI window) an I-beam; arrow everywhere else.
    pub fn cursor_shape_at(&self, x: i32, y: i32) -> CursorShape {
        let (idx, region) = match self.hit(x, y) {
            Some(v) => v,
            None => return CursorShape::Arrow,
        };
        match region {
            HitRegion::Resize => {
                let m = match self.windows[idx].as_ref() {
                    Some(w) => w.resize_mask(x, y),
                    None    => 0,
                };
                let horiz = m & (EDGE_LEFT | EDGE_RIGHT);
                let vert = m & (EDGE_TOP | EDGE_BOTTOM);
                if horiz != 0 && vert != 0 {
                    CursorShape::ResizeDiag
                } else if vert != 0 {
                    CursorShape::ResizeNS
                } else {
                    CursorShape::ResizeEW
                }
            }
            HitRegion::Content => {
                let console = match self.windows[idx].as_ref() {
                    Some(w) => w.task.is_some() && !self.gui[idx].is_gui(),
                    None    => false,
                };
                if console { CursorShape::IBeam } else { CursorShape::Arrow }
            }
            _ => CursorShape::Arrow,
        }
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
            // DE epic (Sprint 5): the task manager is a system window, not an
            // app — opening it never spawns a task.
            MenuAction::TaskManager => {
                self.open_task_manager();
            }
            // E6: the settings window is likewise WM-owned; the power rows only
            // *ask* — the alert's OK records the intent for `lib.rs`.
            MenuAction::Settings => {
                self.open_settings();
            }
            // E9: the terminal launches through the icon-spawn channel — the
            // icon exists iff `desktop.list` registered `term` and `term.wasm`
            // is on disk; `lib.rs`'s existing spawn path does the rest.  No
            // icon → fail loud, never a silent no-op.
            MenuAction::Terminal => match self
                .icons
                .iter()
                .position(|o| o.as_ref().map_or(false, |ic| ic.name() == b"term"))
            {
                Some(i) => self.pending_spawn = i as u32,
                None => self.open_alert(AlertKind::Error),
            },
            MenuAction::Shutdown => self.open_alert(AlertKind::ConfirmShutdown),
            MenuAction::Restart => self.open_alert(AlertKind::ConfirmRestart),
            // The rescan is host I/O (`fs_list`), so only the intent is pure.
            MenuAction::RefreshIcons => self.icon_refresh = true,
            MenuAction::Files => {
                self.open_files();
            }
        }
    }

    /// Open a modal alert of the given kind, centered on the screen (Sprint
    /// 5).  Only one alert exists at a time — opening a second replaces the
    /// first.  Closes any open menu: a dropdown under an alert must not
    /// survive the modal.
    ///
    /// DE epic (Sprint 5): also drops any pending kill confirmation — a replaced
    /// alert must not leave a stale handle that the *next* OK would kill.
    /// ([`WmState::ask_kill`] sets it *after* this, so its own alert survives.)
    /// E6: same for a pending power intent.
    pub fn open_alert(&mut self, kind: AlertKind) {
        self.close_menu();
        self.kill_confirm = NO_HANDLE;
        self.pending_power = None;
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
                // DE epic (Sprint 5): a ConfirmKill alert's OK turns the
                // remembered handle into a kill intent for `lib.rs` to execute
                // via `task_kill`.  Cancel (or any other alert) drops it.
                let kind = self.alert.map(|a| a.kind);
                if kind == Some(AlertKind::ConfirmKill)
                    && self.alert_result == ALERT_OK
                    && self.kill_confirm != NO_HANDLE
                {
                    self.pending_kill = self.kill_confirm;
                }
                // E6: the power alerts' OK records the intent for `lib.rs` to
                // execute via `sys.shutdown` / `sys.reboot`.
                if self.alert_result == ALERT_OK {
                    match kind {
                        Some(AlertKind::ConfirmShutdown) => {
                            self.pending_power = Some(PowerAction::Shutdown);
                        }
                        Some(AlertKind::ConfirmRestart) => {
                            self.pending_power = Some(PowerAction::Restart);
                        }
                        _ => {}
                    }
                }
                self.kill_confirm = NO_HANDLE;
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
            HitRegion::MinBox => self.minimize(idx),
            // E6 6.4: clicking a docked title bar brings the window back —
            // raised and focused, like a task-manager row click.
            HitRegion::DockBar => {
                self.restore(idx);
                self.raise(idx);
                self.focus_window(idx as u32);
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
            // DE epic (Sprint 5): the task manager's own controls.  A row click
            // selects the row *and* focuses the window bound to that task (so
            // the keys follow the selection); Kill asks before terminating;
            // Refresh re-reads the list now.
            HitRegion::TmRow => {
                if let Some(i) = self.tm_row_at(x, y) {
                    self.tm_select(i);
                    let handle = self.tasks.rows[i as usize].handle;
                    if let Some(w) = self.windows.iter().position(|w| {
                        w.map_or(false, |w| w.task == Some(handle) && w.kind == WindowKind::User)
                    }) {
                        self.restore(w); // E6 6.4: a minimized window comes back
                        self.raise(w);
                        self.focus_window(w as u32);
                    }
                }
            }
            HitRegion::TmKill => {
                if let Some(h) = self.tm_kill_target() {
                    self.ask_kill(h);
                }
            }
            HitRegion::TmRefresh => self.tm_refresh(),
            // E6 (6.3) row clicks, E9 sprint 4 folder navigation: `..` goes up,
            // a derived dir row enters it (cwd + refresh intent), and an app row
            // records the *name-keyed* spawn intent — the icon index can't name
            // a path-qualified row anymore, since icons are manifest-limited.
            // Data rows stay inert.
            HitRegion::FileRow => {
                if let Some(i) = self.files_row_at(x, y) {
                    let row = self.files.rows[i as usize];
                    let nm = row.name();
                    if nm == b".." {
                        self.files.go_up();
                        self.files_refresh = true;
                    } else if row.is_dir {
                        let (full, n) = join_path(self.files.cwd(), nm);
                        self.files.set_cwd(&full[..n]);
                        self.files_refresh = true;
                    } else if row.is_app {
                        let (full, n) = join_path(self.files.cwd(), nm);
                        let full = &full[..n];
                        let base = full.strip_suffix(b".wasm").unwrap_or(full);
                        self.set_spawn_name(base);
                    }
                }
            }
            // E6: the settings window's row controls (−/+ or the pattern toggle).
            HitRegion::StControl => self.st_press(x, y),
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

    /// Minimize a window (minimize-box press, E6 item 6.4): it collapses to
    /// its title bar, docked at the bottom of the screen — the full window is
    /// neither hittable nor painted ([`WmState::hit`] / [`WmState::paint_order`])
    /// — but its task keeps running.  Focus drops with it, like task death.
    pub fn minimize(&mut self, idx: usize) {
        let win = match self.windows[idx].as_mut() {
            Some(w) => w,
            None => return,
        };
        if win.minimized {
            return;
        }
        win.minimized = true;
        let r = win.rect();
        if self.focus_idx == idx as u32 {
            self.focus_window(FOCUS_NONE);
        }
        self.dirty.add(r);
        // The dock strip grew: the new bar's row (and everything it covered).
        self.dirty.add(self.dock_strip(self.minimized_count()));
    }

    /// Un-minimize (task-manager row click, or the Apple-menu open path for a
    /// system window).  No-op when the window is not minimized; stacking and
    /// focus are the caller's job — both open paths `raise` + `focus_window`
    /// right after.
    pub fn restore(&mut self, idx: usize) {
        if !self.windows[idx].map_or(false, |w| w.minimized) {
            return;
        }
        // The dock strip shrinks: damage what the bar's row covered before it
        // goes (the strip at the pre-restore count).  Computed before the
        // mutable borrow below, which outlives it.
        let strip = self.dock_strip(self.minimized_count());
        if let Some(w) = self.windows[idx].as_mut() {
            w.minimized = false;
        }
        if let Some(w) = self.windows[idx] {
            let r = w.rect();
            self.dirty.add(r);
        }
        self.dirty.add(strip);
    }

    /// The number of minimized windows — the dock's row count.
    pub fn minimized_count(&self) -> usize {
        self.windows.iter().filter(|w| w.map_or(false, |w| w.minimized)).count()
    }

    /// The docked title-bar strip for `count` minimized windows: the bottom
    /// `count` title bars' worth of screen height, full width.
    fn dock_strip(&self, count: usize) -> Rect {
        Rect::new(
            0,
            self.screen_h - TITLEBAR_H * count as i32,
            self.screen_w,
            TITLEBAR_H * count as i32,
        )
    }

    /// A minimized window's docked title-bar rect (E6 6.4): minimized windows
    /// stack at the bottom of the screen in slot order — row 0 (lowest slot)
    /// sits at the very bottom, later slots above it.  `None` when the window
    /// is not minimized.
    pub fn dock_rect(&self, idx: usize) -> Option<Rect> {
        let win = match self.windows.get(idx).and_then(|w| w.as_ref()) {
            Some(w) => *w, // Window is Copy
            None => return None,
        };
        if !win.minimized {
            return None;
        }
        let mut row = 0;
        for (i, w) in self.windows.iter().enumerate() {
            if i < idx && w.map_or(false, |w| w.minimized) {
                row += 1;
            }
        }
        Some(Rect::new(
            0,
            self.screen_h - TITLEBAR_H * (row as i32 + 1),
            self.screen_w,
            TITLEBAR_H,
        ))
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
        // DE epic (Sprint 5): a WM-owned utility icon opens the WM's own window
        // instead of recording an intent — there is no task to spawn.
        if self.pressed_icon != NO_ICON {
            let on_icon = self
                .icon_rect(self.pressed_icon as usize)
                .map_or(false, |r| r.contains(self.cursor.x, self.cursor.y));
            if on_icon {
                // DE epic (Sprint 5): a WM-owned utility icon (the task manager)
                // opens the WM's own system window.  There is no task behind it,
                // so no spawn intent is recorded and `lib.rs` never sees it —
                // the decision stays in the core, where it is testable.
                let system = self
                    .icons
                    .get(self.pressed_icon as usize)
                    .and_then(|o| o.as_ref())
                    .map_or(false, |ic| ic.system);
                if system {
                    self.open_task_manager();
                } else {
                    self.pending_spawn = self.pressed_icon;
                }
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
        match mode {
            // E6 epic: bare `wm` is the desktop alone — no demo window.
            Layout::Desktop => {}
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
            minimized: false,
            saved: Rect::new(0, 0, 0, 0),
            task: None,
            kind: WindowKind::User,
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