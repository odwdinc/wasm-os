//! WM — a System 1.0-style window manager (WM epic).
//!
//! A userland WASM task that exclusively owns the screen ("GUI mode"): it
//! draws a desktop, a menu-bar strip, overlapping windows with System-1 title
//! bars (drag, raise, close, edge/corner resize, zoom), and a cursor arrow
//! that follows the PS/2 mouse.  Pure state lives in `core.rs` (host-testable);
//! chrome in `draw.rs`; this file is host-I/O, the main loop, and the
//! `wm selftest` golden-pixel run.
#![no_std]
// A few constants/regions stay ahead of the renderer (Sprint 4+ menus) —
// intentionally unused for now.
#![allow(dead_code)]

// `core.rs` is aliased to `wm_core` so the module name doesn't collide with
// the `core` crate (needed here for the panic handler and wasm intrinsics).
#[path = "core.rs"]
mod wm_core;
mod draw;

use wm_core::{
    Cursor, CursorShape, Layout, MAX_WINDOWS, MENUBAR_H, MENU_NONE, NO_DRAG, Rect, WmState,
    BTN_LEFT, CURSOR_H, CURSOR_SCALE, EDGE_RIGHT, FOCUS_NONE,
};
use wm_core::{dropdown_rect, menu_items};
// DE epic (Sprint 1) — desktop icons + launch/kill.
use wm_core::{icon_cell, tile_color, ICON_CELL_W, ICON_TILE, NO_ICON};

// ── Host function imports ──────────────────────────────────────────────────────
extern "C" {
    fn gui_acquire() -> i32;
    fn mouse_state() -> i64;
    fn fb_dims() -> i64;
    // Present the frame: a no-op single-buffered, a one-shot back->front copy
    // while the kernel double buffers the display for the GUI owner.
    fn fb_present();
    // Present only a rect — the damage path's cheap partial present (a full
    // frame copy per damage outweighs the redraw itself).
    fn fb_present_area(x: i32, y: i32, w: i32, h: i32);
    fn fb_rect(x: i32, y: i32, w: i32, h: i32, rgb: i32);
    fn fb_text(x: i32, y: i32, ptr: i32, len: i32, fg: i32, bg: i32, scale: i32);
    fn fb_pixel(x: i32, y: i32) -> i32;
    fn sleep_ms(ms: i32);
    fn uptime_ms() -> i32;
    fn args_get(ptr: i32, cap: i32) -> i32;
    fn print(ptr: i32, len: i32);
    fn print_int(x: i32);
    // DE epic (Sprint 1): disk enumeration + task lifecycle from a task.
    fn fs_list(dst: i32, cap: i32) -> i32;
    // E9: read a file (the desktop registration manifest) — bytes read, -1
    // on a bad name or a missing file.
    fn fs_read(name_ptr: i32, name_len: i32, buf_ptr: i32, cap: i32) -> i32;
    fn task_self() -> i32;
    fn task_spawn(name_ptr: i32, name_len: i32, args_ptr: i32, argc: i32, flags: i32) -> i32;
    fn task_kill(handle: i32) -> i32;
    // DE epic (Sprint 2): console windows + keyboard focus routing.
    fn task_list(dst: i32, cap: i32) -> i32;
    fn console_read(handle: i32, dst: i32, cap: i32, clear: i32) -> i32;
    fn task_exit_code(handle: i32) -> i32;
    // DE epic (Sprint 3): GUI window surfaces.
    fn win_attach(handle: i32, w: i32, h: i32) -> i32;
    fn win_blit(surf: i32, dx: i32, dy: i32, dw: i32, dh: i32) -> i32;
    fn win_version(surf: i32) -> i32;
    /// E4 epic (Sprint 4): enumerate windowed tasks — 16-byte records
    /// `handle u32 | surf u32 | native_w u16 | native_h u16`.  This is how the
    /// WM learns an app declared its own window, instead of matching app names
    /// against a hardcoded table.  Returns the record count.
    fn win_list(dst: i32, cap: i32) -> i32;
    // DE epic (Sprint 4): route keys to the focused task + push mouse events.
    fn input_focus(handle: i32) -> i32;
    fn input_push(handle: i32, kind: i32, a: i32, b: i32) -> i32;
    // E6 epic: desktop dither pattern — a 2×2 checkerboard fill of fg/bg.
    fn fb_pattern(x: i32, y: i32, w: i32, h: i32, fg: i32, bg: i32);
}

// E6 epic: the system control plane (power, cursor speed, key repeat, clock).
// `reboot`/`shutdown` never return — the kernel halts or resets the machine.
#[link(wasm_import_module = "sys")]
extern "C" {
    fn reboot();
    fn shutdown();
    /// Set (pct < 0: read) the cursor speed percent; returns the applied value.
    fn mouse_speed(pct: i32) -> i32;
    /// Set (ms < 0: read) the key-repeat interval; returns the applied value.
    fn key_repeat(ms: i32) -> i32;
    /// Packed wall-clock: see `host_sys_now` in the kernel.
    fn now() -> i64;
}

// E6 epic: speaker volume (the audio module apps already use).
#[link(wasm_import_module = "audio")]
extern "C" {
    fn volume(pct: i32) -> i32;
}

// E6 epic: the network display row (kernel IP, 0 = none).
#[link(wasm_import_module = "net")]
extern "C" {
    fn get_ip() -> i32;
}

// ── Colors & layout ────────────────────────────────────────────────────────────

/// Desktop fill — solid 50% gray (milestone-1 desktop; 2×2 dither is a
/// stretch item for a later `fb_pattern`).
const DESKTOP_GRAY: u32 = 0x55_55_55;
/// Menu-bar strip background — dark, per the plan.
const MENUBAR_BG: u32 = 0x00_00_00;
/// Menu-bar text / apple glyph — white on the dark strip.
const MENUBAR_FG: u32 = 0xFF_FF_FF;
/// Cursor arrow color (white reads on both the gray desktop and the dark bar).
const CURSOR_COLOR: u32 = 0xFF_FF_FF;
/// Cursor border color (E2 Sprint 4 follow-up): a one-pixel black outline
/// drawn under the fill, so the pointer stays legible on *white* window
/// content too — a white shape alone vanished there.
const CURSOR_OUTLINE: u32 = 0x00_00_00;
/// Menu-text scale (16 px glyphs, readable at 720p in a 24 px bar).
const MENU_SCALE: i32 = 2;

// DE epic (Sprint 1) — desktop icon rendering.
/// Monogram glyph colour (white reads on every dark tile swatch).
const MONO_FG: u32 = 0xFF_FF_FF;
/// Icon name-label colour — white on the gray desktop.
const ICON_LABEL_FG: u32 = 0xFF_FF_FF;
/// Monogram scale: 5×7 font × 6 = 30×42 px glyph centred on the 48 px tile.
const MONO_SCALE: i32 = 6;
/// Max characters of an icon name the label may show (cell width / 8 px).
/// Longer basenames are truncated for display; the spawn name stays whole.
const ICON_LABEL_MAX: usize = (ICON_CELL_W / 8) as usize;

/// Apple-menu glyph placeholder — an 8×8 blob (Sprint 4 replaces it with a
/// real, working menu).
const APPLE_GLYPH: [u8; 8] = [
    0x1C, 0x3E, 0x7F, 0xFF, 0xFF, 0x7F, 0x3E, 0x1C,
];

// DE epic (Sprint 1) — embedded 5×7 monogram font (A–Z, 0–9, '?').  The
// kernel's `fb_text` clamps scale to 2, so a prominent app-icon initial can't
// come from it; this is the plan's "same trick as CURSOR_ARROW": raw pixel
// rows drawn as `fb_rect` blocks.  Each glyph is 7 rows, bit 4 = leftmost of
// the 5 columns.  Index: 0–25 = A–Z, 26–35 = 0–9, 36 = '?'.
const FONT5X7: [[u8; 7]; 37] = [
    // A    B    C    D    E    F    G    H    I    J    K    L    M    N
    [0x0E,0x11,0x11,0x1F,0x11,0x11,0x11], // A
    [0x1E,0x11,0x11,0x1E,0x11,0x11,0x1E], // B
    [0x0E,0x11,0x10,0x10,0x10,0x11,0x0E], // C
    [0x1E,0x11,0x11,0x11,0x11,0x11,0x1E], // D
    [0x1F,0x10,0x10,0x1E,0x10,0x10,0x1F], // E
    [0x1F,0x10,0x10,0x1E,0x10,0x10,0x10], // F
    [0x0E,0x11,0x10,0x17,0x11,0x11,0x0E], // G
    [0x11,0x11,0x11,0x1F,0x11,0x11,0x11], // H
    [0x0E,0x04,0x04,0x04,0x04,0x04,0x0E], // I
    [0x07,0x02,0x02,0x02,0x02,0x12,0x0C], // J
    [0x11,0x12,0x14,0x18,0x14,0x12,0x11], // K
    [0x10,0x10,0x10,0x10,0x10,0x10,0x1F], // L
    [0x11,0x1B,0x15,0x15,0x11,0x11,0x11], // M
    [0x11,0x19,0x15,0x13,0x11,0x11,0x11], // N
    // O    P    Q    R    S    T    U    V    W    X    Y    Z
    [0x0E,0x11,0x11,0x11,0x11,0x11,0x0E], // O
    [0x1E,0x11,0x11,0x1E,0x10,0x10,0x10], // P
    [0x0E,0x11,0x11,0x11,0x15,0x12,0x0D], // Q
    [0x1E,0x11,0x11,0x1E,0x14,0x12,0x11], // R
    [0x0F,0x10,0x08,0x0E,0x01,0x11,0x0E], // S
    [0x1F,0x04,0x04,0x04,0x04,0x04,0x04], // T
    [0x11,0x11,0x11,0x11,0x11,0x11,0x0E], // U
    [0x11,0x11,0x11,0x11,0x11,0x0A,0x04], // V
    [0x11,0x11,0x11,0x15,0x15,0x1B,0x11], // W
    [0x11,0x0A,0x04,0x04,0x0A,0x11,0x11], // X
    [0x11,0x11,0x0A,0x04,0x04,0x04,0x04], // Y
    [0x1F,0x01,0x02,0x04,0x08,0x10,0x1F], // Z
    // 0    1    2    3    4    5    6    7    8    9
    [0x0E,0x11,0x13,0x15,0x19,0x11,0x0E], // 0
    [0x04,0x0C,0x04,0x04,0x04,0x04,0x0E], // 1
    [0x0E,0x11,0x01,0x02,0x04,0x08,0x1F], // 2
    [0x1F,0x02,0x04,0x02,0x01,0x11,0x0E], // 3
    [0x02,0x06,0x0A,0x12,0x1F,0x02,0x02], // 4
    [0x1F,0x10,0x1E,0x01,0x01,0x11,0x0E], // 5
    [0x06,0x08,0x10,0x1E,0x11,0x11,0x0E], // 6
    [0x1F,0x01,0x02,0x04,0x08,0x08,0x08], // 7
    [0x0E,0x11,0x11,0x0E,0x11,0x11,0x0E], // 8
    [0x0E,0x11,0x11,0x0F,0x01,0x02,0x0C], // 9
    [0x0E,0x11,0x01,0x02,0x04,0x00,0x04], // ?
];

/// The 5×7 glyph for a monogram byte (A–Z / 0–9 / else '?').
fn glyph_for(letter: u8) -> [u8; 7] {
    match letter {
        b'A'..=b'Z' => FONT5X7[(letter - b'A') as usize],
        b'0'..=b'9' => FONT5X7[26 + (letter - b'0') as usize],
        _ => FONT5X7[36],
    }
}

