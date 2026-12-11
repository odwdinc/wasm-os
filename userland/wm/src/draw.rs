//! Window chrome drawing (WM epic, Sprint 2).
//!
//! System-1 style: 1 px black border, 24 px title bar with close box (left)
//! and zoom box (right, toggles maximize/restore), centred title, white
//! content area with the window's name.  Immediate mode via `fb_rect`/`fb_text` only.
//! (The optional 2 px drop shadow is a stretch item — skipped.)
use crate::wm_core::{fmt_u32, Window, TITLEBAR_H};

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

/// Draw one window (chrome + title + name).  Call in back-to-front order.
pub fn draw_window(win: &Window) {
    let (x, y, w, h) = (win.x, win.y, win.w, win.h);
    unsafe {
        // Border: black frame, white interior.
        fb_rect(x, y, w, h, WIN_LINE as i32);
        fb_rect(x + 1, y + 1, w - 2, h - 2, WIN_BG as i32);
        // Separator under the title bar.
        fb_rect(x + 1, y + TITLEBAR_H - 1, w - 2, 1, WIN_LINE as i32);
        // Close box (left) and zoom box (right): black ring, white centre.
        let cb = win.close_box();
        fb_rect(cb.x, cb.y, cb.w, cb.h, WIN_LINE as i32);
        fb_rect(cb.x + 2, cb.y + 2, cb.w - 4, cb.h - 4, WIN_BG as i32);
        let zb = win.zoom_box();
        fb_rect(zb.x, zb.y, zb.w, zb.h, WIN_LINE as i32);
        fb_rect(zb.x + 2, zb.y + 2, zb.w - 4, zb.h - 4, WIN_BG as i32);
        // Title centred in the bar (8 px glyphs, scale 1, 24 px bar).
        let t = win.title();
        if !t.is_empty() {
            let tx = x + (w - t.len() as i32 * 8) / 2;
            fb_text(tx, y + 8, t.as_ptr() as i32, t.len() as i32, WIN_FG as i32, WIN_BG as i32, 1);
        }
        // Content area.  Unbound (demo/cascade) windows show their name — the
        // WM-epic behaviour.  DE-epic app windows (task-bound) show a
        // "running / task N" placeholder until Sprint 2 (console output) or
        // Sprint 3 (GUI surface) replaces it.
        let cy = y + TITLEBAR_H + (h - TITLEBAR_H) / 2;
        match win.task {
            None => {
                if !t.is_empty() {
                    let tx = x + (w - t.len() as i32 * 8) / 2;
                    fb_text(tx, cy - 4, t.as_ptr() as i32, t.len() as i32, WIN_FG as i32, WIN_BG as i32, 1);
                }
            }
            Some(task) => {
                let run = b"running";
                let tx = x + (w - run.len() as i32 * 8) / 2;
                fb_text(tx, cy - 14, run.as_ptr() as i32, run.len() as i32, WIN_FG as i32, WIN_BG as i32, 1);
                // "task N" — static prefix + the decimal handle, no allocator.
                let mut buf = [0u8; 20];
                buf[..5].copy_from_slice(b"task ");
                let mut num = [0u8; 12];
                let nlen = fmt_u32(&mut num, task);
                buf[5..5 + nlen].copy_from_slice(&num[..nlen]);
                let total = 5 + nlen;
                let tx = x + (w - total as i32 * 8) / 2;
                fb_text(tx, cy + 2, buf.as_ptr() as i32, total as i32, WIN_FG as i32, WIN_BG as i32, 1);
            }
        }
    }
}