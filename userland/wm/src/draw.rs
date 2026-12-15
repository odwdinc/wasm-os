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
use crate::wm_core::{
    format_exit_banner, fmt_u32, letterbox_rect, theme_name, ConsoleView, FilesView, GuiView,
    Palette, Rect, SettingsView, TaskManagerView, Theme, Window, FOCUS_NONE, LINE_MAX, ST_CLOCK,
    ST_MOUSE, ST_PATTERN, ST_REPEAT, ST_ROWS, ST_THEME, ST_VOLUME, ST_ROW_H, TITLEBAR_H,
    TM_COL_ID, TM_COL_NAME, TM_COL_STATE, TM_COL_UP, TM_COL_WIN, TM_HDR_H, TM_HEADERS, TM_ROW_H,
    st_minus_btn, st_plus_btn, st_row_rect, st_toggle_btn, tm_kill_btn, tm_refresh_btn, tm_row_rect,
    FL_NAME_PAD, FL_NAME_MAX, FL_ROW_H, FL_SIZE_PAD, FL_HDR_H, fl_row_rect,
};

extern "C" {
    fn fb_rect(x: i32, y: i32, w: i32, h: i32, rgb: i32);
    fn fb_text(x: i32, y: i32, ptr: i32, len: i32, fg: i32, bg: i32, scale: i32);
}

/// The palette every draw site reads (E6 themes).  `lib.rs` sets it once per
/// frame from the settings' theme before any drawing; single-threaded wasm, and
/// the whole draw path is already `unsafe`.  Initialized to Classic so a draw
/// before the first frame still renders the pre-E6 look.
pub static mut PAL: Palette = Theme::Classic.palette();

// The constants below are the **Classic** palette values, kept because the
// selftests assert golden pixels against them and the default theme *is*
// Classic — they must not drift from `Theme::Classic::palette()`.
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
/// `tm` is the task-list model of a **system** window (DE epic, Sprint 5) and
/// `settings` the control model of a **settings** window (E6 epic) — both win
/// over `con`/`gui`, since neither is ever a console or GUI window;
/// `focused` shades the title bar (DE epic, Sprint 2).
pub fn draw_window(
    win: &Window,
    con: Option<&ConsoleView>,
    gui: Option<&GuiView>,
    tm: Option<&TaskManagerView>,
    settings: Option<&SettingsView>,
    files: Option<&FilesView>,
    focused: bool,
) {
    let (x, y, w, h) = (win.x, win.y, win.w, win.h);
    unsafe {
        // Border: black frame, white interior.
        fb_rect(x, y, w, h, PAL.win_line as i32);
        fb_rect(x + 1, y + 1, w - 2, h - 2, PAL.win_bg as i32);
        // Title bar (drag handle): shaded grey when focused.
        let bar = if focused { PAL.focus_bar } else { PAL.win_bg };
        fb_rect(x + 1, y + 1, w - 2, TITLEBAR_H - 1, bar as i32);
        // Separator under the title bar.
        fb_rect(x + 1, y + TITLEBAR_H - 1, w - 2, 1, PAL.win_line as i32);
        // Close box (left) and zoom box (right): black ring, bar-coloured centre.
        let cb = win.close_box();
        fb_rect(cb.x, cb.y, cb.w, cb.h, PAL.win_line as i32);
        fb_rect(cb.x + 2, cb.y + 2, cb.w - 4, cb.h - 4, bar as i32);
        let zb = win.zoom_box();
        fb_rect(zb.x, zb.y, zb.w, zb.h, PAL.win_line as i32);
        fb_rect(zb.x + 2, zb.y + 2, zb.w - 4, zb.h - 4, bar as i32);
        // Minimize box (E6 6.4): same ring + centre as the others, plus a dash
        // glyph — without it the two right-hand boxes are indistinguishable.
        // Only on windows that can be restored (see `Window::can_minimize`).
        if win.can_minimize() {
            let mb = win.min_box();
            fb_rect(mb.x, mb.y, mb.w, mb.h, PAL.win_line as i32);
            fb_rect(mb.x + 2, mb.y + 2, mb.w - 4, mb.h - 4, bar as i32);
            fb_rect(mb.x + 3, mb.y + 7, mb.w - 6, 2, PAL.win_line as i32);
        }
        // Title centred in the bar (8 px glyphs, scale 1, 24 px bar).
        let t = win.title();
        if !t.is_empty() {
            let tx = x + (w - t.len() as i32 * 8) / 2;
            fb_text(tx, y + 8, t.as_ptr() as i32, t.len() as i32, PAL.win_fg as i32, bar as i32, 1);
        }
        if let Some(tm) = tm {
            // System window (DE epic, Sprint 5): the task list.
            draw_task_manager(win, tm);
        } else if let Some(st) = settings {
            // Settings window (E6 epic): the control rows.
            draw_settings(win, st);
        } else if let Some(f) = files {
            // File manager (E6 plan 6.3): the FAT listing.
            draw_files(win, f);
        } else {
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
                        fb_text(tx, cy - 4, t.as_ptr() as i32, t.len() as i32, PAL.win_fg as i32, PAL.win_bg as i32, 1);
                    }
                }
                (None, Some(con)) => draw_console(win, con),
            }
        }
    }
}