/// Draw a 5×7 glyph as `scale`×`scale` blocks (bit 4 = leftmost column).
fn draw_glyph5x7(x: i32, y: i32, glyph: &[u8; 7], scale: i32, color: u32) {
    for (row, &bits) in glyph.iter().enumerate() {
        for col in 0..5 {
            if (bits >> (4 - col)) & 1 == 1 {
                unsafe {
                    fb_rect(
                        x + col as i32 * scale,
                        y + row as i32 * scale,
                        scale,
                        scale,
                        color as i32,
                    );
                }
            }
        }
    }
}

// ── Drawing ────────────────────────────────────────────────────────────────────

/// Fill a desktop-colored rect (E6: the settings' pattern row switches it to
/// the theme's 2×2 dither).  One helper so the full-screen fill and the damage
/// path's partial restore can never disagree about what "the desktop" looks
/// like.
fn fill_desktop(s: &WmState, x: i32, y: i32, w: i32, h: i32) {
    let pal = unsafe { draw::PAL };
    unsafe {
        if s.settings.pattern {
            fb_pattern(x, y, w, h, pal.dither as i32, pal.desktop as i32);
        } else {
            fb_rect(x, y, w, h, pal.desktop as i32);
        }
    }
}

/// Fill the whole screen with the desktop.
fn draw_desktop(s: &WmState) {
    fill_desktop(s, 0, 0, s.screen_w, s.screen_h);
}

/// Draw one `scale`×`scale` block per set bit of an 8-bit-wide bitmap, as
/// `fb_rect` calls (far fewer host transitions than per-pixel writes).
fn draw_bitmap(x: i32, y: i32, bitmap: &[u8], scale: i32, color: u32) {
    for (row, &bits) in bitmap.iter().enumerate() {
        for col in 0..8 {
            if (bits >> (7 - col)) & 1 == 1 {
                unsafe {
                    fb_rect(
                        x + col as i32 * scale,
                        y + row as i32 * scale,
                        scale,
                        scale,
                        color as i32,
                    );
                }
            }
        }
    }
}

/// Menu-bar strip: dark background + the items of [`wm_core::BAR_ITEMS`].
/// Labels are drawn from the same table the hit rects come from, so what is
/// drawn and what [`WmState::bar_hit`] reports cannot drift (Sprint 5 added the
/// View item this way — the old hand-placed `fb_text` calls were exactly the
/// kind of duplicate that rots).
fn draw_menubar(w: i32) {
    let pal = unsafe { draw::PAL };
    unsafe { fb_rect(0, 0, w, MENUBAR_H, pal.bar_bg as i32) };
    let ty = (MENUBAR_H - 8 * MENU_SCALE) / 2; // center 16 px text in the 24 px bar
    for item in wm_core::BAR_ITEMS.iter() {
        if item.glyph {
            // The apple bitmap is inset 8 px inside its (wider) hit rect.
            draw_bitmap(item.x + 8, ty, &APPLE_GLYPH, MENU_SCALE, pal.bar_fg);
        } else {
            let label = item.label;
            unsafe {
                fb_text(
                    item.x,
                    ty,
                    label.as_ptr() as i32,
                    label.len() as i32,
                    pal.bar_fg as i32,
                    pal.bar_bg as i32,
                    MENU_SCALE,
                );
            }
        }
    }
}

/// The cursor at the given position, drawn in the shape the core derived for
/// that position (E2 Sprint 4, item 2.6) with a one-pixel border under the
/// fill so it reads on light *and* dark backgrounds (Sprint 4 follow-up).
/// The bitmaps live in the WM core (`CURSOR_ARROW`, `CURSOR_IBAR`, …) so the
/// shapes and the border geometry stay one host-tested source.
fn draw_cursor(c: &Cursor, shape: CursorShape) {
    let bits = match shape {
        CursorShape::Arrow      => &wm_core::CURSOR_ARROW,
        CursorShape::IBeam      => &wm_core::CURSOR_IBAR,
        CursorShape::ResizeNS   => &wm_core::CURSOR_RESIZE_NS,
        CursorShape::ResizeEW   => &wm_core::CURSOR_RESIZE_EW,
        CursorShape::ResizeDiag => &wm_core::CURSOR_RESIZE_DIAG,
    };
    // Border pass: the shape dilated by one pixel (grown ring), drawn at
    // (x - scale, y - scale) so the ring lands around the fill below.
    let mut outline = [0u8; (CURSOR_H + 2) as usize];
    wm_core::dilate8_grow(bits, &mut outline);
    draw_bitmap(c.x - CURSOR_SCALE, c.y - CURSOR_SCALE, &outline, CURSOR_SCALE, CURSOR_OUTLINE);
    draw_bitmap(c.x, c.y, bits, CURSOR_SCALE, CURSOR_COLOR);
}

/// Draw one desktop icon: a coloured monogram tile (inverted to black while
/// pressed — the menu-hover pattern), the app's initial, and its name label.
/// Icons never overlap, so draw order is irrelevant.
fn draw_one_icon(s: &WmState, i: usize) {
    let ic = match s.icons[i] {
        Some(ic) => ic,
        None => return,
    };
    let cell = icon_cell(i);
    let tile_x = cell.x + (ICON_CELL_W - ICON_TILE) / 2;
    let tile_y = cell.y + 4;
    let pressed = s.pressed_icon == i as u32;
    let pal = unsafe { draw::PAL };
    let bg = if pressed { pal.hi_bg } else { ic.color };
    unsafe {
        // Tile background.
        fb_rect(tile_x, tile_y, ICON_TILE, ICON_TILE, bg as i32);
        // Monogram: the app's initial, centred on the tile, white.
        let glyph = glyph_for(ic.letter);
        let gw = 5 * MONO_SCALE;
        let gh = 7 * MONO_SCALE;
        draw_glyph5x7(
            tile_x + (ICON_TILE - gw) / 2,
            tile_y + (ICON_TILE - gh) / 2,
            &glyph,
            MONO_SCALE,
            MONO_FG,
        );
        // Name label below the tile, truncated to the cell width.
        let name = ic.name();
        let nl = name.len().min(ICON_LABEL_MAX);
        let lx = cell.x + (ICON_CELL_W - nl as i32 * 8) / 2;
        let ly = tile_y + ICON_TILE + 4;
        fb_text(
            lx,
            ly,
            name.as_ptr() as i32,
            nl as i32,
            ICON_LABEL_FG as i32,
            pal.desktop as i32,
            1,
        );
    }
}

/// Draw every desktop icon.
fn draw_icons(s: &WmState) {
    for i in 0..s.icon_count as usize {
        draw_one_icon(s, i);
    }
}

/// Disabled dropdown item text — grey on white (period fidelity).
const DISABLED_FG: u32 = 0x80_80_80;
/// Hovered row: inverted video (System-1 highlight).
const HI_FG: u32 = 0xFF_FF_FF;
const HI_BG: u32 = 0x00_00_00;

/// Open dropdown: white panel, 1 px black border, one row per item.  The
/// hovered row inverts (black bg / white text); disabled items render grey
/// and are not hover-highlighted by the caller's input path (they still
/// hover — System-1 shows the highlight — but clicking them is a no-op).
fn draw_menu(s: &WmState) {
    let menu = s.open_menu;
    if menu == MENU_NONE {
        return;
    }
    let r = dropdown_rect(menu);
    let pal = unsafe { draw::PAL };
    unsafe {
        fb_rect(r.x, r.y, r.w, r.h, pal.win_line as i32);
        fb_rect(r.x + 1, r.y + 1, r.w - 2, r.h - 2, pal.win_bg as i32);
        for (i, it) in menu_items(menu).iter().enumerate() {
            let row = match wm_core::drop_row_rect(menu, i as u32) {
                Some(r) => r,
                None => continue,
            };
            let hovered = s.hover_item == i as u32;
            let (bg, fg) = if hovered {
                (pal.hi_bg, pal.hi_fg)
            } else if it.enabled {
                (pal.win_bg, pal.win_fg)
            } else {
                (pal.win_bg, pal.disabled_fg)
            };
            if hovered {
                // Inverted row, inset by the panel border.
                fb_rect(row.x + 1, row.y, row.w - 2, row.h, pal.hi_bg as i32);
            }
            fb_text(
                row.x + wm_core::DROP_TEXT_PAD,
                row.y + (wm_core::DROP_ROW_H - 8) / 2,
                it.label.as_ptr() as i32,
                it.label.len() as i32,
                fg as i32,
                bg as i32,
                1,
            );
        }
    }
}

/// Open modal alert (Sprint 5): white panel + 1 px black border + a 2 px
/// shadow offset down-right, centered message text, and one or two buttons
/// along the bottom edge.  The default button (index 0, `OK`) renders
/// inverted — black bg / white text — the System-1 "return" look; the
/// secondary `Cancel` button is a plain white button with black text.
fn draw_alert(s: &WmState) {
    let a = match s.alert {
        Some(a) => a,
        None => return,
    };
    let r = a.rect;
    let pal = unsafe { draw::PAL };
    unsafe {
        // Shadow: offset down-right by [`wm_core::ALERT_SHADOW_PX`], dark.
        // Drawn first so the panel covers everything except the offset edge.
        let sh = wm_core::ALERT_SHADOW_PX;
        fb_rect(r.x + sh, r.y + sh, r.w, r.h, pal.shadow as i32);
        // Panel: 1 px border + white interior.
        fb_rect(r.x, r.y, r.w, r.h, pal.win_line as i32);
        fb_rect(r.x + 1, r.y + 1, r.w - 2, r.h - 2, pal.win_bg as i32);

        // Message lines, centered horizontally.  Each kind carries its own
        // static text; scale 1 (8 px) glyphs, spaced down from the top.
        let (lines, n) = alert_lines(a.kind);
        let mut y = r.y + 16;
        for i in 0..n {
            let ln = lines[i];
            let tx = r.x + (r.w - ln.len() as i32 * 8) / 2;
            fb_text(tx, y, ln.as_ptr() as i32, ln.len() as i32, pal.win_fg as i32, pal.win_bg as i32, 1);
            y += 16;
        }

        // Buttons along the bottom edge; index 0 inverted (default).
        for i in 0..a.n_buttons as usize {
            let b = a.buttons[i];
            let label: &[u8] = if i == 0 { b"OK" } else { b"Cancel" };
            let (bg, fg) = if i == 0 {
                (pal.hi_bg, pal.hi_fg)
            } else {
                (pal.win_bg, pal.win_fg)
            };
            // 1 px border, then fill interior with bg.
            fb_rect(b.x, b.y, b.w, b.h, pal.win_line as i32);
            fb_rect(b.x + 1, b.y + 1, b.w - 2, b.h - 2, bg as i32);
            let tx = b.x + (b.w - label.len() as i32 * 8) / 2;
            let ty = b.y + (b.h - 8) / 2;
            fb_text(tx, ty, label.as_ptr() as i32, label.len() as i32, fg as i32, bg as i32, 1);
        }
    }
}

/// Alert shadow color — near-black, reads as a drop shadow on gray desktop.
const ALERT_SHADOW: u32 = 0x22_22_22;

