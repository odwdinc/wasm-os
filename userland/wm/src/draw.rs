//! Window chrome drawing (WM epic, Sprint 2; console view from DE epic,
//! Sprint 2).
//!
//! System-1 style: 1 px black border, 24 px title bar with close box (left)
//! and zoom box (right, toggles maximize/restore), centred title.  A focused
//! window's title bar is shaded grey.  Unbound windows show their name;
//! task-bound (console) windows render a black terminal — scrollback lines,
//! a block cursor, an inverted "process exited" banner, and ▲/▼ scroll
//! buttons.  Immediate mode via `fb_rect`/`fb_text` only.
//! (The optional 2 px drop shadow is a stretch item — skipped.)
use crate::wm_core::{format_exit_banner, ConsoleView, GuiView, Window, LINE_MAX, TITLEBAR_H};

extern "C" {
    fn fb_rect(x: i32, y: i32, w: i32, h: i32, rgb: i32);
    fn fb_text(x: i32, y: i32, ptr: i32, len: i32, fg: i32, bg: i32, scale: i32);
}

/// Border / box ring — black.
pub const WIN_LINE: u32 = 0x00_00_00;
/// Title bar and content — white.
pub const WIN_BG: u32 = 0xFF_FF_FF;
/// Title and name text — black on white.
pub const WIN_FG: u32 = 0x00_00_00;
/// Focused window's title bar — 50 % grey (white when unfocused).
pub const FOCUS_BAR: u32 = 0x80_80_80;
/// Console terminal — light-grey text on black.
pub const CON_BG: u32 = 0x00_00_00;
pub const CON_FG: u32 = 0xC0_C0_C0;
/// Scroll-button fill — dark grey with a white glyph.
pub const BTN_BG: u32 = 0x55_55_55;
/// Left padding (px) of console text inside the text area.
pub const CON_PAD: i32 = 4;

/// Draw one window (chrome + content).  Call in back-to-front order.
/// `con` is the window's console scrollback (task-bound windows only);
/// `gui` is the window's GUI surface state (DE epic, Sprint 3) — `Some` wins
/// over `con`, since a GUI window renders neither scrollback nor its name;
/// `focused` shades the title bar (DE epic, Sprint 2).
pub fn draw_window(win: &Window, con: Option<&ConsoleView>, gui: Option<&GuiView>, focused: bool) {
    let (x, y, w, h) = (win.x, win.y, win.w, win.h);
    unsafe {
        // Border: black frame, white interior.
        fb_rect(x, y, w, h, WIN_LINE as i32);
        fb_rect(x + 1, y + 1, w - 2, h - 2, WIN_BG as i32);
        // Title bar (drag handle): shaded grey when focused.
        let bar = if focused { FOCUS_BAR } else { WIN_BG };
        fb_rect(x + 1, y + 1, w - 2, TITLEBAR_H - 1, bar as i32);
        // Separator under the title bar.
        fb_rect(x + 1, y + TITLEBAR_H - 1, w - 2, 1, WIN_LINE as i32);
        // Close box (left) and zoom box (right): black ring, bar-coloured centre.
        let cb = win.close_box();
        fb_rect(cb.x, cb.y, cb.w, cb.h, WIN_LINE as i32);
        fb_rect(cb.x + 2, cb.y + 2, cb.w - 4, cb.h - 4, bar as i32);
        let zb = win.zoom_box();
        fb_rect(zb.x, zb.y, zb.w, zb.h, WIN_LINE as i32);
        fb_rect(zb.x + 2, zb.y + 2, zb.w - 4, zb.h - 4, bar as i32);
        // Title centred in the bar (8 px glyphs, scale 1, 24 px bar).
        let t = win.title();
        if !t.is_empty() {
            let tx = x + (w - t.len() as i32 * 8) / 2;
            fb_text(tx, y + 8, t.as_ptr() as i32, t.len() as i32, WIN_FG as i32, bar as i32, 1);
        }
        match (gui, con) {
            // GUI surface window (DE epic, Sprint 3): the content area is the
            // letterbox surround while the app runs, and the exit banner once
            // its task has died.
            (Some(g), _) => draw_gui(win, g),
            // Unbound (demo/cascade) window: the name, centred — the WM-epic
            // behaviour.  Task-bound windows get the console view below.
            (None, None) => {
                let cy = y + TITLEBAR_H + (h - TITLEBAR_H) / 2;
                if !t.is_empty() {
                    let tx = x + (w - t.len() as i32 * 8) / 2;
                    fb_text(tx, cy - 4, t.as_ptr() as i32, t.len() as i32, WIN_FG as i32, WIN_BG as i32, 1);
                }
            }
            (None, Some(con)) => draw_console(win, con),
        }
    }
}