/// A minimized window's collapsed title bar, docked at the bottom of the
/// screen (E6 6.4): the title-bar chrome without the boxes — the whole bar is
/// the restore button ([`HitRegion::DockBar`]), so no per-box hit geometry
/// lives here.  Never shaded: focus drops when a window minimizes.
pub fn draw_dock_bar(win: &Window, r: Rect) {
    unsafe {
        fb_rect(r.x, r.y, r.w, r.h, PAL.win_line as i32);
        fb_rect(r.x + 1, r.y + 1, r.w - 2, r.h - 2, PAL.win_bg as i32);
        let t = win.title();
        if !t.is_empty() {
            let tx = r.x + (r.w - t.len() as i32 * 8) / 2;
            fb_text(tx, r.y + 8, t.as_ptr() as i32, t.len() as i32, PAL.win_fg as i32, PAL.win_bg as i32, 1);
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
            // Letterbox surround only.  The composited sub-rect is left
            // untouched so `win_blit` — called immediately after by
            // `paint_windows` — overwrites the app's frame in place.  Erasing
            // it to black here would flash black over the frame on a
            // single-buffered display: once per surface update *and* once per
            // cursor move, because the damage path repaints every window.
            fill_letterbox_bars(c, letterbox_rect(c, g.native_w, g.native_h));
            return;
        }
        fb_rect(c.x, c.y, c.w, c.h, PAL.win_bg as i32);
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
        fb_text(x, y, buf.as_ptr() as i32, n as i32, PAL.win_fg as i32, PAL.win_bg as i32, 1);
    }
}

/// Fill the bars around an app's aspect-correct frame: `content` minus the
/// composited sub-rect `lb`.  The bars are always black, so on a steady frame
/// this is a no-op; it exists so the surround is defined before the first
/// composite and after a resize.  Deliberately does *not* touch the sub-rect —
/// see [`draw_gui`].
fn fill_letterbox_bars(c: Rect, lb: Rect) {
    unsafe {
        if lb.y > c.y {
            fb_rect(c.x, c.y, c.w, lb.y - c.y, PAL.con_bg as i32);
        }
        if c.bottom() > lb.bottom() {
            fb_rect(c.x, lb.bottom(), c.w, c.bottom() - lb.bottom(), PAL.con_bg as i32);
        }
        if lb.x > c.x {
            fb_rect(c.x, lb.y, lb.x - c.x, lb.h, PAL.con_bg as i32);
        }
        if c.right() > lb.right() {
            fb_rect(lb.right(), lb.y, c.right() - lb.right(), lb.h, PAL.con_bg as i32);
        }
    }
}