/// Message lines for an alert kind, returned as a static slice plus count.
/// Centered by the caller; kept in one place so selftest and draw agree.
fn alert_lines(kind: wm_core::AlertKind) -> (&'static [&'static [u8]], usize) {
    match kind {
        wm_core::AlertKind::Info => (
            &[
                b"About This WM" as &[u8],
                b"Sprint 5 complete" as &[u8],
                b"drag / resize / zoom" as &[u8],
            ],
            3,
        ),
        wm_core::AlertKind::Confirm => (&[b"Test Alert" as &[u8]], 1),
        // DE epic (Sprint 5): the task manager's Kill confirmation.  The row it
        // would kill is the highlighted one, so the panel need not name it — a
        // dynamic message would need a buffer [`wm_core::Alert`] does not own.
        wm_core::AlertKind::ConfirmKill => (
            &[b"Kill selected task?" as &[u8], b"OK to terminate" as &[u8]],
            2,
        ),
        // DE epic (Sprint 1): a failed launch (pool full, bad spawn, …).
        wm_core::AlertKind::Error => (
            &[b"Could not launch" as &[u8], b"app (pool full?)" as &[u8]],
            2,
        ),
        // DE epic (Sprint 3): the app *did* launch — the kernel surface pool
        // (4 slots) is full, so it cannot render windowed.  Distinct from
        // `Error` so the user is not told the launch failed.
        wm_core::AlertKind::NoSurface => (
            &[b"Surface pool full" as &[u8], b"app cannot window" as &[u8]],
            2,
        ),
        // E6: the Apple menu's power rows.  OK records the intent; `lib.rs`
        // runs it via `sys.shutdown` / `sys.reboot` (neither returns).
        wm_core::AlertKind::ConfirmShutdown => (
            &[b"Shut down the system?" as &[u8], b"OK to power off" as &[u8]],
            2,
        ),
        wm_core::AlertKind::ConfirmRestart => (
            &[b"Restart the system?" as &[u8], b"OK to reboot" as &[u8]],
            2,
        ),
    }
}

/// True when `r` lies entirely within a *live* GUI window's content area — the
/// region `paint_windows` re-composites from the kernel surface.  Such a rect
/// is not the desktop's to restore (see [`restore_rect`]).
fn in_gui_content(s: &WmState, r: Rect) -> bool {
    for i in 0..s.windows.len() {
        if let Some(win) = s.windows[i] {
            // E6 6.4: a minimized window is not repainted, so its old area IS
            // the desktop's to restore — stale app pixels must not survive.
            if s.gui[i].has_surface() && !win.minimized {
                let c = win.content();
                if r.x >= c.x && r.y >= c.y && r.right() <= c.right() && r.bottom() <= c.bottom() {
                    return true;
                }
            }
        }
    }
    false
}

/// Restore whatever was underneath a dirty rect: gray desktop below the menu
/// bar, and the menu-bar strip (idempotent full redraw) if the rect touches it.
/// Windows are repainted wholesale afterwards by [`paint_windows`], so this
/// never needs to know about them.
fn restore_rect(r: Rect, w: i32, h: i32, s: &WmState) {
    let r = match r.clipped(w, h) {
        Some(r) => r,
        None => return,
    };
    // A rect fully inside a live GUI window's content is not the desktop's to
    // restore: `paint_windows` re-composites the app's surface over it right
    // after (and `draw_gui` only touches the letterbox bars).  Graying it here
    // would flash gray over the app's frame on a single-buffered display.
    if in_gui_content(s, r) {
        return;
    }
    let desk_top = r.y.max(MENUBAR_H);
    if r.bottom() > desk_top {
        fill_desktop(s, r.x, desk_top, r.w, r.bottom() - desk_top);
    }
    if r.y < MENUBAR_H {
        draw_menubar(w);
    }
    // DE epic (Sprint 1): redraw any desktop icons the damaged rect touches.
    // The icon content is static, so redrawing a cell that only partially
    // overlaps is harmless (windows repaint over it afterwards).
    for i in 0..s.icon_count as usize {
        let cell = icon_cell(i);
        if cell.x < r.right() && r.x < cell.right() && cell.y < r.bottom() && r.y < cell.bottom() {
            draw_one_icon(s, i);
        }
    }
}

/// Repaint every window back-to-front (z-order).  Idempotent outside the
/// damaged region, so calling it wholesale after a damage redraw is safe.
/// Task-bound windows render their console scrollback (DE epic, Sprint 2);
/// the focused window's title bar is shaded.
fn paint_windows(s: &WmState) {
    let order = s.paint_order();
    for i in order {
        if i != usize::MAX {
            if let Some(win) = s.windows[i] {
                let g = &s.gui[i];
                let gui = if g.is_gui() { Some(g) } else { None };
                let con = if win.task.is_some() && gui.is_none() {
                    Some(&s.console[i])
                } else {
                    None
                };
                // DE epic (Sprint 5): a system window renders the task list
                // instead of a console or a surface.  E6: the settings window
                // renders its control rows the same way.
                let tm = if win.kind == wm_core::WindowKind::System {
                    Some(&s.tasks)
                } else {
                    None
                };
                let st = if win.kind == wm_core::WindowKind::Settings {
                    Some(&s.settings)
                } else {
                    None
                };
                let fl = if win.kind == wm_core::WindowKind::Files {
                    Some(&s.files)
                } else {
                    None
                };
                let focused = s.focus_idx == i as u32;
                draw::draw_window(&win, con, gui, tm, st, fl, focused);
                // DE epic (Sprint 3): composite the app's surface into the
                // aspect-correct sub-rect (letterboxed).  The window layer is
                // repainted wholesale on damage, so re-compositing here keeps the
                // on-screen pixels matching the surface; z-order is preserved
                // because higher windows paint after and overwrite the overlap.
                // Skipped once the task has died — `engine::destroy` detached
                // the surface, so there is nothing left to composite.
                if let Some(g) = gui.filter(|g| g.has_surface()) {
                    let dst = wm_core::letterbox_rect(win.content(), g.native_w, g.native_h);
                    unsafe { win_blit(g.surf, dst.x, dst.y, dst.w, dst.h) };
                }
            }
        }
    }
    // E6 6.4: minimized windows collapse to their title bar, docked at the
    // bottom of the screen.  Painted after the window layer so the dock sits
    // above any window that reaches the bottom edge — and [`WmState::hit`]
    // gives the docked bar the same precedence.
    for i in 0..s.windows.len() {
        if s.windows[i].map_or(false, |w| w.minimized) {
            if let (Some(win), Some(r)) = (s.windows[i], s.dock_rect(i)) {
                draw::draw_dock_bar(&win, r);
            }
        }
    }
}

/// Full deterministic repaint: desktop, menu bar, windows, open dropdown,
/// open alert, cursor.  The alert sits above windows and menus (top of the
/// z-order), the cursor above everything.
fn paint_all(s: &WmState) {
    draw_desktop(s);
    draw_menubar(s.screen_w);
    draw_icons(s); // DE epic: desktop icons sit on the desktop, under windows
    paint_windows(s);
    draw_menu(s);
    draw_alert(s);
    draw_cursor(&s.cursor, s.cursor_shape_at(s.cursor.x, s.cursor.y));
}

// ── Desktop icon discovery (DE epic, Sprint 1) ─────────────────────────────────

/// Rebuild the icon grid from the **registration manifest** (E9 desktop
/// cleanup): `desktop.list` in the FAT root holds one app basename per line
/// (`#` comments allowed), and an app gets an icon only if it is listed *and*
/// its `<name>.wasm` exists on disk (validated against the `fs_list` records —
/// 40 bytes: `name[32]` NUL-padded, `size` u32, `flags` u32).  No manifest (or
/// no disk) → no app icons; the task-manager system icon remains.  The icon
/// stores the basename without `.wasm` — `task_spawn` re-appends it.
fn discover_icons(s: &mut WmState) {
    const REC: usize = 40;
    const MAX: usize = 64; // the FAT root holds ~50 entries; ample headroom
    let mut buf = [0u8; MAX * REC];
    let n = unsafe { fs_list(buf.as_mut_ptr() as i32, MAX as i32) };
    let mut names: [&[u8]; wm_core::MANIFEST_MAX] = [&[]; wm_core::MANIFEST_MAX];
    let mut mbuf = [0u8; 512];
    let mn = if n > 0 {
        unsafe { fs_read(b"desktop.list".as_ptr() as i32, 12, mbuf.as_mut_ptr() as i32, 512) }
    } else {
        0
    };
    let count = if mn > 0 {
        wm_core::parse_manifest(&mbuf[..mn as usize], &mut names)
    } else {
        0
    };
    for &base in names[..count].iter() {
        if base.is_empty() || base == b"wm" {
            continue;
        }
        // Validate: `<base>.wasm` must be a record on disk.
        let wl = base.len() + 5;
        if wl > 32 {
            continue; // would not fit a record name anyway
        }
        let mut want = [0u8; 32];
        want[..base.len()].copy_from_slice(base);
        want[base.len()..wl].copy_from_slice(b".wasm");
        let found = (0..n as usize).any(|i| {
            let rec = &buf[i * REC..(i + 1) * REC];
            let nl = rec[..32].iter().position(|&b| b == 0).unwrap_or(32);
            nl == wl && rec[..wl] == want[..wl]
        });
        if found {
            s.add_icon(base);
        }
    }
    // DE epic (Sprint 5): the task manager's own icon, after the apps.  It is
    // WM-owned — clicking it opens the manager instead of spawning anything,
    // and `add_system_icon` refuses if a `taskmgr.wasm` on disk already owns
    // the name, so a real app is never shadowed.
    s.add_system_icon(wm_core::TM_ICON_NAME);
}

// ── DE epic (Sprint 2): console drain, exit scan, focus routing ────────────────

/// Drain each bound task's console capture ring into its window's scrollback.
/// Up to 4 × 512 bytes per frame (demo output is well under that); windows
/// whose task has exited are skipped — their view is frozen at the exit
/// banner.  New bytes damage the window's text area once per frame.
fn drain_consoles(s: &mut WmState) {
    const CAP: i32 = 512;
    let mut buf = [0u8; 512];
    for i in 0..MAX_WINDOWS {
        let handle = match s.windows[i].and_then(|w| w.task) {
            Some(h) => h,
            None => continue,
        };
        if s.console[i].exited {
            continue; // frozen at the exit banner
        }
        let mut got = false;
        for _ in 0..4 {
            let n = unsafe { console_read(handle as i32, buf.as_mut_ptr() as i32, CAP, 0) };
            if n <= 0 {
                break;
            }
            s.console[i].push_bytes(&buf[..n as usize]);
            got = true;
        }
        if got {
            if let Some(win) = s.windows[i] {
                s.dirty.add(win.console_text_area());
            }
        }
    }
}

/// One `env.task_list` snapshot per frame, doing both jobs that need it (DE
/// epic, Sprint 5): stamping exit banners for bound handles that dropped out —
/// dead tasks leave the list — and feeding the task manager's rows.  Records
/// are 48 bytes: `handle` u32, `name[32]` NUL-padded, `state` u32, `uptime_ms`
/// u32, `flags` u32.  Runs *after* [`drain_consoles`], so the last ring bytes
/// land before the banner.
fn scan_tasks(s: &mut WmState) {
    const REC: usize = 48;
    const MAX: usize = MAX_WINDOWS + 2;
    let mut buf = [0u8; MAX * REC];
    let n = unsafe { task_list(buf.as_mut_ptr() as i32, MAX as i32) };
    if n <= 0 {
        return;
    }
    let n = (n as usize).min(MAX);

    // Decode every record once — the exit scan and the manager share the
    // snapshot, so the frame costs one host call either way.
    let mut live = [wm_core::TaskRow::empty(); MAX];
    let mut live_n = 0usize;
    for j in 0..n {
        let rec = &buf[j * REC..(j + 1) * REC];
        let handle = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]);
        let name = &rec[4..36];
        let name_len = name.iter().position(|&b| b == 0).unwrap_or(32);
        let state = u32::from_le_bytes([rec[36], rec[37], rec[38], rec[39]]) as u8;
        let uptime = u32::from_le_bytes([rec[40], rec[41], rec[42], rec[43]]);
        live[live_n] = wm_core::TaskRow::new(handle, &name[..name_len], state, uptime);
        live_n += 1;
    }

    for i in 0..MAX_WINDOWS {
        let handle = match s.windows[i].and_then(|w| w.task) {
            Some(h) => h,
            None => continue,
        };
        let alive = live[..live_n].iter().any(|r| r.handle == handle);
        if !alive {
            // The exit code survives task death (the kernel clears it only when
            // `spawn` reuses the slot), so it is still readable here — and a
            // slot that was already reused reports `NO_EXIT_CODE`.
            let code = unsafe { task_exit_code(handle as i32) };
            s.note_task_gone(handle, code);
        }
    }

    // The manager throttles itself and damages only the rows that changed;
    // `uptime_ms` is its clock (the kernel's PIT ticks are 1 ms).
    s.sync_tasks(&live[..live_n], unsafe { uptime_ms() } as u32);
}

