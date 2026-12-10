//! WM — a System 1.0-style window manager (WM epic).
//!
//! A userland WASM task that exclusively owns the screen ("GUI mode"): it
//! draws a desktop pattern, a menu-bar strip, and a cursor arrow that follows
//! the PS/2 mouse.  Sprint 1 is "first pixels"; windows, dragging, resize,
//! menus and alerts land in Sprints 2–5.  Pure state lives in `core.rs`
//! (host-testable); this file is the host-I/O + main loop.
#![no_std]
// Sprint 1 lands the WM scaffold (window list, button-mask constants, cursor
// plumbing) that Sprints 2–5 fill in; until then those items are intentionally
// unused.
#![allow(dead_code)]

// `core.rs` is aliased to `wm_core` so the module name doesn't collide with
// the `core` crate (needed here for the panic handler and wasm intrinsics).
#[path = "core.rs"]
mod wm_core;

use wm_core::{Cursor, MENUBAR_H, Rect, WmState, CURSOR_SCALE};

// ── Host function imports ──────────────────────────────────────────────────────
extern "C" {
    fn gui_acquire() -> i32;
    fn mouse_state() -> i64;
    fn fb_dims() -> i64;
    fn fb_rect(x: i32, y: i32, w: i32, h: i32, rgb: i32);
    fn fb_text(x: i32, y: i32, ptr: i32, len: i32, fg: i32, bg: i32, scale: i32);
    fn sleep_ms(ms: i32);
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
/// Menu-text scale (16 px glyphs, readable at 720p in a 24 px bar).
const MENU_SCALE: i32 = 2;

/// Cursor arrow: 8 wide × 11 tall, bit 7 = leftmost pixel.  A wedge pointing
/// up-left (the classic pointer head); rows 8–10 are headroom for a tail.
const CURSOR_ARROW: [u8; 11] = [
    0x80, 0xC0, 0xE0, 0xF0, 0xF8, 0xFC, 0xFE, 0xFF, 0x00, 0x00, 0x00,
];

/// Apple-menu glyph placeholder — an 8×8 blob (Sprint 4 replaces it with a
/// real, working menu).
const APPLE_GLYPH: [u8; 8] = [
    0x1C, 0x3E, 0x7F, 0xFF, 0xFF, 0x7F, 0x3E, 0x1C,
];

// ── Drawing ────────────────────────────────────────────────────────────────────

/// Fill the whole screen with the desktop color.
fn draw_desktop(w: i32, h: i32) {
    unsafe { fb_rect(0, 0, w, h, DESKTOP_GRAY as i32) };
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

/// Menu-bar strip: dark background + placeholder items (apple glyph, File,
/// Edit).  Non-functional until Sprint 4.
fn draw_menubar(w: i32) {
    unsafe { fb_rect(0, 0, w, MENUBAR_H, MENUBAR_BG as i32) };
    let ty = (MENUBAR_H - 8 * MENU_SCALE) / 2; // center 16 px text in the 24 px bar
    draw_bitmap(8, ty, &APPLE_GLYPH, MENU_SCALE, MENUBAR_FG);
    unsafe {
        fb_text(32, ty, b"File".as_ptr() as i32, 4, MENUBAR_FG as i32, MENUBAR_BG as i32, MENU_SCALE);
        fb_text(112, ty, b"Edit".as_ptr() as i32, 4, MENUBAR_FG as i32, MENUBAR_BG as i32, MENU_SCALE);
    }
}

/// Cursor arrow at the given position.
fn draw_cursor(c: &Cursor) {
    draw_bitmap(c.x, c.y, &CURSOR_ARROW, CURSOR_SCALE, CURSOR_COLOR);
}

/// Restore whatever was underneath a dirty rect: gray desktop below the menu
/// bar, and the menu-bar strip (idempotent full redraw) if the rect touches it.
fn restore_rect(r: Rect, w: i32, h: i32) {
    let r = match r.clipped(w, h) {
        Some(r) => r,
        None => return,
    };
    let desk_top = r.y.max(MENUBAR_H);
    if r.bottom() > desk_top {
        unsafe { fb_rect(r.x, desk_top, r.w, r.bottom() - desk_top, DESKTOP_GRAY as i32) };
    }
    if r.y < MENUBAR_H {
        draw_menubar(w);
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
    // the screen, we can't draw, so exit cleanly.
    if unsafe { gui_acquire() } != 0 {
        return;
    }

    let mut state = WmState::new(w, h);
    draw_desktop(w, h);
    draw_menubar(w);
    draw_cursor(&state.cursor);

    // Damage-only redraw: GUI mode already protects the framebuffer from the
    // kernel's text path, so idle frames cost nothing and the screen never
    // flickers.  (A periodic full repaint was tried here; erasing the whole
    // framebuffer to redraw it produced 4 Hz flicker windows — the damage
    // model below is the plan's design.)
    loop {
        let ms = unsafe { mouse_state() };
        state.update_cursor(ms);

        if !state.dirty.is_empty() {
            // Damage redraw: restore each dirty rect's underlying content,
            // then draw the cursor at its new position.
            let n = state.dirty.len();
            for i in 0..n {
                if let Some(r) = state.dirty.get(i) {
                    restore_rect(r, w, h);
                }
            }
            state.dirty.clear();
            draw_cursor(&state.cursor);
        }

        unsafe { sleep_ms(0) }; // cooperative yield — the NES frame-loop pattern
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    // Trap; the kernel surfaces the failed task as "[task N] error: ...".
    core::arch::wasm32::unreachable()
}