/// Console terminal view: black background, bottom-aligned scrollback lines,
/// a block cursor on the live line, an inverted exit banner, and the ▲/▼
/// scroll-button strip at the bottom.
fn draw_console(win: &Window, con: &ConsoleView) {
    unsafe {
        let c = win.content();
        // Black terminal background (text area + button strip).
        fb_rect(c.x, c.y, c.w, c.h, PAL.con_bg as i32);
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
                        (PAL.con_bg as i32, PAL.win_bg as i32) // banner: black on white
                    } else {
                        (PAL.con_fg as i32, PAL.con_bg as i32)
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
                    PAL.con_fg as i32,
                    PAL.con_bg as i32,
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
            fb_rect(cx, cur_y, row, row, PAL.con_fg as i32);
        }

        // Scroll buttons: "^" up, "v" down — grey fill, white glyph.
        let ub = win.scroll_up_btn();
        let db = win.scroll_down_btn();
        fb_rect(ub.x, ub.y, ub.w, ub.h, PAL.btn_bg as i32);
        fb_rect(db.x, db.y, db.w, db.h, PAL.btn_bg as i32);
        let up = b"^";
        let dn = b"v";
        fb_text(ub.x + 2, ub.y + 2, up.as_ptr() as i32, 1, PAL.win_bg as i32, PAL.btn_bg as i32, 1);
        fb_text(db.x + 2, db.y + 2, dn.as_ptr() as i32, 1, PAL.win_bg as i32, PAL.btn_bg as i32, 1);
    }
}
/// Task-manager window content (DE epic, Sprint 5): a column header over a
/// rule, one row per task (id · name · state · uptime · bound window), the
/// selected row inverted, and the Kill / Refresh button strip.  Immediate mode
/// via `fb_rect`/`fb_text` only, like every other view here.
///
/// Every rect comes from the `tm_*` geometry helpers, so what is drawn and what
/// [`Window::hit`] reports cannot disagree.
fn draw_task_manager(win: &Window, tm: &TaskManagerView) {
    unsafe {
        let c = win.content();
        // Header labels, then the rule under them.
        for &(label, col) in TM_HEADERS.iter() {
            fb_text(
                c.x + col,
                c.y + (TM_HDR_H - 8) / 2,
                label.as_ptr() as i32,
                label.len() as i32,
                PAL.win_fg as i32,
                PAL.win_bg as i32,
                1,
            );
        }
        fb_rect(c.x + 1, c.y + TM_HDR_H - 1, c.w - 2, 1, PAL.win_line as i32);

        let mut num = [0u8; 12];
        for i in 0..tm.n_rows {
            let row = match tm_row_rect(c, i) {
                Some(r) => r,
                None => break,
            };
            let t = &tm.rows[i as usize];
            // Selected row: inverted video (the System-1 highlight), inset by the
            // window's 1 px border exactly like the menu's hovered row.
            let (bg, fg) = if tm.selected == i {
                fb_rect(row.x + 1, row.y, row.w - 2, row.h, PAL.hi_bg as i32);
                (PAL.hi_bg as i32, PAL.hi_fg as i32)
            } else {
                (PAL.win_bg as i32, PAL.win_fg as i32)
            };
            let ty = row.y + (TM_ROW_H - 8) / 2;
            // ID — the engine pool handle (the currency task_kill uses).
            let n = fmt_u32(&mut num, t.handle);
            fb_text(row.x + TM_COL_ID, ty, num.as_ptr() as i32, n as i32, fg, bg, 1);
            // NAME — truncated to the column, never painted past it.
            let name = t.name();
            let nl = name.len().min(((TM_COL_STATE - TM_COL_NAME) / 8) as usize);
            fb_text(row.x + TM_COL_NAME, ty, name.as_ptr() as i32, nl as i32, fg, bg, 1);
            // STATE — ready / run / wait / sleep / exit.
            let st = t.state_name();
            fb_text(row.x + TM_COL_STATE, ty, st.as_ptr() as i32, st.len() as i32, fg, bg, 1);
            // UP s — the kernel reports milliseconds; the column shows seconds.
            let n = fmt_u32(&mut num, t.uptime / 1000);
            fb_text(row.x + TM_COL_UP, ty, num.as_ptr() as i32, n as i32, fg, bg, 1);
            // WIN — the bound window slot, or "-" for a task with no window.
            if t.win == FOCUS_NONE {
                fb_text(row.x + TM_COL_WIN, ty, b"-".as_ptr() as i32, 1, fg, bg, 1);
            } else {
                let n = fmt_u32(&mut num, t.win);
                fb_text(row.x + TM_COL_WIN, ty, num.as_ptr() as i32, n as i32, fg, bg, 1);
            }
        }

        // An empty list says so, rather than showing a blank panel.
        if tm.n_rows == 0 {
            let msg = b"no tasks";
            let tx = c.x + (c.w - msg.len() as i32 * 8) / 2;
            fb_text(
                tx,
                c.y + TM_HDR_H + TM_ROW_H,
                msg.as_ptr() as i32,
                msg.len() as i32,
                PAL.disabled_fg as i32,
                PAL.win_bg as i32,
                1,
            );
        }

        // Buttons: Kill is inverted while it has a target (the armed / default
        // look, as in an alert) and grey when it does not; Refresh is always a
        // plain button.
        let armed = tm.kill_target().is_some();
        draw_tm_button(
            tm_kill_btn(c),
            b"Kill",
            if armed { PAL.hi_bg } else { PAL.win_bg },
            if armed { PAL.hi_fg } else { PAL.disabled_fg },
        );
        draw_tm_button(tm_refresh_btn(c), b"Refresh", PAL.win_bg, PAL.win_fg);
    }
}