/// Mirror the focused window's task onto the kernel's keyboard router: keys go
/// to the focused app's input queue; with no input target the shell keeps them
/// (`input_focus(-1)`).  Only fires when focus changes.
///
/// DE epic (Sprint 4): the target is [`WmState::input_target`], not `focus_idx`
/// directly — an open alert or dropdown, or a drag/resize in progress, takes
/// the keys away from the app without clearing the focus indicator.
fn sync_focus(s: &WmState) {
    static mut LAST_ROUTED: i32 = -2; // impossible handle → forces the first sync
    let handle = s
        .input_target()
        .and_then(|i| s.windows[i].and_then(|w| w.task))
        .map_or(-1, |h| h as i32);
    unsafe {
        if handle != LAST_ROUTED {
            input_focus(handle);
            LAST_ROUTED = handle;
        }
    }
}

/// E6 epic: the host half of the settings window.  While it is open: push the
/// kernel-side values (the setters clamp and are idempotent — cheaper than
/// tracking diffs), refresh the two display rows, and damage a row only when
/// its text changed.  The desktop-wide values (pattern, theme) need no host
/// call — the draw path reads them from `state.settings`, and
/// [`WmState::st_press`] already damaged the screen for them.
fn sync_settings(s: &mut WmState) {
    if s.settings_slot().is_none() {
        return; // closed: nothing to push, nothing to refresh
    }
    let Some(c) = s.st_content() else { return };
    unsafe {
        mouse_speed(s.settings.mouse_speed);
        key_repeat(s.settings.repeat_ms as i32);
        volume(s.settings.volume as i32);
    }
    let mut buf = [0u8; 24];
    let n = unsafe { wm_core::fmt_clock(&mut buf, now()) };
    if &s.settings.clock[..s.settings.clock_len as usize] != &buf[..n] {
        s.settings.clock[..n].copy_from_slice(&buf[..n]);
        s.settings.clock_len = n as u8;
        if let Some(r) = wm_core::st_row_rect(c, wm_core::ST_CLOCK) {
            s.dirty.add(r);
        }
    }
    let n = wm_core::fmt_net(&mut buf, unsafe { get_ip() } as u32);
    if &s.settings.net[..s.settings.net_len as usize] != &buf[..n] {
        s.settings.net[..n].copy_from_slice(&buf[..n]);
        s.settings.net_len = n as u8;
        if let Some(r) = wm_core::st_row_rect(c, wm_core::ST_NET) {
            s.dirty.add(r);
        }
    }
}

/// Deliver this frame's mouse events to the focused app (DE epic, Sprint 4).
///
/// The core decides *what* to send ([`WmState::app_mouse`] — capture rules,
/// content-local coordinates, move/button edges); this only pushes it, exactly
/// like the spawn/kill intents.  A push to a dead or blocked task is a no-op
/// (`-1`) in the kernel, never a wedge, so no liveness check is needed here.
fn deliver_mouse(s: &WmState, moved: bool, pressed: u32, released: u32) {
    let (handle, events) = match s.app_mouse(moved, pressed, released) {
        Some(v) => v,
        None => return,
    };
    for ev in events {
        if ev.kind == 0 {
            continue; // unused slot of the fixed array
        }
        unsafe { input_push(handle as i32, ev.kind as i32, ev.a as i32, ev.b as i32) };
    }
}

// ── Launch argument ────────────────────────────────────────────────────────────

/// DE epic (Sprint 3): a GUI app renders into its kernel surface, not the
/// framebuffer, so a new frame is invisible until the WM re-composites it.
/// Poll each live GUI window's `win_version`; on a change, damage the window's
/// content rect so the damage redraw (`paint_windows` → `win_blit`) shows the
/// new frame.  This is the only sync between the app's blit cadence and the
/// WM's redraw — no locks are held across tasks.  Windows whose task has died
/// are skipped: the kernel detached their surface, so there is no version left
/// to poll and `win_version` would only ever report the out-of-range 0.
fn sync_gui_frames(s: &mut WmState) {
    for i in 0..s.windows.len() {
        if !s.gui[i].has_surface() {
            continue;
        }
        // E6 6.4: skip a minimized window's version poll — its damage would
        // only re-gray the desktop under a hidden window.  `last_version` goes
        // stale; the first frame after restore re-damages via the diff below.
        if s.windows[i].map_or(false, |w| w.minimized) {
            continue;
        }
        let cur = unsafe { win_version(s.gui[i].surf) } as u32;
        if cur != s.gui[i].last_version {
            s.gui[i].last_version = cur;
            if let Some(win) = s.windows[i] {
                s.dirty.add(win.content());
            }
        }
    }
}

/// E6 (plan 6.3): fill the file-manager view from `fs_list` — the host half of
/// the `files_refresh` intent.  Records are 40 bytes: `name[32]` NUL-padded,
/// `size` u32, `flags` u32 (bit1 = `.wasm` app); the list caps at
/// [`wm_core::FL_MAX_ROWS`] rows.
fn sync_files(s: &mut WmState) {
    const REC: usize = 40;
    const MAX: usize = 64; // the FAT root holds ~30 entries; ample headroom
    let mut buf = [0u8; MAX * REC];
    let n = unsafe { fs_list(buf.as_mut_ptr() as i32, MAX as i32) };
    if n <= 0 {
        s.files.n_rows = 0;
        return;
    }
    let n = (n as usize).min(MAX);
    let mut recs = [wm_core::FileRec {
        name: [0; 32],
        name_len: 0,
        size: 0,
        is_app: false,
    }; MAX];
    for (i, rec) in buf[..n * REC].chunks(REC).enumerate() {
        let size = u32::from_le_bytes([rec[32], rec[33], rec[34], rec[35]]);
        let flags = u32::from_le_bytes([rec[36], rec[37], rec[38], rec[39]]);
        let name = &rec[..32];
        let mut name_arr = [0u8; 32];
        name_arr.copy_from_slice(name);
        recs[i] = wm_core::FileRec {
            name: name_arr,
            name_len: name.iter().position(|&b| b == 0).unwrap_or(32) as u8,
            size,
            is_app: flags & 2 != 0,
        };
    }
    s.files.fill(&recs[..n]);
}

/// E4 epic (Sprint 4): **window discovery.**  An app declares its own window
/// with `env.win_open` (self-attach), so the WM no longer needs to know app
/// names or their native sizes — `win_list` reports whoever has attached a
/// surface.  Promote each such task's window to a GUI window.
///
/// Idempotent: a window already backed by a live surface is skipped, so this is
/// cheap enough to run every frame.  A console app never appears in `win_list`
/// and keeps its Sprint-2 terminal window, which is what makes GUI-ness a
/// property the *app* declares rather than one the WM looks up.
fn discover_gui(s: &mut WmState) {
    const REC: usize = 16;
    const CAP: usize = 8; // == MAX_INSTANCES; extra records are simply not read
    let mut buf = [0u8; REC * CAP];
    let n = unsafe { win_list(buf.as_mut_ptr() as i32, CAP as i32) };
    if n <= 0 {
        return;
    }
    for i in 0..(n as usize).min(CAP) {
        let r = &buf[i * REC..][..REC];
        let handle = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
        let surf   = u32::from_le_bytes([r[4], r[5], r[6], r[7]]) as i32;
        let nw = i16::from_le_bytes([r[8], r[9]])   as i32;
        let nh = i16::from_le_bytes([r[10], r[11]]) as i32;
        if nw <= 0 || nh <= 0 {
            continue;
        }
        // The window for this task, if the WM opened one.
        let Some(wi) = s.windows.iter().position(|w| {
            w.as_ref().map_or(false, |w| w.task == Some(handle))
        }) else { continue; };
        if s.gui[wi].has_surface() {
            continue; // already compositing it
        }
        s.mark_gui(wi, surf, nw, nh);
        // Force a repaint so the promoted window is drawn this frame rather
        // than waiting for the app's first version bump.
        if let Some(win) = s.windows[wi] {
            s.dirty.add(win.content());
        }
    }
}

// ── Launch argument ────────────────────────────────────────────────────────────

/// `wm` → the bare desktop (E6: the old demo window is gone — icons, menu
/// bar, nothing else); `wm N` → N cascaded windows; `wm selftest` → the
/// deterministic golden-pixel run.  Args arrive NUL-separated via `args_get`.
fn arg_mode() -> Layout {
    let mut buf = [0u8; 64];
    let n = unsafe { args_get(buf.as_mut_ptr() as i32, buf.len() as i32) };
    if n <= 0 {
        return Layout::Desktop;
    }
    let n = (n as usize).min(buf.len());
    for tok in buf[..n].split(|&b| b == 0) {
        if tok == b"selftest" {
            return Layout::Selftest;
        }
        if tok == b"perf" {
            return Layout::Perf;
        }
        if tok == b"de" {
            return Layout::De;
        }
        if let Some(k) = parse_uint(tok) {
            if (1..=MAX_WINDOWS as u32).contains(&k) {
                return Layout::Cascade(k);
            }
        }
    }
    Layout::Desktop
}

fn parse_uint(b: &[u8]) -> Option<u32> {
    if b.is_empty() {
        return None;
    }
    let mut n = 0u32;
    for &c in b {
        if !c.is_ascii_digit() {
            return None;
        }
        n = n.wrapping_mul(10).wrapping_add((c - b'0') as u32);
    }
    Some(n)
}

// ── Selftest (golden pixels, deterministic) ───────────────────────────────────

/// First-failure reason, printed with `SELFTEST FAIL`.
static mut FAIL_MSG: [u8; 48] = [0u8; 48];
static mut FAIL_LEN: u32 = 0;

fn check(cond: bool, msg: &[u8]) {
    if !cond {
        unsafe {
            if FAIL_LEN == 0 {
                let n = msg.len().min((*&raw const FAIL_MSG).len());
                FAIL_MSG[..n].copy_from_slice(&msg[..n]);
                FAIL_LEN = n as u32;
            }
        }
    }
}