/// GUI window content (DE epic, Sprint 3).  While the app runs the content
/// area is the letterbox surround — `lib.rs` composites the app's frame into
/// the aspect-correct sub-rect via `env.win_blit`.  Once the bound task has
/// died the kernel has detached the surface, so there are no pixels left: the
/// content shows the same centred exit banner a console window gets.
fn draw_gui(win: &Window, g: &GuiView) {
    unsafe {
        let c = win.content();
        if !g.exited {
            fb_rect(c.x, c.y, c.w, c.h, CON_BG as i32);
            return;
        }
        fb_rect(c.x, c.y, c.w, c.h, WIN_BG as i32);
        let mut buf = [0u8; LINE_MAX];
        let n = format_exit_banner(&mut buf, g.exit_code);
        // `fb_text` clips to the *screen* only, so an over-long banner would
        // paint past the window — clamp to what fits (the console path does the
        // same).  A content area narrower than one glyph renders nothing.
        let avail = ((c.w / 8).max(0)) as usize;
        let n = n.min(avail);
        if n == 0 {
            return;
        }
        let row = 8; // 8×8 font, scale 1
        let x = c.x + (c.w - n as i32 * row) / 2;
        let y = c.y + (c.h - row) / 2;
        fb_text(x, y, buf.as_ptr() as i32, n as i32, WIN_FG as i32, WIN_BG as i32, 1);
    }
}

/// Console terminal view: black background, bottom-aligned scrollback lines,
/// a block cursor on the live line, an inverted exit banner, and the ▲/▼
/// scroll-button strip at the bottom.
fn draw_console(win: &Window, con: &ConsoleView) {
    unsafe {
        let c = win.content();
        // Black terminal background (text area + button strip).
        fb_rect(c.x, c.y, c.w, c.h, CON_BG as i32);
        let ta = win.console_text_area();
        let row = 8; // 8×8 font, scale 1
        let vis = (ta.h / row) as u32;
        // Characters that fit on one line inside the text area.  `fb_text`
        // clips to the *screen* only, so without this an over-long line paints
        // straight over the desktop past the window's right edge.
        let avail = (((ta.right() - ta.x - CON_PAD) / row).max(0)) as usize;

        // Scrollback lines — terminal-style: output starts at the top and the
        // view scrolls once it passes the bottom.  With `scroll == 0` the view
        // ends at the newest line; scrolling up reveals history.  The exit
        // banner (last line once `exited`) renders inverted.
        if con.count > 0 && vis > 0 {
            let bottom = con.count - 1 - con.scroll.min(con.count - 1);
            let top = bottom.saturating_sub(vis - 1);
            let mut j = top;
            let mut yy = ta.y;
            loop {
                if let Some(line) = con.line_at(j) {
                    let (fg, bg) = if con.exited && j == con.count - 1 {
                        (CON_BG as i32, WIN_BG as i32) // banner: black on white
                    } else {
                        (CON_FG as i32, CON_BG as i32)
                    };
                    let txt = line.text();
                    let n = txt.len().min(avail);
                    fb_text(ta.x + CON_PAD, yy, txt.as_ptr() as i32, n as i32, fg, bg, 1);
                }
                if j == bottom {
                    break;
                }
                j += 1;
                yy += row;
            }
        }

        // Block cursor — live terminals only (not exited, not scrolled up).
        let mut have_cur = false;
        let mut cur_x = ta.x + 4;
        let mut cur_y = ta.y;
        if !con.exited && con.scroll == 0 {
            have_cur = true;
            if con.partial_len > 0 && con.count < vis {
                // In-progress line below the last complete one.
                let yy = ta.y + con.count as i32 * row;
                let n = (con.partial_len as usize).min(avail) as u8;
                fb_text(
                    ta.x + CON_PAD,
                    yy,
                    con.partial.as_ptr() as i32,
                    n as i32,
                    CON_FG as i32,
                    CON_BG as i32,
                    1,
                );
                cur_x = ta.x + CON_PAD + n as i32 * row;
                cur_y = yy;
            } else if con.count > 0 {
                // After the newest line (bottom of the visible window).
                let last = con.line_at(con.count - 1).map_or(0u8, |l| l.len);
                cur_x = ta.x + CON_PAD + last as i32 * row;
                cur_y = ta.y + (con.count.min(vis) - 1) as i32 * row;
            }
            // else: empty terminal — cursor at the top-left (defaults above).
        }
        if have_cur {
            // Clamp inside the text area so a long line can't bleed out.
            let cx = cur_x.min(ta.right() - row);
            fb_rect(cx, cur_y, row, row, CON_FG as i32);
        }

        // Scroll buttons: "^" up, "v" down — grey fill, white glyph.
        let ub = win.scroll_up_btn();
        let db = win.scroll_down_btn();
        fb_rect(ub.x, ub.y, ub.w, ub.h, BTN_BG as i32);
        fb_rect(db.x, db.y, db.w, db.h, BTN_BG as i32);
        let up = b"^";
        let dn = b"v";
        fb_text(ub.x + 2, ub.y + 2, up.as_ptr() as i32, 1, WIN_BG as i32, BTN_BG as i32, 1);
        fb_text(db.x + 2, db.y + 2, dn.as_ptr() as i32, 1, WIN_BG as i32, BTN_BG as i32, 1);
    }
}