/// One task-manager button: 1 px black ring, filled interior, centred label.
/// Also the settings window's −/+ and toggle buttons (E6) — same look.
fn draw_tm_button(r: Rect, label: &[u8], fill: u32, fg: u32) {
    unsafe {
        fb_rect(r.x, r.y, r.w, r.h, PAL.win_line as i32);
        fb_rect(r.x + 1, r.y + 1, r.w - 2, r.h - 2, fill as i32);
        let tx = r.x + (r.w - label.len() as i32 * 8) / 2;
        let ty = r.y + (r.h - 8) / 2;
        fb_text(tx, ty, label.as_ptr() as i32, label.len() as i32, fg as i32, fill as i32, 1);
    }
}

/// Settings window content (E6 epic): one row per control — label left,
/// value right — with −/+ or toggle buttons on the editable rows and plain
/// text on the two display rows (clock, network).  Every rect comes from the
/// `st_*` geometry helpers, so what is drawn and what [`Window::hit`] reports
/// cannot disagree (the same discipline as the task manager).
/// File-manager window content (E6 plan 6.3): a header row ("NAME" over the
/// names, right-aligned "SIZE") and the FAT listing.  No selection state — a
/// row click launches `.wasm` apps and leaves every other row inert, so rows
/// never invert.  Names truncate to [`FL_NAME_MAX`] glyphs; sizes are decimal
/// bytes, right-aligned so the column reads top-down.
fn draw_files(win: &Window, f: &FilesView) {
    unsafe {
        let c = win.content();
        let hy = c.y + (FL_HDR_H - 8) / 2;
        fb_text(
            c.x + FL_NAME_PAD,
            hy,
            b"NAME".as_ptr() as i32,
            4,
            PAL.win_fg as i32,
            PAL.win_bg as i32,
            1,
        );
        fb_text(
            c.right() - FL_SIZE_PAD - 32,
            hy,
            b"SIZE".as_ptr() as i32,
            4,
            PAL.win_fg as i32,
            PAL.win_bg as i32,
            1,
        );
        fb_rect(c.x + 1, c.y + FL_HDR_H - 1, c.w - 2, 1, PAL.win_line as i32);
        let mut num = [0u8; 12];
        for i in 0..f.n_rows {
            let row = match fl_row_rect(c, i) {
                Some(r) => r,
                None => break,
            };
            let fr = &f.rows[i as usize];
            let ty = row.y + (FL_ROW_H - 8) / 2;
            let name = fr.name();
            let n = name.len().min(FL_NAME_MAX);
            fb_text(
                row.x + FL_NAME_PAD,
                ty,
                name.as_ptr() as i32,
                n as i32,
                PAL.win_fg as i32,
                PAL.win_bg as i32,
                1,
            );
            let len = fmt_u32(&mut num, fr.size);
            fb_text(
                row.right() - FL_SIZE_PAD - len as i32 * 8,
                ty,
                num.as_ptr() as i32,
                len as i32,
                PAL.win_fg as i32,
                PAL.win_bg as i32,
                1,
            );
        }
    }
}