/// Scripted event sequence through the core (no live mouse), then golden
/// `fb_pixel` assertions on the repaint — the NES golden-checksum pattern
/// applied to the GUI.  Prints `SELFTEST PASS` / `SELFTEST FAIL: <why>`.
fn selftest(w: i32, h: i32) {
    let mut s = WmState::new(w, h);
    s.layout(Layout::Selftest); // win1 (100,100) z1 "Alpha", win2 (200,180) z2 "Beta"
    paint_all(&mut s);

    // Raise win1 by pressing its title bar; z-order flips.
    s.press(150, 110);
    check(s.windows[0].map_or(false, |win| win.z == 3), b"raise z");
    let order = s.paint_order();
    check(order[0] == 1 && order[1] == 0, b"raise order");

    // Slide win1 aside (grab offset 50,10 → (300,24)) so win2's close box is
    // the frontmost hit there, then close win2 through it.
    s.move_to(350, 34);
    check(
        s.windows[0].map_or(false, |win| win.x == 300 && win.y == MENUBAR_H),
        b"slide aside",
    );
    s.press(210, 190);
    check(s.window_count() == 1, b"close count");

    // Drag win1 to the clamp corner: x=0, y=MENUBAR_H.
    s.move_to(-100, -100);
    check(
        s.windows[0].map_or(false, |win| win.x == 0 && win.y == MENUBAR_H),
        b"drag clamp",
    );
    s.release();

    // Sprint 3 — zoom round-trip: win1 (0, MENUBAR_H, 320, 200); its zoom box
    // is at (304..316, MENUBAR_H+4..MENUBAR_H+16).
    s.press(310, MENUBAR_H + 10);
    check(
        s.windows[0].map_or(false, |win| {
            win.zoomed
                && win.x == 0
                && win.y == MENUBAR_H
                && win.w == s.screen_w
                && win.h == s.screen_h - MENUBAR_H
        }),
        b"zoom maximize",
    );
    // Zoomed: the zoom box is now at the screen's top-right; press it again.
    s.press(s.screen_w - 8, MENUBAR_H + 10);
    check(
        s.windows[0].map_or(false, |win| {
            !win.zoomed
                && win.x == 0
                && win.y == MENUBAR_H
                && win.w == 320
                && win.h == 200
        }),
        b"zoom restore round-trip",
    );

    // Sprint 3 — resize every edge.  Right edge (strip x ≥ 312):
    s.press(316, MENUBAR_H + 100);
    check(s.resize_id != NO_DRAG && s.resize_edges == EDGE_RIGHT, b"grab right edge");
    s.move_to(420, MENUBAR_H + 100);
    check(
        s.windows[0].map_or(false, |win| win.w == 420 && win.h == 200),
        b"resize right",
    );
    // Bottom edge (strip y ≥ bottom-8):
    s.press(150, 220);
    s.move_to(150, 300);
    check(
        s.windows[0].map_or(false, |win| win.h == 276),
        b"resize bottom",
    );
    // Top edge (strip y < y+8):
    s.press(150, MENUBAR_H + 4);
    s.move_to(150, 80);
    check(
        s.windows[0].map_or(false, |win| win.y == 80 && win.h == 220),
        b"resize top",
    );
    // Left edge (strip x < x+8):
    s.press(4, 150);
    s.move_to(100, 150);
    check(
        s.windows[0].map_or(false, |win| win.x == 100 && win.w == 320),
        b"resize left",
    );
    // Minimum-size clamp: drag the right edge far left of the origin.
    s.press(416, 150);
    s.move_to(20, 150);
    check(
        s.windows[0].map_or(false, |win| win.w == 96 && win.x == 100),
        b"resize min clamp",
    );
    s.release();

    // Sprint 4 — menus: File dropdown geometry, hover highlight, input
    // capture, New/Close Window actions, disabled Edit items.
    s.press(60, 12); // File bar item ([32, 112), above the bar line)
    check(s.open_menu == wm_core::BAR_FILE, b"menu open");
    let dr = dropdown_rect(wm_core::BAR_FILE);
    check(
        dr.x == 32 && dr.y == MENUBAR_H && dr.w == 13 * 8 + 16,
        b"dropdown geometry",
    );
    // Hover row 0 (New Window) and paint: the highlight inverts.
    s.move_to(dr.x + 20, dr.y + 12);
    check(s.hover_item == 0, b"hover row 0");
    paint_all(&mut s);
    unsafe {
        check(fb_pixel(dr.x, dr.y) == draw::WIN_LINE as i32, b"dropdown border pixel");
        check(fb_pixel(dr.x + 100, dr.y + 4) == draw::WIN_BG as i32, b"dropdown panel pixel");
        check(fb_pixel(dr.x + 96, dr.y + 16) == HI_BG as i32, b"highlight pixel");
    }
    // Input capture: motion while open must not move windows, and a press
    // outside closes the menu without acting on the window underneath.
    let before = s.windows[0].unwrap().rect();
    s.move_to(500, 500);
    check(s.windows[0].unwrap().rect() == before, b"menu captures motion");
    s.press(900, 600);
    check(s.open_menu == MENU_NONE, b"press outside closes");
    check(s.windows[0].unwrap().rect() == before, b"capture skips window");

    // Fire New Window, then Close Window (frontmost) through the menu.
    s.press(60, 12);
    let dr = dropdown_rect(wm_core::BAR_FILE);
    s.press(dr.x + 20, dr.y + 12); // row 0: New Window
    check(s.window_count() == 2, b"new window action");
    check(s.open_menu == MENU_NONE, b"menu closes on fire");
    s.press(60, 12);
    let dr = dropdown_rect(wm_core::BAR_FILE);
    s.press(dr.x + 20, dr.y + wm_core::DROP_PAD + wm_core::DROP_ROW_H + 4); // row 1
    check(s.window_count() == 1, b"close window action");

    // Disabled items: Edit ▸ Cut is a no-op and the menu stays open.
    s.press(150, 12); // Edit bar item ([112, 192))
    check(s.open_menu == wm_core::BAR_EDIT, b"edit menu open");
    let er = dropdown_rect(wm_core::BAR_EDIT);
    s.press(er.x + 10, er.y + wm_core::DROP_PAD + 4); // row 0: Cut (disabled)
    check(s.open_menu == wm_core::BAR_EDIT, b"disabled item no-op");
    s.press(150, 12); // same item toggles it closed
    check(s.open_menu == MENU_NONE, b"bar toggle close");
    s.release();

    // Sprint 5 — alerts: File ▸ Test Alert opens a modal Confirm; input
    // underneath is dropped; golden pixels; OK dismisses.  Apple ▸ About
    // opens the single-button Info alert.
    s.press(60, 12); // File
    let dr = dropdown_rect(wm_core::BAR_FILE);
    s.press(
        dr.x + 20,
        dr.y + wm_core::DROP_PAD + 3 * wm_core::DROP_ROW_H + 4,
    ); // row 3: Test Alert (Refresh Icons took row 2 in E6)
    check(
        s.alert.map_or(false, |a| a.kind == wm_core::AlertKind::Confirm),
        b"test alert open",
    );
    check(s.open_menu == MENU_NONE, b"menu closes under alert");
    let ar = s.alert.unwrap().rect;
    let (btns, nbtn) = wm_core::alert_button_rects(wm_core::AlertKind::Confirm, ar);
    check(nbtn == 2, b"confirm has 2 buttons");
    // Modal: press + motion "on" win1 underneath must not drag or raise it.
    let before = s.windows[0].unwrap().rect();
    let z = s.windows[0].unwrap().z;
    s.press(150, 95); // over win1's title bar (100, 80, 96, 220)
    s.move_to(400, 400);
    check(s.windows[0].unwrap().rect() == before, b"alert blocks drag");
    check(s.windows[0].unwrap().z == z, b"alert blocks raise");
    // The menu bar is blocked too.
    s.press(60, 12);
    check(s.open_menu == MENU_NONE, b"alert blocks menus");
    // Paint with the alert open: border, panel, inverted OK, plain Cancel.
    paint_all(&mut s);
    unsafe {
        check(fb_pixel(ar.x, ar.y) == draw::WIN_LINE as i32, b"alert border pixel");
        check(
            fb_pixel(ar.x + 40, ar.y + 40) == draw::WIN_BG as i32,
            b"alert panel pixel",
        );
        check(fb_pixel(btns[0].x + 4, btns[0].y + 4) == HI_BG as i32, b"OK inverted");
        check(
            fb_pixel(btns[1].right() - 5, btns[1].bottom() - 5) == draw::WIN_BG as i32,
            b"Cancel plain",
        );
    }
    // Dismiss with OK.
    s.press(btns[0].x + 10, btns[0].y + 10);
    check(s.alert.is_none(), b"alert dismissed");
    check(s.alert_result == wm_core::ALERT_OK, b"ok result");
    // Apple ▸ About This WM → Info alert, one button, dismisses with OK.
    s.press(10, 12);
    let ap = dropdown_rect(wm_core::BAR_APPLE);
    s.press(ap.x + 20, ap.y + wm_core::DROP_PAD + 4); // row 0: About This WM
    check(
        s.alert.map_or(false, |a| a.kind == wm_core::AlertKind::Info),
        b"about alert open",
    );
    check(s.open_menu == MENU_NONE, b"apple menu closes under alert");
    let (btns1, n1) =
        wm_core::alert_button_rects(wm_core::AlertKind::Info, s.alert.unwrap().rect);
    check(n1 == 1, b"info has 1 button");
    s.press(btns1[0].x + 10, btns1[0].y + 10);
    check(s.alert.is_none(), b"info dismissed");
    check(s.alert_result == wm_core::ALERT_OK, b"info ok result");
    s.release();

    // Golden pixels after a full repaint.  Final geometry: win1 at
    // (100, 80, 96, 220) — right 196, bottom 300.
    //
    // DE epic (Sprint 2) shades a *focused* window's title bar grey, and the
    // scripted presses above leave win1 focused, so the unfocused (WM-epic)
    // bar is asserted first and the focused bar gets its own check after.
    s.focus_window(FOCUS_NONE);
    paint_all(&mut s);
    unsafe {
        check(fb_pixel(5, 12) == MENUBAR_BG as i32, b"menubar pixel");
        check(fb_pixel(900, 600) == DESKTOP_GRAY as i32, b"desktop pixel");
        check(fb_pixel(100, 80) == draw::WIN_LINE as i32, b"window border pixel");
        check(fb_pixel(110, 90) == draw::WIN_BG as i32, b"title bar pixel");
        check(fb_pixel(170, 250) == draw::WIN_BG as i32, b"content pixel");
        check(fb_pixel(250, 250) == DESKTOP_GRAY as i32, b"uncovered pixel");
        check(fb_pixel(150, 500) == DESKTOP_GRAY as i32, b"below-window pixel");
    }
    // Focused: the title bar — and the close/zoom box centres, which follow
    // the bar colour — go grey.  The content area is unchanged.
    s.focus_window(0);
    paint_all(&mut s);
    unsafe {
        check(fb_pixel(110, 90) == draw::FOCUS_BAR as i32, b"focused title bar pixel");
        check(fb_pixel(170, 250) == draw::WIN_BG as i32, b"focused content pixel");

        // E6 epic (6.4): minimize hides the window — the area goes back to the
        // desktop and the window stops being hittable — and restore brings it
        // back.  (win1 is the only window left; minimized through the model op
        // because the press path needs a restorable window — the host tests
        // cover the press on a bound one.)
        s.minimize(0);
        check(s.windows[0].map_or(false, |w| w.minimized), b"minimized");
        check(s.hit(170, 250).is_none(), b"minimized window not hittable");
        // The collapsed title bar docks at the bottom of the screen and is
        // itself the restore button.
        check(
            s.hit(640, 708) == Some((0, wm_core::HitRegion::DockBar)),
            b"docked bar hits",
        );
        paint_all(&mut s);
        check(fb_pixel(170, 250) == DESKTOP_GRAY as i32, b"minimized area is desktop");
        check(fb_pixel(10, 708) == draw::WIN_BG as i32, b"docked bar pixel");
        s.press(640, 708); // clicking the docked bar restores
        check(!s.windows[0].unwrap().minimized, b"dock click restores");
        paint_all(&mut s);
        check(fb_pixel(170, 250) == draw::WIN_BG as i32, b"restored content pixel");
        check(fb_pixel(10, 708) == DESKTOP_GRAY as i32, b"dock gone after restore");

        // E6 (6.3): the file-manager window lists the FAT root; rows hit as
        // FileRow.  (The row→launch intent is host-tested with controlled rows;
        // the selftest's icon set is only hello/fib/nes.)
        s.open_files();
        sync_files(&mut s);
        let fidx = s.files_slot().unwrap();
        let fw = s.windows[fidx].unwrap();
        check(s.files.n_rows > 0, b"files list filled");
        paint_all(&mut s);
        check(fb_pixel(fw.x, fw.y) == draw::WIN_LINE as i32, b"files border");
        let r0 = wm_core::fl_row_rect(fw.content(), 0).unwrap();
        check(s.files_row_at(r0.x + 4, r0.y + 6) == Some(0), b"row 0 hits");
        check(
            s.hit(r0.x + 4, r0.y + 6) == Some((fidx, wm_core::HitRegion::FileRow)),
            b"row hit region",
        );

        if FAIL_LEN == 0 {
            print(b"SELFTEST PASS\n".as_ptr() as i32, 14);
        } else {
            print(b"SELFTEST FAIL: ".as_ptr() as i32, 16);
            print((*&raw const FAIL_MSG).as_ptr() as i32, FAIL_LEN as i32);
            print(b"\n".as_ptr() as i32, 1);
        }
    }
}

// ── DE-epic selftest (golden pixels + scripted launch path) ─────────────────────

/// `wm de` — deterministic selftest for the DE-epic launch path.  Builds a
/// fixed icon set, renders it (golden pixels for tile colour / monogram /
/// pressed inversion), clicks an icon (press → highlight, release → spawn
/// intent), executes the intent with a **fake** handle so the bound window
/// opens without a real `task_spawn`, then closes it (kill intent) and
/// exercises the pool-full failure alert.  Prints `DE_SELFTEST PASS` /
/// `DE_SELFTEST FAIL: <why>`.
fn de_selftest(w: i32, h: i32) {
    let mut s = WmState::new(w, h);
    s.add_icon(b"hello");
    s.add_icon(b"fib");
    s.add_icon(b"nes");
    paint_all(&mut s);

    // Icon 0 tile geometry (draw_one_icon's placement).
    let cell0 = icon_cell(0);
    let tile_x = cell0.x + (ICON_CELL_W - ICON_TILE) / 2;
    let tile_y = cell0.y + 4;
    let hello = tile_color(b"hello");
    unsafe {
        // Background corner of the tile = the deterministic colour.
        check(fb_pixel(tile_x + 2, tile_y + 2) == hello as i32, b"tile colour");
        // Monogram 'H' (row 3 = 0x1F, all columns) centre pixel is white;
        // row 0 col 2 is background (0x11 has the middle clear).
        check(fb_pixel(tile_x + 21, tile_y + 21) == MONO_FG as i32, b"monogram pixel");
        check(fb_pixel(tile_x + 21, tile_y + 3) == hello as i32, b"monogram gap pixel");
    }

    // Press highlights the icon (inverted tile); release records the intent.
    s.press(cell0.x + 5, cell0.y + 5);
    check(s.pressed_icon == 0, b"icon pressed");
    paint_all(&mut s);
    unsafe {
        check(fb_pixel(tile_x + 2, tile_y + 2) == HI_BG as i32, b"pressed tile inverted");
    }
    s.cursor.x = cell0.x + 5;
    s.cursor.y = cell0.y + 5;
    s.release();
    check(s.pending_spawn == 0, b"spawn intent recorded");
    check(s.pressed_icon == NO_ICON, b"highlight cleared on release");

    // Execute the intent with a fake handle (the host half is task_spawn).
    s.complete_spawn(0, 3);
    check(s.window_count() == 1, b"app window opened");
    check(
        s.windows.iter().flatten().next().map_or(false, |win| win.task == Some(3)),
        b"window bound to task",
    );
    // Closing the bound window records a kill intent.
    let idx = s.windows.iter().position(|win| win.is_some()).unwrap();
    s.close(idx);
    check(s.pending_kill == 3, b"kill intent recorded");
    check(s.window_count() == 0, b"window closed");
    check(s.take_kill() == Some(3), b"kill intent taken");

    // ── Sprint 2: console window — scrollback, cursor, exit banner ──────────
    // (fake handle 4; the host half is console_read / task_list)
    s.complete_spawn(1, 4); // fib window
    let cidx = s.windows.iter().position(|win| win.is_some()).unwrap();
    check(s.focus_idx == cidx as u32, b"spawn focuses window");
    let win = s.windows[cidx].unwrap();
    let ta = win.console_text_area();
    s.console[cidx].push_bytes(b"fib(10) = 55\nfib(11) = 89\n");
    s.console[cidx].push_bytes(b"par"); // in-progress line
    check(s.console[cidx].count == 2, b"two complete lines");
    check(
        s.console[cidx].line_at(0).map_or(false, |l| l.text() == b"fib(10) = 55"),
        b"scrollback line 0",
    );
    paint_all(&mut s);
    unsafe {
        // Black terminal background left of the text.
        check(fb_pixel(ta.x + 1, ta.y + 1) == draw::CON_BG as i32, b"console bg");
        // 'f' row 0 = 0x1C (0b00011100) inks glyph cols 3–5 under the kernel's
        // `row_bits >> (7 - col)` mapping.  Text starts at ta.x + 4, so col 3 is
        // ta.x + 7 and col 2 (ta.x + 6) stays background.
        check(fb_pixel(ta.x + 7, ta.y) == draw::CON_FG as i32, b"line ink");
        check(fb_pixel(ta.x + 6, ta.y) == draw::CON_BG as i32, b"line gap pixel");
        // Block cursor after "par" (3 chars from ta.x+4 → ta.x+28).
        check(fb_pixel(ta.x + 30, ta.y + 18) == draw::CON_FG as i32, b"cursor block");
        // Scroll-button strip fill (corner, clear of the glyph).
        let ub = win.scroll_up_btn();
        check(fb_pixel(ub.x, ub.y) == draw::BTN_BG as i32, b"scroll button fill");
    }

    // Task exit: the banner carries the recorded exit code, is rendered
    // inverted, and the cursor disappears.
    s.note_task_gone(4, 0);
    check(s.console[cidx].exited, b"exit marked");
    check(
        s.console[cidx].line_at(3).map_or(false, |l| l.text() == b"process exited (code 0)"),
        b"exit banner line",
    );
    paint_all(&mut s);
    unsafe {
        // Banner row (j=3, top-aligned): col 7 of every glyph is never inked,
        // so the banner's white bg shows through at (ta.x+4+7, ta.y+24+3).
        check(fb_pixel(ta.x + 11, ta.y + 27) == draw::WIN_BG as i32, b"banner bg");
        // Cursor block gone — the same pixel is now plain terminal black.
        check(fb_pixel(ta.x + 30, ta.y + 18) == draw::CON_BG as i32, b"cursor gone");
    }

    // Closing the console window still records the kill intent (Sprint 1 path).
    s.close(cidx);
    check(s.pending_kill == 4, b"console close kills");
    check(s.window_count() == 0, b"console window closed");
    check(s.take_kill() == Some(4), b"console kill taken");

    // ── DE epic (Sprint 4): input routing & capture ───────────────────────────
    // The focus matrix `sync_focus` mirrors onto the kernel's keyboard router:
    // the focused window's task gets the keys and the mouse, and an alert, a
    // dropdown or a chrome grab takes them away *without* clearing the focus
    // indicator (the rule is derived, so closing the menu restores it).
    s.complete_spawn(1, 7); // a fresh app window (fake handle 7)
    let fidx = s.windows.iter().position(|win| win.is_some()).unwrap();
    let fwin = s.windows[fidx].unwrap();
    check(s.input_target() == Some(fidx), b"input target is the focused window");
    s.open_menu = wm_core::BAR_FILE;
    check(s.input_target().is_none(), b"dropdown captures input");
    s.open_menu = wm_core::MENU_NONE;
    check(s.input_target() == Some(fidx), b"menu close restores focus");
    s.press(fwin.x + fwin.w / 2, fwin.y + wm_core::TITLEBAR_H / 2); // title bar
    check(s.input_target().is_none(), b"drag suspends app input");
    s.release();
    check(s.input_target() == Some(fidx), b"drag end restores focus");
    // Mouse events are content-local; over chrome there are none to deliver.
    s.cursor.x = fwin.x + fwin.w / 2;
    s.cursor.y = fwin.y + 4;
    check(s.app_mouse(true, 0, 0).is_none(), b"no mouse over chrome");
    let c = fwin.content();
    s.cursor.x = c.x + 8;
    s.cursor.y = c.y + 8;
    match s.app_mouse(true, BTN_LEFT, 0) {
        Some((h, evs)) => {
            check(h == 7, b"mouse goes to the focused task");
            check(
                evs[0].kind == wm_core::EV_MOUSE_MOVE && evs[0].a == 8 && evs[0].b == 8,
                b"mouse is content-local",
            );
            check(evs[1].kind == wm_core::EV_MOUSE_BUTTON && evs[1].b == 1, b"button edge packed");
        }
        None => check(false, b"mouse delivered inside content"),
    }
    // The focused task dying drops focus — the kernel cleared its router on the
    // same `destroy` funnel, so the WM must not keep claiming the handle.
    s.note_task_gone(7, 0);
    check(s.input_target().is_none(), b"task death drops focus");
    s.close(fidx);

    // ── DE epic (Sprint 5): task manager ─────────────────────────────────────
    // A *system* window: WM-owned, no task behind it, so it never becomes the
    // kernel router's target and its close box kills nothing.
    // (The block above closed its app window without taking the kill intent it
    // recorded; drain it so the assertion below is about the close box alone.)
    s.take_kill();
    let tmi = s.open_task_manager().unwrap();
    let tmw = s.windows[tmi].unwrap();
    check(tmi == 0, b"tm takes the first free slot");
    check(tmw.kind == wm_core::WindowKind::System, b"tm is a system window");
    check(tmw.task.is_none(), b"tm has no task behind it");
    check(tmw.title() == b"Task Manager", b"tm title");
    check(s.focus_idx == tmi as u32, b"tm opens focused");
    // Focused, but not an input target: the shell keeps the keys and no mouse
    // event is delivered anywhere.
    check(s.input_target().is_none(), b"tm leaves keys to the shell");
    check(s.app_mouse(true, BTN_LEFT, 0).is_none(), b"tm gets no mouse events");
    // Its close box closes the window and kills nothing.
    let tcb = tmw.close_box();
    s.press(tcb.x + 2, tcb.y + 2);
    check(s.pending_kill == NO_ICON, b"tm close kills nothing");
    check(s.window_count() == 0, b"tm closed");
    check(s.task_manager_slot().is_none(), b"tm slot freed");
    // Reopen for the rest of the block, and park the cursor clear of it.
    let tmi = s.open_task_manager().unwrap();
    let tmc = s.tm_content().unwrap();
    s.cursor.x = 2;
    s.cursor.y = 2;

    // Rows: a WM-launched task (bound to a window) and a shell-launched one.
    s.complete_spawn(1, 4); // fib → window slot 1, fake handle 4
    let trows = [
        wm_core::TaskRow::new(4, b"fib", wm_core::TS_RUNNING, 1500),
        wm_core::TaskRow::new(2, b"hello", wm_core::TS_SLEEPING, 250),
    ];
    s.dirty.clear();
    s.sync_tasks(&trows, 0);
    check(s.tasks.n_rows == 2, b"tm lists both tasks");
    check(s.tasks.rows[0].win == 1, b"bound task names its window");
    check(s.tasks.rows[1].win == FOCUS_NONE, b"unbound task has no window");
    check(s.tasks.rows[0].state_name() == b"run", b"state label");
    check(s.tasks.rows[1].state_name() == b"sleep", b"sleep state label");

    // Selecting a row arms Kill; golden pixels for the list + buttons.
    let tr0 = wm_core::tm_row_rect(tmc, 0).unwrap();
    s.press(tr0.x + 4, tr0.y + 4);
    check(s.tasks.selected == 0, b"row selected");
    check(s.tm_kill_target() == Some(4), b"kill targets the selected task");
    paint_all(&mut s);
    let tkb = wm_core::tm_kill_btn(tmc);
    let trb = wm_core::tm_refresh_btn(tmc);
    unsafe {
        // The rule under the header row.
        check(
            fb_pixel(tmc.x + 10, tmc.y + wm_core::TM_HDR_H - 1) == draw::WIN_LINE as i32,
            b"header rule",
        );
        // Selected row inverted; its neighbour stays white.  Both samples sit in
        // the blank gap right of a 3-char name, so no glyph is in the way.
        let sx = tmc.x + wm_core::TM_COL_NAME + 60;
        check(fb_pixel(sx, tr0.y + 6) == HI_BG as i32, b"selected row inverted");
        let tr1 = wm_core::tm_row_rect(tmc, 1).unwrap();
        check(fb_pixel(sx, tr1.y + 6) == draw::WIN_BG as i32, b"other row plain");
        // Armed Kill inverts (the alert's default-button look); Refresh stays plain.
        check(fb_pixel(tkb.x + 2, tkb.y + 2) == HI_BG as i32, b"kill armed inverted");
        check(fb_pixel(trb.x + 2, trb.y + 2) == draw::WIN_BG as i32, b"refresh plain");
        // The System-1 black ring around the window.
        check(fb_pixel(tmw.x, tmw.y) == draw::WIN_LINE as i32, b"tm border");
    }

    // Kill asks first — the task is still alive, and the intent is only
    // remembered (lib.rs is the half that calls `task_kill`).
    s.press(tkb.x + 4, tkb.y + 4);
    check(
        s.alert.map(|a| a.kind) == Some(wm_core::AlertKind::ConfirmKill),
        b"kill asks first",
    );
    check(s.kill_confirm == 4, b"kill remembers the handle");
    check(s.pending_kill == NO_ICON, b"kill is an intent, not an action");
    let ta = s.alert.unwrap();
    paint_all(&mut s);
    unsafe {
        // Modal panel over the manager, inverted OK, plain Cancel.
        check(fb_pixel(ta.rect.x + 4, ta.rect.y + 4) == draw::WIN_BG as i32, b"alert panel");
        check(
            fb_pixel(ta.buttons[0].x + 2, ta.buttons[0].y + 2) == HI_BG as i32,
            b"alert OK inverted",
        );
        check(
            fb_pixel(ta.buttons[1].x + 2, ta.buttons[1].y + 2) == draw::WIN_BG as i32,
            b"alert cancel plain",
        );
    }
    s.press(ta.buttons[0].x + 2, ta.buttons[0].y + 2); // OK
    check(s.pending_kill == 4, b"OK records the kill intent");
    check(s.take_kill() == Some(4), b"kill intent taken");
    check(s.kill_confirm == wm_core::NO_HANDLE, b"confirmation consumed");

    // Refresh: mid-interval the list is frozen, and the button forces a re-poll.
    s.sync_tasks(&trows, 100);
    check(s.tasks.rows[0].uptime == 1500, b"poll throttled mid-interval");
    s.dirty.clear();
    s.press(trb.x + 4, trb.y + 4);
    check(!s.dirty.is_empty(), b"refresh repaints the list");
    let trows2 = [
        wm_core::TaskRow::new(4, b"fib", wm_core::TS_RUNNING, 9999),
        wm_core::TaskRow::new(2, b"hello", wm_core::TS_SLEEPING, 250),
    ];
    s.sync_tasks(&trows2, 100);
    check(s.tasks.rows[0].uptime == 9999, b"refresh repolls now");

    // The WM-launched window is still bound; closing it drops the binding (and,
    // on the Sprint-1 path, records the kill of its task).
    s.close(1);
    check(s.pending_kill == 4, b"closing an app window kills its task");
    s.take_kill();
    s.sync_tasks(&[wm_core::TaskRow::new(4, b"fib", wm_core::TS_RUNNING, 1)], 600);
    check(s.tasks.rows[0].win == FOCUS_NONE, b"closed window unbinds");
    s.close(tmi);

    // Failure path: a negative spawn result opens the single-button Error alert.
    s.complete_spawn(1, -2);
    check(
        s.alert.map(|a| a.kind) == Some(wm_core::AlertKind::Error),
        b"spawn-fail alert",
    );
    let (_, n) = wm_core::alert_button_rects(wm_core::AlertKind::Error, s.alert.unwrap().rect);
    check(n == 1, b"error alert single button");

    unsafe {
        if FAIL_LEN == 0 {
            print(b"DE_SELFTEST PASS\n".as_ptr() as i32, 17);
        } else {
            print(b"DE_SELFTEST FAIL: ".as_ptr() as i32, 19);
            print((*&raw const FAIL_MSG).as_ptr() as i32, FAIL_LEN as i32);
            print(b"\n".as_ptr() as i32, 1);
        }
    }
}