fn draw_settings(win: &Window, sv: &SettingsView) {
    unsafe {
        let c = win.content();
        for i in 0..ST_ROWS {
            let Some(row) = st_row_rect(c, i) else { continue };
            let ty = row.y + (ST_ROW_H - 8) / 2;
            let label: &[u8] = match i {
                ST_PATTERN => b"Desktop pattern",
                ST_MOUSE => b"Mouse speed",
                ST_REPEAT => b"Key repeat",
                ST_VOLUME => b"Speaker volume",
                ST_CLOCK => b"Date & time",
                ST_THEME => b"Theme",
                _ => b"Network",
            };
            fb_text(
                row.x + 8,
                ty,
                label.as_ptr() as i32,
                label.len() as i32,
                PAL.win_fg as i32,
                PAL.win_bg as i32,
                1,
            );
            match i {
                ST_PATTERN => {
                    // The toggle *is* the value: Solid / Dither.
                    let name: &[u8] = if sv.pattern { b"Dither" } else { b"Solid" };
                    draw_tm_button(st_toggle_btn(c, i), name, PAL.win_bg, PAL.win_fg);
                }
                ST_MOUSE | ST_REPEAT | ST_VOLUME | ST_THEME => {
                    // Value text, right-aligned just left of the −/+ pair.
                    // (`fmt_u32` writes into its own 12-byte buffer.)
                    let mut num = [0u8; 12];
                    let n: usize = match i {
                        ST_MOUSE => {
                            let n = fmt_u32(&mut num, sv.mouse_speed as u32);
                            num[n] = b'%';
                            n + 1
                        }
                        ST_REPEAT => {
                            if sv.repeat_ms == 0 {
                                num[..3].copy_from_slice(b"off");
                                3
                            } else {
                                let n = fmt_u32(&mut num, sv.repeat_ms);
                                num[n] = b' ';
                                num[n + 1] = b'm';
                                num[n + 2] = b's';
                                n + 3
                            }
                        }
                        ST_VOLUME => fmt_u32(&mut num, sv.volume),
                        _ => {
                            let name = theme_name(sv.theme());
                            num[..name.len()].copy_from_slice(name);
                            name.len()
                        }
                    };
                    let right = st_minus_btn(c, i).x - 8;
                    fb_text(
                        right - n as i32 * 8,
                        ty,
                        num.as_ptr() as i32,
                        n as i32,
                        PAL.win_fg as i32,
                        PAL.win_bg as i32,
                        1,
                    );
                    draw_tm_button(st_minus_btn(c, i), b"-", PAL.win_bg, PAL.win_fg);
                    draw_tm_button(st_plus_btn(c, i), b"+", PAL.win_bg, PAL.win_fg);
                }
                // Display rows: the text `lib.rs` fills from `sys.now` /
                // `net.get_ip`, right-aligned to the row's inner edge.
                _ => {
                    let txt = if i == ST_CLOCK {
                        &sv.clock[..sv.clock_len as usize]
                    } else {
                        &sv.net[..sv.net_len as usize]
                    };
                    let right = c.right() - 8;
                    fb_text(
                        right - txt.len() as i32 * 8,
                        ty,
                        txt.as_ptr() as i32,
                        txt.len() as i32,
                        PAL.win_fg as i32,
                        PAL.win_bg as i32,
                        1,
                    );
                }
            }
        }
    }
}