// ── Performance audit (WM Sprint 6, extended DE Sprint 5) ──────────────────────

/// Icon names for the perf audit's synthetic desktop — 18 is a realistic FAT
/// root.  The names only pick a tile colour and a monogram, not a cost, so any
/// 18 will do; they are real app names so a screenshot looks like a desktop.
const PERF_ICON_NAMES: [&[u8]; 18] = [
    b"hello", b"fib", b"primes", b"collatz", b"counter", b"arith", b"greet",
    b"kbdtest", b"nes", b"doom", b"gb", b"ipc_srv", b"ipc_cli", b"de_probe",
    b"trap", b"test", b"httpd", b"save",
];

/// `wm perf` — time the WM's frame-budget legs at the real screen size and print
/// µs/op to serial, one line per leg.  A *full repaint* is [`paint_all`]
/// (desktop + menu bar + every window + menu + alert + cursor); a *damage frame*
/// is one dirty rect drained exactly like the main loop (restore underneath →
/// window layer → menu → alert → cursor).  The DE-epic legs added in Sprint 5
/// measure the icon grid, a full-scrollback console window, the `win_blit`
/// composite at 1×/2×/3×, and the yield round-trip + poll block with the task
/// pool full (8 tasks).  Timings are loop averages off `env.uptime_ms` (ms
/// resolution), so per-op precision is ~µs.  Run under the MCP QEMU (KVM) for
/// meaningful numbers — sandbox-launched QEMU is TCG.
fn perf(w: i32, h: i32) {
    // One line per leg: `<label> <us> us/op over <n>`.  Timings are loop
    // averages off `env.uptime_ms` (ms resolution), so per-op precision is ~µs.
    fn leg(label: &[u8], us: i32, n: i32) {
        unsafe {
            print(label.as_ptr() as i32, label.len() as i32);
            print(b" ".as_ptr() as i32, 1);
            print_int(us);
            print(b" us/op over ".as_ptr() as i32, b" us/op over ".len() as i32);
            print_int(n);
            print(b"\n".as_ptr() as i32, 1);
        }
    }
    let mut s = WmState::new(w, h);
    s.layout(Layout::Perf);
    paint_all(&mut s); // warm the frame
    unsafe {
        print(b"perf: ".as_ptr() as i32, 6);
        print_int(w);
        print(b"x".as_ptr() as i32, 1);
        print_int(h);
        print(b"\n".as_ptr() as i32, 1);
    }

    const FULL_N: i32 = 100;
    const DMG_N: i32 = 1000;
    let win_rect = s.windows[0].unwrap().rect();

    // Yield every iteration (sleep_ms(0)), exactly like the real main loop:
    // without it the 50 ms PIT watchdog force-suspends a non-yielding task
    // mid-measurement and the suspend gap inflates every timing.
    let t0 = unsafe { uptime_ms() };
    for _ in 0..FULL_N {
        paint_all(&mut s);
        unsafe { sleep_ms(0) };
    }
    let t1 = unsafe { uptime_ms() };
    leg(b"full repaint 2win", (t1 - t0) as i32 * 1000 / FULL_N, FULL_N);

    let t2 = unsafe { uptime_ms() };
    for _ in 0..DMG_N {
        s.dirty.add(win_rect);
        let n = s.dirty.len();
        for i in 0..n {
            if let Some(r) = s.dirty.get(i) {
                restore_rect(r, w, h, &s);
            }
        }
        s.dirty.clear();
        paint_windows(&s);
        draw_menu(&s);
        draw_alert(&s);
        draw_cursor(&s.cursor, s.cursor_shape_at(s.cursor.x, s.cursor.y));
        unsafe { sleep_ms(0) };
    }
    let t3 = unsafe { uptime_ms() };
    leg(b"damage frame 1win", (t3 - t2) as i32 * 1000 / DMG_N, DMG_N);

    // ── Leg 3: the desktop icon grid ─────────────────────────────────────────
    // A realistic FAT root (18 apps) and one damage frame over the whole grid,
    // drained exactly like the main loop — what a launch or a focus change
    // repaints.  The two demo windows are closed first so the leg measures the
    // desktop alone.
    const ICON_N: i32 = 200;
    for name in PERF_ICON_NAMES.iter() {
        s.add_icon(name);
    }
    s.close(0);
    s.close(1);
    let grid = wm_core::icon_area(PERF_ICON_NAMES.len());
    let t4 = unsafe { uptime_ms() };
    for _ in 0..ICON_N {
        s.dirty.add(grid);
        let n = s.dirty.len();
        for i in 0..n {
            if let Some(r) = s.dirty.get(i) {
                restore_rect(r, w, h, &s);
            }
        }
        s.dirty.clear();
        paint_windows(&s);
        draw_menu(&s);
        draw_alert(&s);
        draw_cursor(&s.cursor, s.cursor_shape_at(s.cursor.x, s.cursor.y));
        unsafe { sleep_ms(0) };
    }
    let t5 = unsafe { uptime_ms() };
    leg(
        b"icon grid 18icons",
        (t5 - t4) as i32 * 1000 / ICON_N,
        ICON_N,
    );

    // ── Leg 4: a console window at full scrollback ───────────────────────────
    // The per-frame cost of a busy terminal: push a line (the scrollback is a
    // ring, so this shifts every line) + repaint the text area.  Icon 0's window
    // is bound to a fake handle — the console view is pure state, and the host
    // drain is measured in leg 6.
    const CON_N: i32 = 200;
    s.complete_spawn(0, 77);
    let ci = s.windows.iter().position(|win| win.is_some()).unwrap();
    let ta = s.windows[ci].unwrap().console_text_area();
    for _ in 0..CON_N {
        s.console[ci].push_bytes(b"0123456789 abcdefghijklmnopqrstuvwxyz\n");
    }
    let t6 = unsafe { uptime_ms() };
    for _ in 0..CON_N {
        s.console[ci].push_bytes(b"0123456789 abcdefghijklmnopqrstuvwxyz\n");
        s.dirty.add(ta);
        let n = s.dirty.len();
        for i in 0..n {
            if let Some(r) = s.dirty.get(i) {
                restore_rect(r, w, h, &s);
            }
        }
        s.dirty.clear();
        paint_windows(&s);
        draw_cursor(&s.cursor, s.cursor_shape_at(s.cursor.x, s.cursor.y));
        unsafe { sleep_ms(0) };
    }
    let t7 = unsafe { uptime_ms() };
    leg(
        b"console drain+render",
        (t7 - t6) as i32 * 1000 / CON_N,
        CON_N,
    );

    // ── Leg 5: the WM's scaled composite (`env.win_blit`) ────────────────────
    // For a GUI window this is the WM's only per-frame *graphics* cost, and the
    // one number the frame budget needs.  Measured against a surface attached to
    // the WM's own task slot: the WM never calls `fb_blit` (it draws with
    // `fb_rect`/`fb_text`), so the attach is inert for its own output and the
    // source stays zero-filled — `blit_scaled_nearest` does not branch on pixel
    // content, so the timings are representative of the destination pixel count,
    // which is all the budget cares about.  256×240 is the NES surface.
    // Scales are the whole surface at 1×/2×/3× (3× is 768×720 — it fits exactly).
    const BLIT_N: i32 = 100;
    let me = unsafe { task_self() };
    let surf = if me >= 0 {
        unsafe { win_attach(me, 256, 240) }
    } else {
        -1
    };
    if surf < 0 {
        unsafe {
            print(b"win_blit: skipped (no task slot - run via task-run)\n".as_ptr() as i32, 50);
        }
    } else {
        for &(scale, dw, dh) in &[(1i32, 256i32, 240i32), (2, 512, 480), (3, 768, 720)] {
            let t = unsafe { uptime_ms() };
            for _ in 0..BLIT_N {
                unsafe { win_blit(surf, 0, 0, dw, dh) };
                unsafe { sleep_ms(0) };
            }
            let e = unsafe { uptime_ms() };
            unsafe {
                print(b"win_blit ".as_ptr() as i32, 9);
                print_int(scale);
                print(b"x ".as_ptr() as i32, 2);
                print_int((e - t) as i32 * 1000 / BLIT_N);
                print(b" us/op over ".as_ptr() as i32, b" us/op over ".len() as i32);
                print_int(BLIT_N);
                print(b"  256x240 -> ".as_ptr() as i32, 14);
                print_int(dw);
                print(b"x".as_ptr() as i32, 1);
                print_int(dh);
                print(b"\n".as_ptr() as i32, 1);
            }
        }
    }

    // ── Leg 6: the 8-task round ───────────────────────────────────────────────
    // (a) The yield round-trip a cooperative task sees with N runnable peers —
    // the scheduler's round cost, which bounds the WM's frame rate.  Baseline is
    // one task (the WM itself); then `MAX_WINDOWS - 1` idle tasks are spawned
    // (`kbdtest` loops on `input_next` + `yield`, so it is always runnable).
    // (b) The WM's own per-frame poll block at that load: console drain (8 bound
    // windows) + the `task_list` scan + focus sync + surface poll.
    const YIELD_N: i32 = 300;
    const POLL_N: i32 = 200;
    let t8 = unsafe { uptime_ms() };
    for _ in 0..YIELD_N {
        unsafe { sleep_ms(0) };
    }
    let t9 = unsafe { uptime_ms() };
    leg(b"yield round 1task", (t9 - t8) as i32 * 1000 / YIELD_N, YIELD_N);

    let mut spawned = [0i32; MAX_WINDOWS];
    let mut n_sp = 0usize;
    for _ in 0..(MAX_WINDOWS as i32 - 1) {
        let h = unsafe { task_spawn(b"kbdtest".as_ptr() as i32, 7, 0, 0, 1) };
        if h < 0 {
            break;
        }
        spawned[n_sp] = h;
        n_sp += 1;
    }
    // Bind a console window to each, so the drain leg has real work.
    for k in 0..n_sp {
        s.add_icon(b"kbdtest");
        s.complete_spawn(PERF_ICON_NAMES.len() + k, spawned[k]);
    }
    let t10 = unsafe { uptime_ms() };
    for _ in 0..YIELD_N {
        unsafe { sleep_ms(0) };
    }
    let t11 = unsafe { uptime_ms() };
    leg(
        b"yield round 8tasks",
        (t11 - t10) as i32 * 1000 / YIELD_N,
        YIELD_N,
    );

    let t12 = unsafe { uptime_ms() };
    for _ in 0..POLL_N {
        drain_consoles(&mut s);
        scan_tasks(&mut s);
        sync_focus(&s);
        sync_gui_frames(&mut s);
        unsafe { sleep_ms(0) };
    }
    let t13 = unsafe { uptime_ms() };
    leg(
        b"poll block 8tasks",
        (t13 - t12) as i32 * 1000 / POLL_N,
        POLL_N,
    );

    // Clean up: leave the shell a machine with nothing spinning.
    for k in 0..n_sp {
        unsafe { task_kill(spawned[k]) };
    }
}

// ── Main loop ──────────────────────────────────────────────────────────────────

#[no_mangle]
pub extern "C" fn main() {
    let dims = unsafe { fb_dims() };
    let w = (dims & 0xFFFF) as i32;
    let h = ((dims >> 32) & 0xFFFF) as i32;
    if w <= 0 || h <= 0 {
        return; // no framebuffer — nothing to draw
    }
    // Exclusive screen ownership (GUI mode).  If another task already holds
    // the screen, we can't draw, so exit cleanly — but say so first.  GUI mode
    // mutes the kernel's *VGA text*, not the serial console, so this line is
    // visible exactly when it matters: a stranded `GUI_TASK_SLOT` (the
    // Sprint-4 anomaly, where every later `wm …` died here in silence).
    if unsafe { gui_acquire() } != 0 {
        let msg = b"wm: gui_acquire failed - screen already owned\n";
        unsafe { print(msg.as_ptr() as i32, msg.len() as i32) };
        return;
    }

    let mode = arg_mode();
    if mode == Layout::Selftest {
        selftest(w, h);
        return; // GUI auto-release brings the shell back
    }
    if mode == Layout::Perf {
        perf(w, h);
        return; // GUI auto-release brings the shell back
    }
    if mode == Layout::De {
        de_selftest(w, h);
        return; // GUI auto-release brings the shell back
    }

    let mut state = WmState::new(w, h);
    state.layout(mode);
    discover_icons(&mut state); // DE epic: one icon per `.wasm` app on disk
    // E6: publish the theme's palette before the first frame (the static
    // already holds Classic; this keeps the two in step by construction).
    unsafe { draw::PAL = state.settings.theme().palette() };
    paint_all(&mut state);
    // Present the opening frame: draws went to the back buffer (GUI mode), so
    // without this the desktop would not appear until the first damage redraw.
    unsafe { fb_present() };

    // Damage-only redraw: GUI mode already protects the framebuffer from the
    // kernel's text path, so idle frames cost nothing and the screen never
    // flickers.  (A periodic full repaint was tried here; erasing the whole
    // framebuffer to redraw it produced 4 Hz flicker windows — the damage
    // model below is the plan's design.)
    loop {
        let ms = unsafe { mouse_state() };
        let (pressed, released, moved) = state.update_cursor(ms);

        // Button edges drive the window state machine; motion moves the
        // grabbed window while the left button is held.
        if released & BTN_LEFT != 0 {
            state.release();
        }
        if pressed & BTN_LEFT != 0 {
            state.press(state.cursor.x, state.cursor.y);
        } else if state.drag_id != NO_DRAG
            || state.resize_id != NO_DRAG
            || state.open_menu != MENU_NONE
        {
            // Plain motion also feeds the menu hover highlight; move_to
            // internally dispatches menu-hover / drag / resize.
            state.move_to(state.cursor.x, state.cursor.y);
        }

        // DE epic (Sprint 4): hand the frame's mouse events to the focused app
        // (window-local coordinates).  Runs after the WM's own state machine so
        // a press that landed on chrome — or opened a menu — is already
        // reflected in `input_target` and is not also delivered to the app.
        deliver_mouse(&state, moved, pressed, released);

        // DE epic (Sprint 1): execute pending launch/kill intents via host fns.
        // The core records the intent (pure); this is the host half of the
        // core/lib split — `task_spawn` then `complete_spawn` opens the bound
        // window (or the launch-failed alert).
        // E9 sprint 4: the Files window's name-keyed intent first — an icon
        // index can't name a path-qualified row anymore (icons are
        // manifest-limited), and the two intents never coexist.
        if let Some(sn) = state.take_spawn_name() {
            let handle = unsafe { task_spawn(sn.buf.as_ptr() as i32, sn.len as i32, 0, 0, 1) };
            state.complete_spawn_name(sn.bytes(), handle);
        } else if let Some(icon) = state.take_spawn() {
            let mut nbuf = [0u8; 32];
            let nlen = {
                let name = state
                    .icons
                    .get(icon)
                    .and_then(|o| o.as_ref())
                    .map(|ic| ic.name())
                    .unwrap_or(&[]);
                let n = name.len().min(nbuf.len());
                nbuf[..n].copy_from_slice(&name[..n]);
                n
            };
            // flags bit0 = enable console capture (Sprint 2 console windows).
            let handle = unsafe { task_spawn(nbuf.as_ptr() as i32, nlen as i32, 0, 0, 1) };
            state.complete_spawn(icon, handle);
            // E4 epic (Sprint 4): **no GUI table lookup here.**  The DE epic's
            // Sprint-3 path attached a surface at launch for apps named in a
            // hardcoded `GUI_APPS` const, which made adding a framebuffer app a
            // WM source edit.  Apps now declare their own window with
            // `env.win_open`, and `discover_gui` (each frame) promotes their
            // window when `env.win_list` reports it — so GUI-ness is declared by
            // the app, not looked up by name.  Every spawned task keeps its
            // Sprint-2 console window until then; a console app never declares
            // and stays a terminal for good.
            let _ = handle;
        }
        if let Some(handle) = state.take_kill() {
            unsafe { task_kill(handle as i32) };
        }
        // E6 (plan 6.14): File ▸ Refresh Icons — rebuild the icon grid from
        // the FAT root so apps added since boot appear without a reboot.
        if state.take_icon_refresh() {
            state.clear_icons();
            discover_icons(&mut state);
        }
        // E6 (plan 6.3): the file-manager window re-reads the FAT root when it
        // opens (the `files_refresh` intent `open_files` records).
        if state.take_files_refresh() {
            sync_files(&mut state);
        }

        // E6 epic: execute a confirmed power intent (the Apple menu's alerts).
        // Neither host fn returns — the machine halts (shutdown) or resets
        // (reboot); the serial line is the last word if it somehow doesn't.
        if let Some(act) = state.take_power() {
            let msg: &[u8] = match act {
                wm_core::PowerAction::Shutdown => b"wm: shutting down\n",
                wm_core::PowerAction::Restart => b"wm: restarting\n",
            };
            unsafe { print(msg.as_ptr() as i32, msg.len() as i32) };
            match act {
                wm_core::PowerAction::Shutdown => unsafe { shutdown() },
                wm_core::PowerAction::Restart => unsafe { reboot() },
            }
        }

        // DE epic (Sprint 2): drain console rings into scrollbacks, stamp exit
        // banners for tasks that dropped out of `task_list`, and mirror focus
        // onto the kernel's keyboard router.  DE epic (Sprint 5): that same
        // `task_list` snapshot also feeds the task manager's rows.
        drain_consoles(&mut state);
        scan_tasks(&mut state);
        // E4 epic (Sprint 4): window discovery — promote any task that declared
        // its own window (`env.win_open`) to a GUI window.  Apps absent from
        // the old hardcoded table get windowed with no WM source edit.
        discover_gui(&mut state);
        sync_focus(&state);
        // DE epic (Sprint 3): poll GUI surface versions — a new app frame lives
        // in the surface, not the framebuffer, so damage the window to force a
        // re-composite.
        sync_gui_frames(&mut state);
        // E6: settings window — push kernel-side values, refresh its display
        // rows.  Then republish the palette: a theme change lands mid-frame (a
        // settings press), and this frame's damage redraw must use the new one.
        sync_settings(&mut state);
        unsafe { draw::PAL = state.settings.theme().palette() };

        if !state.dirty.is_empty() {
            // Damage redraw: restore each dirty rect's underlying desktop /
            // menu-bar / icon content, then repaint the window layer and cursor.
            // The bounding box of the dirty set is what actually changed; the
            // present below copies only that, not the whole frame.
            let bbox = state.dirty.bounding_box();
            let n = state.dirty.len();
            for i in 0..n {
                if let Some(r) = state.dirty.get(i) {
                    restore_rect(r, w, h, &state);
                }
            }
            state.dirty.clear();
            paint_windows(&state);
            draw_menu(&state);
            draw_alert(&state);
            draw_cursor(&state.cursor, state.cursor_shape_at(state.cursor.x, state.cursor.y));
            // Present the changed region only.  The kernel double buffers the
            // display for the GUI owner, so this is a back->front copy of the
            // bbox and the scanout only ever sees whole frames — no partial-
            // damage flash while the mouse moves or a window resizes.
            unsafe { fb_present_area(bbox.x, bbox.y, bbox.w, bbox.h) };
        }

        unsafe { sleep_ms(0) }; // cooperative yield — the NES frame-loop pattern
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    // Trap; the kernel surfaces the failed task as "[task N] error: ...".
    core::arch::wasm32::unreachable()
}