//! Framebuffer text renderer and direct pixel access.
//!
//! Writes characters to the linear framebuffer provided by the bootloader
//! using an 8×8 pixel bitmap font for printable ASCII (32–126).
//!
//! The global [`WRITER`] is a [`spin::Mutex`]-protected [`VgaBuffer`] that
//! is initialised once by [`init`].  All output is also mirrored to the
//! serial port via the `print!` / `println!` macros in `main.rs`.
//!
//! [`set_pixel`] bypasses the text cursor and writes a single pixel directly
//! to the framebuffer; it handles BGR/RGB conversion automatically.
#![allow(dead_code)]
use bootloader_api::info::{FrameBufferInfo, PixelFormat};
use spin::Mutex;
use core::sync::atomic::{AtomicBool, Ordering};

use core::fmt::{Write};

// ---------------------------------------------------------------------------
// GUI mode — exclusive framebuffer ownership (WM epic, Sprint 1)
//
// While a WASM task holds the screen registration (`env.gui_acquire`), the
// text path is muted: `_print` becomes a no-op and `clear_screen` is gated, so
// kernel strings (prompt echo, `[task N] done`, autocomplete listings, `edit`
// output) never touch the framebuffer.  The `print!` macro's serial half is
// untouched, so every string still reaches the serial console.  Set by the
// engine when a task acquires/releases the screen and auto-cleared when the
// owning task dies (see `wasm::engine::destroy`).
// ---------------------------------------------------------------------------

static GUI_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Turn GUI mode on/off.  While on, [`_print`] and [`clear_screen`] skip the
/// framebuffer (serial output is unaffected).
pub fn set_gui_active(on: bool) {
    GUI_ACTIVE.store(on, Ordering::Relaxed);
}

/// `true` while a task exclusively owns the framebuffer.
pub fn gui_active() -> bool {
    GUI_ACTIVE.load(Ordering::Relaxed)
}


// ANSI SGR — reset
pub const RESET: &str = "\x1B[0m";

// ANSI SGR — normal foreground colors (30–37)
pub const FG_BLACK: &str = "\x1B[30m";
pub const FG_RED: &str = "\x1B[31m";
pub const FG_GREEN: &str = "\x1B[32m";
pub const FG_YELLOW: &str = "\x1B[33m";
pub const FG_BLUE: &str = "\x1B[34m";
pub const FG_MAGENTA: &str = "\x1B[35m";
pub const FG_CYAN: &str = "\x1B[36m";
pub const FG_WHITE: &str = "\x1B[37m";

// ANSI SGR — bright foreground colors (90–97)
pub const FG_BRIGHT_BLACK: &str = "\x1B[90m";
pub const FG_BRIGHT_RED: &str = "\x1B[91m";
pub const FG_BRIGHT_GREEN: &str = "\x1B[92m";
pub const FG_BRIGHT_YELLOW: &str = "\x1B[93m";
pub const FG_BRIGHT_BLUE: &str = "\x1B[94m";
pub const FG_BRIGHT_MAGENTA: &str = "\x1B[95m";
pub const FG_BRIGHT_CYAN: &str = "\x1B[96m";
pub const FG_BRIGHT_WHITE: &str = "\x1B[97m";

// ANSI SGR — normal background colors (40–47)
pub const BG_BLACK: &str = "\x1B[40m";
pub const BG_RED: &str = "\x1B[41m";
pub const BG_GREEN: &str = "\x1B[42m";
pub const BG_YELLOW: &str = "\x1B[43m";
pub const BG_BLUE: &str = "\x1B[44m";
pub const BG_MAGENTA: &str = "\x1B[45m";
pub const BG_CYAN: &str = "\x1B[46m";
pub const BG_WHITE: &str = "\x1B[47m";

// ANSI SGR — bright background colors (100–107)
pub const BG_BRIGHT_BLACK: &str = "\x1B[100m";
pub const BG_BRIGHT_RED: &str = "\x1B[101m";
pub const BG_BRIGHT_GREEN: &str = "\x1B[102m";
pub const BG_BRIGHT_YELLOW: &str = "\x1B[103m";
pub const BG_BRIGHT_BLUE: &str = "\x1B[104m";
pub const BG_BRIGHT_MAGENTA: &str = "\x1B[105m";
pub const BG_BRIGHT_CYAN: &str = "\x1B[106m";
pub const BG_BRIGHT_WHITE: &str = "\x1B[107m";

// ANSI cursor movement
pub const CURSOR_UP: &str = "\x1B[A";
pub const CURSOR_DOWN: &str = "\x1B[B";
pub const CURSOR_RIGHT: &str = "\x1B[C";
pub const CURSOR_LEFT: &str = "\x1B[D";
pub const CURSOR_NEXT_LINE: &str = "\x1B[E";  // down + col 0
pub const CURSOR_PREV_LINE: &str = "\x1B[F";  // up + col 0
pub const CURSOR_POSITION: &str = "\x1B[H";   // home (1,1)
pub const CURSOR_SAVE: &str = "\x1B[s";
pub const CURSOR_RESTORE: &str = "\x1B[u";

// ANSI erase
pub const CLEAR_SCREEN: &str = "\x1B[2J";
pub const CLEAR_SCREEN_END: &str = "\x1B[0J";    // cursor to end of screen
pub const CLEAR_SCREEN_START: &str = "\x1B[1J";  // start of screen to cursor
pub const CLEAR_LINE: &str = "\x1B[2K";
pub const CLEAR_LINE_END: &str = "\x1B[0K";      // cursor to end of line
pub const CLEAR_LINE_START: &str = "\x1B[1K";    // start of line to cursor

// Define colors using RGB values
struct Color(u8, u8, u8);

impl Color {
    // Normal (dim) palette
    const BLACK: Self = Self(0, 0, 0);
    const RED: Self = Self(170, 0, 0);
    const GREEN: Self = Self(0, 170, 0);
    const YELLOW: Self = Self(170, 170, 0);
    const BLUE: Self = Self(0, 0, 170);
    const MAGENTA: Self = Self(170, 0, 170);
    const CYAN: Self = Self(0, 170, 170);
    const WHITE: Self = Self(170, 170, 170);
    // Bright palette
    const BRIGHT_BLACK: Self = Self(85, 85, 85);
    const BRIGHT_RED: Self = Self(255, 85, 85);
    const BRIGHT_GREEN: Self = Self(85, 255, 85);
    const BRIGHT_YELLOW: Self = Self(255, 255, 85);
    const BRIGHT_BLUE: Self = Self(85, 85, 255);
    const BRIGHT_MAGENTA: Self = Self(255, 85, 255);
    const BRIGHT_CYAN: Self = Self(85, 255, 255);
    const BRIGHT_WHITE: Self = Self(255, 255, 255);
}


const CHAR_W: usize = 8;
const CHAR_H: usize = 8;

/// Escape-sequence parameters `parse_ansi` decodes (FP-3.3).  Fixed, so the
/// print path allocates nothing; the kernel emits at most two per sequence
/// (`\x1B[31m`, `\x1B[1;32m`), so the headroom is never used — parameters past
/// the cap are ignored rather than grown into.
const MAX_PARAMS: usize = 8;

// 8×8 bitmap font for printable ASCII 32–126.
// Each entry is 8 rows; within each row byte bit 7 (MSB) is the leftmost pixel.
#[rustfmt::skip]
static FONT: [[u8; 8]; 95] = [
    [0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00], // 32  ' '
    [0x18,0x18,0x18,0x18,0x18,0x00,0x18,0x00], // 33  '!'
    [0x66,0x66,0x66,0x00,0x00,0x00,0x00,0x00], // 34  '"'
    [0x66,0x66,0xFF,0x66,0xFF,0x66,0x66,0x00], // 35  '#'
    [0x18,0x7E,0xC0,0x7C,0x06,0x7E,0x18,0x00], // 36  '$'
    [0x62,0x66,0x0C,0x18,0x30,0x66,0x46,0x00], // 37  '%'
    [0x3C,0x66,0x3C,0x38,0x67,0x66,0x3F,0x00], // 38  '&'
    [0x06,0x0C,0x18,0x00,0x00,0x00,0x00,0x00], // 39  '\''
    [0x0C,0x18,0x30,0x30,0x30,0x18,0x0C,0x00], // 40  '('
    [0x30,0x18,0x0C,0x0C,0x0C,0x18,0x30,0x00], // 41  ')'
    [0x00,0x66,0x3C,0xFF,0x3C,0x66,0x00,0x00], // 42  '*'
    [0x00,0x18,0x18,0x7E,0x18,0x18,0x00,0x00], // 43  '+'
    [0x00,0x00,0x00,0x00,0x00,0x18,0x18,0x30], // 44  ','
    [0x00,0x00,0x00,0x7E,0x00,0x00,0x00,0x00], // 45  '-'
    [0x00,0x00,0x00,0x00,0x00,0x18,0x18,0x00], // 46  '.'
    [0x06,0x0C,0x18,0x30,0x60,0xC0,0x80,0x00], // 47  '/'
    [0x3C,0x66,0x6E,0x76,0x66,0x66,0x3C,0x00], // 48  '0'
    [0x18,0x38,0x18,0x18,0x18,0x18,0x7E,0x00], // 49  '1'
    [0x3C,0x66,0x06,0x0C,0x30,0x60,0x7E,0x00], // 50  '2'
    [0x3C,0x66,0x06,0x1C,0x06,0x66,0x3C,0x00], // 51  '3'
    [0x0C,0x1C,0x3C,0x6C,0x7E,0x0C,0x0C,0x00], // 52  '4'
    [0x7E,0x60,0x7C,0x06,0x06,0x66,0x3C,0x00], // 53  '5'
    [0x3C,0x66,0x60,0x7C,0x66,0x66,0x3C,0x00], // 54  '6'
    [0x7E,0x66,0x0C,0x18,0x18,0x18,0x18,0x00], // 55  '7'
    [0x3C,0x66,0x66,0x3C,0x66,0x66,0x3C,0x00], // 56  '8'
    [0x3C,0x66,0x66,0x3E,0x06,0x66,0x3C,0x00], // 57  '9'
    [0x00,0x00,0x18,0x00,0x00,0x18,0x00,0x00], // 58  ':'
    [0x00,0x00,0x18,0x00,0x00,0x18,0x18,0x30], // 59  ';'
    [0x0C,0x18,0x30,0x60,0x30,0x18,0x0C,0x00], // 60  '<'
    [0x00,0x00,0x7E,0x00,0x7E,0x00,0x00,0x00], // 61  '='
    [0x60,0x30,0x18,0x0C,0x18,0x30,0x60,0x00], // 62  '>'
    [0x3C,0x66,0x06,0x0C,0x18,0x00,0x18,0x00], // 63  '?'
    [0x3E,0x63,0x6F,0x6B,0x6F,0x60,0x3E,0x00], // 64  '@'
    [0x18,0x3C,0x66,0x66,0x7E,0x66,0x66,0x00], // 65  'A'
    [0x7C,0x66,0x66,0x7C,0x66,0x66,0x7C,0x00], // 66  'B'
    [0x3C,0x66,0x60,0x60,0x60,0x66,0x3C,0x00], // 67  'C'
    [0x78,0x6C,0x66,0x66,0x66,0x6C,0x78,0x00], // 68  'D'
    [0x7E,0x60,0x60,0x78,0x60,0x60,0x7E,0x00], // 69  'E'
    [0x7E,0x60,0x60,0x78,0x60,0x60,0x60,0x00], // 70  'F'
    [0x3C,0x66,0x60,0x6E,0x66,0x66,0x3C,0x00], // 71  'G'
    [0x66,0x66,0x66,0x7E,0x66,0x66,0x66,0x00], // 72  'H'
    [0x3C,0x18,0x18,0x18,0x18,0x18,0x3C,0x00], // 73  'I'
    [0x1E,0x0C,0x0C,0x0C,0x0C,0x6C,0x38,0x00], // 74  'J'
    [0x66,0x6C,0x78,0x70,0x78,0x6C,0x66,0x00], // 75  'K'
    [0x60,0x60,0x60,0x60,0x60,0x60,0x7E,0x00], // 76  'L'
    [0x63,0x77,0x7F,0x6B,0x63,0x63,0x63,0x00], // 77  'M'
    [0x66,0x76,0x7E,0x7E,0x6E,0x66,0x66,0x00], // 78  'N'
    [0x3C,0x66,0x66,0x66,0x66,0x66,0x3C,0x00], // 79  'O'
    [0x7C,0x66,0x66,0x7C,0x60,0x60,0x60,0x00], // 80  'P'
    [0x3C,0x66,0x66,0x66,0x66,0x6C,0x36,0x00], // 81  'Q'
    [0x7C,0x66,0x66,0x7C,0x6C,0x66,0x66,0x00], // 82  'R'
    [0x3C,0x66,0x60,0x3C,0x06,0x66,0x3C,0x00], // 83  'S'
    [0x7E,0x18,0x18,0x18,0x18,0x18,0x18,0x00], // 84  'T'
    [0x66,0x66,0x66,0x66,0x66,0x66,0x3C,0x00], // 85  'U'
    [0x66,0x66,0x66,0x66,0x66,0x3C,0x18,0x00], // 86  'V'
    [0x63,0x63,0x63,0x6B,0x7F,0x77,0x63,0x00], // 87  'W'
    [0x66,0x66,0x3C,0x18,0x3C,0x66,0x66,0x00], // 88  'X'
    [0x66,0x66,0x66,0x3C,0x18,0x18,0x18,0x00], // 89  'Y'
    [0x7E,0x06,0x0C,0x18,0x30,0x60,0x7E,0x00], // 90  'Z'
    [0x3C,0x30,0x30,0x30,0x30,0x30,0x3C,0x00], // 91  '['
    [0xC0,0x60,0x30,0x18,0x0C,0x06,0x02,0x00], // 92  '\\'
    [0x3C,0x0C,0x0C,0x0C,0x0C,0x0C,0x3C,0x00], // 93  ']'
    [0x18,0x3C,0x66,0x00,0x00,0x00,0x00,0x00], // 94  '^'
    [0x00,0x00,0x00,0x00,0x00,0x00,0x00,0xFF], // 95  '_'
    [0x30,0x18,0x0C,0x00,0x00,0x00,0x00,0x00], // 96  '`'
    [0x00,0x00,0x3C,0x06,0x3E,0x66,0x3E,0x00], // 97  'a'
    [0x60,0x60,0x7C,0x66,0x66,0x66,0x7C,0x00], // 98  'b'
    [0x00,0x00,0x3C,0x60,0x60,0x60,0x3C,0x00], // 99  'c'
    [0x06,0x06,0x3E,0x66,0x66,0x66,0x3E,0x00], // 100 'd'
    [0x00,0x00,0x3C,0x66,0x7E,0x60,0x3C,0x00], // 101 'e'
    [0x1C,0x30,0x30,0x7C,0x30,0x30,0x30,0x00], // 102 'f'
    [0x00,0x00,0x3E,0x66,0x66,0x3E,0x06,0x3C], // 103 'g'
    [0x60,0x60,0x7C,0x66,0x66,0x66,0x66,0x00], // 104 'h'
    [0x18,0x00,0x38,0x18,0x18,0x18,0x3C,0x00], // 105 'i'
    [0x06,0x00,0x06,0x06,0x06,0x06,0x66,0x3C], // 106 'j'
    [0x60,0x60,0x66,0x6C,0x78,0x6C,0x66,0x00], // 107 'k'
    [0x38,0x18,0x18,0x18,0x18,0x18,0x3C,0x00], // 108 'l'
    [0x00,0x00,0x66,0x7F,0x7F,0x6B,0x63,0x00], // 109 'm'
    [0x00,0x00,0x7C,0x66,0x66,0x66,0x66,0x00], // 110 'n'
    [0x00,0x00,0x3C,0x66,0x66,0x66,0x3C,0x00], // 111 'o'
    [0x00,0x00,0x7C,0x66,0x66,0x7C,0x60,0x60], // 112 'p'
    [0x00,0x00,0x3E,0x66,0x66,0x3E,0x06,0x06], // 113 'q'
    [0x00,0x00,0x7C,0x66,0x60,0x60,0x60,0x00], // 114 'r'
    [0x00,0x00,0x3C,0x60,0x3C,0x06,0x3C,0x00], // 115 's'
    [0x30,0x30,0x7C,0x30,0x30,0x30,0x1C,0x00], // 116 't'
    [0x00,0x00,0x66,0x66,0x66,0x66,0x3E,0x00], // 117 'u'
    [0x00,0x00,0x66,0x66,0x66,0x3C,0x18,0x00], // 118 'v'
    [0x00,0x00,0x63,0x6B,0x7F,0x7F,0x36,0x00], // 119 'w'
    [0x00,0x00,0x66,0x3C,0x18,0x3C,0x66,0x00], // 120 'x'
    [0x00,0x00,0x66,0x66,0x66,0x3E,0x06,0x3C], // 121 'y'
    [0x00,0x00,0x7E,0x0C,0x18,0x30,0x7E,0x00], // 122 'z'
    [0x0C,0x18,0x18,0x70,0x18,0x18,0x0C,0x00], // 123 '{'
    [0x18,0x18,0x18,0x18,0x18,0x18,0x18,0x00], // 124 '|'
    [0x30,0x18,0x18,0x0E,0x18,0x18,0x30,0x00], // 125 '}'
    [0x31,0x6B,0x46,0x00,0x00,0x00,0x00,0x00], // 126 '~'
];

// ---------------------------------------------------------------------------
// Writer
// ---------------------------------------------------------------------------

/// Direct-write framebuffer text renderer with cursor tracking and scrolling.
pub struct VgaBuffer {
    /// Render target: the physical framebuffer normally, or the back buffer
    /// while double buffering is on (see [`VgaBuffer::begin_double_buffer`]).
    /// Every draw path (fills, text, `blit_rgb32`, `blit_scaled_nearest`)
    /// writes through this pointer, so swapping it redirects the whole frame.
    buf: *mut u8,
    /// The physical framebuffer the display scans out (always).
    front: *mut u8,
    buf_len: usize,
    /// Console render target (FP-3.2): the **RAM** buffer the text path draws
    /// into, so glyph writes and `scroll_up`'s row shift never touch video
    /// memory.  [`VgaBuffer::flush_console`] copies the dirty rect over to
    /// `front` after each batch of text.  Equals `front` when the console
    /// cannot have a back buffer (framebuffer larger than [`BACK_BUF`]), which
    /// degrades every text path to its pre-Sprint-3 behaviour.
    con: *mut u8,
    con_len: usize,
    /// Top character row of the visible window inside `con` (FP-3.2 scrollback).
    /// `con` holds **absolute** rows — it is never shifted — so a scroll is
    /// `con_top += 1` plus presenting the window, instead of a full-screen
    /// memmove.  [`scroll_up`](Self::scroll_up) compacts the window back to row 0
    /// once it reaches the end of `con`.
    con_top: usize,
    /// Character-row capacity of `con` (`con_len / row_bytes`).
    con_rows: usize,
    /// Dirty rect of `con`, in pixels: `(x0, y0)` inclusive, `(x1, y1)`
    /// exclusive.  `dirty[0] == usize::MAX` marks it empty (FP-3.2).
    dirty: [usize; 4],
    info: FrameBufferInfo,
    col: usize,       // current character column
    row: usize,       // current character row
    saved_col: usize, // last ESC[s position
    saved_row: usize,
    fg: Color,
    bg: Color,
}

/// `dirty[0]` value meaning "nothing to present" (FP-3.2).
const DIRTY_EMPTY: usize = usize::MAX;

// SAFETY: the framebuffer pointer is valid for the kernel's lifetime and
// is only accessed while holding the WRITER spinlock.
unsafe impl Send for VgaBuffer {}

impl VgaBuffer {
    /// Create a new `VgaBuffer` from the raw framebuffer slice and its metadata.
    pub fn new(buf: &mut [u8], info: FrameBufferInfo) -> Self {
        VgaBuffer {
            buf: buf.as_mut_ptr(),
            front: buf.as_mut_ptr(),
            buf_len: buf.len(),
            // Until [`enable_con_back_buffer`](Self::enable_con_back_buffer) runs
            // the console renders straight to video memory, exactly as before
            // FP-3.2.
            con: buf.as_mut_ptr(),
            con_len: buf.len(),
            // Without a back buffer there is no scrollback: the window *is* the
            // whole buffer, so `scroll_up` compacts (a full shift) every time —
            // the pre-FP-3.2 behaviour.
            con_top: 0,
            con_rows: info.height / CHAR_H,
            dirty: [DIRTY_EMPTY, 0, 0, 0],
            info,
            col: 0,
            row: 0,
            saved_col: 0,
            saved_row: 0,
            fg: Color::BRIGHT_WHITE,
            bg: Color::BLACK,
        }
    }

    /// Give the console a **RAM** render target (FP-3.2) when the framebuffer
    /// fits [`BACK_BUF`]; otherwise `con` stays `front` and every text path
    /// behaves exactly as it did before this sprint.  Called once from
    /// [`init`], before the first draw.
    ///
    /// The console back buffer and the GUI back buffer are the same static, which
    /// is safe because they are temporally exclusive: while a task owns the
    /// screen (`GUI_ACTIVE`) the text path is muted in [`_print`] and
    /// [`clear_screen`], and `gui_release` clears the screen on the way back to
    /// the shell — so the two never hold live content in the same buffer at once.
    fn enable_con_back_buffer(&mut self) {
        let row_bytes = CHAR_H
            * self.info.stride
            * self.info.bytes_per_pixel as usize;
        let need = self.info.stride
            .saturating_mul(self.info.height)
            .saturating_mul(self.info.bytes_per_pixel);
        if row_bytes > 0 && need <= BACK_BUF_SIZE {
            self.con = core::ptr::addr_of_mut!(BACK_BUF) as *mut u8;
            // The whole static, not just one screen: the rows past the window
            // are the scrollback it walks through before compacting.
            let cap = BACK_BUF_SIZE / row_bytes;
            self.con_len = cap * row_bytes;
            self.con_rows = cap;
            self.con_top = 0;
        }
    }

    /// Byte offset of `con`'s visible window top (FP-3.2 scrollback).  Add it to
    /// any `con` address computed from a *screen* row.
    #[inline]
    fn con_off(&self) -> usize {
        self.con_top * CHAR_H * self.info.stride * self.info.bytes_per_pixel as usize
    }

    /// `con`'s height in pixels — the clip limit for text drawn into it, which
    /// is taller than the screen when there is scrollback.
    #[inline]
    fn con_h(&self) -> i32 {
        (self.con_rows * CHAR_H) as i32
    }

    /// Expand the console's dirty rect to cover the pixel rect `(x, y, w, h)`
    /// (FP-3.2).  Text paths accumulate into it instead of presenting per glyph,
    /// so one batch of output costs one copy of the smallest rect covering it.
    fn mark_dirty(&mut self, x: i32, y: i32, w: i32, h: i32) {
        if w <= 0 || h <= 0 { return; }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = x.saturating_add(w).max(x0);
        let y1 = y.saturating_add(h).max(y0);
        let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
        if self.dirty[0] == DIRTY_EMPTY {
            self.dirty = [x0, y0, x1, y1];
        } else {
            self.dirty[0] = self.dirty[0].min(x0);
            self.dirty[1] = self.dirty[1].min(y0);
            self.dirty[2] = self.dirty[2].max(x1);
            self.dirty[3] = self.dirty[3].max(y1);
        }
    }

    /// Copy the console's dirty rect from the RAM back buffer over the physical
    /// framebuffer and clear the rect (FP-3.2).  A no-op when the console has no
    /// back buffer (`con == front`) or nothing is dirty.
    ///
    /// Called at the end of [`parse_ansi`](Self::parse_ansi) — one copy per
    /// batch of output — and by [`clear_screen`](Self::clear_screen).  Only what
    /// changed moves, so a typed character costs a few dozen bytes of video
    /// traffic rather than a frame, and a scroll costs one block copy instead of
    /// a video-memory row shift.
    fn flush_console(&mut self) {
        if self.con == self.front || self.dirty[0] == DIRTY_EMPTY { return; }
        let [mut x0, mut y0, mut x1, mut y1] = self.dirty;
        self.dirty = [DIRTY_EMPTY, 0, 0, 0];
        let sw = self.info.width as usize;
        let sh = self.info.height as usize;
        x0 = x0.min(sw);
        y0 = y0.min(sh);
        x1 = x1.min(sw);
        y1 = y1.min(sh);
        if x0 >= x1 || y0 >= y1 { return; }
        let bpp = self.info.bytes_per_pixel;
        let stride = self.info.stride;
        let n = (x1 - x0) * bpp;
        // The rect is in *screen* coordinates; `con` stores absolute rows, so the
        // source sits `con_off` bytes higher (FP-3.2 scrollback).
        let soff = self.con_off();
        // SAFETY: the rect is clipped to the screen, so both pointers stay inside
        // their buffers; `con != front`, so the copy is non-overlapping.
        unsafe {
            if x0 == 0 && n == stride * bpp {
                // Full-width rect — one block copy (the FP-2.4 fast path).  The
                // source rows are contiguous in `con` too, so this stays one copy.
                let off = y0 * stride * bpp;
                let block = (y1 - y0) * stride * bpp;
                core::ptr::copy_nonoverlapping(self.con.add(soff + off), self.front.add(off), block);
            } else {
                for row in y0..y1 {
                    let off = (row * stride + x0) * bpp;
                    core::ptr::copy_nonoverlapping(self.con.add(soff + off), self.front.add(off), n);
                }
            }
        }
    }

    /// Turn double buffering on: draws now land in `back` while the physical
    /// framebuffer (`front`) stays frozen at the last [`present`](Self::present)ed
    /// frame, so the scanout never observes a partial redraw.  Returns false
    /// (and stays single-buffered) if `back` is null, already on, or too small
    /// for the framebuffer.
    ///
    /// `back_len` is the capacity of `back` in bytes.  The framebuffer must
    /// fit entirely (FP-1.6): the draw paths address up to
    /// `stride * height * bytes_per_pixel` bytes (the padded frame), and a
    /// framebuffer larger than the back buffer would write past its end.  A
    /// framebuffer that does not fit simply stays single-buffered.
    pub fn begin_double_buffer(&mut self, back: *mut u8, back_len: usize) -> bool {
        if back.is_null() || self.buf != self.front {
            return false;
        }
        let needed = self.info.stride
            .saturating_mul(self.info.height)
            .saturating_mul(self.info.bytes_per_pixel);
        if needed > back_len {
            return false;
        }
        self.buf = back;
        true
    }

    /// Copy the render target over the physical framebuffer — the present.
    /// A no-op when not double buffering (render target == front).
    pub fn present(&mut self) {
        if self.buf == self.front {
            return;
        }
        // SAFETY: `buf` (the back buffer) and `front` are distinct live
        // framebuffer-sized buffers, so the copy is non-overlapping.
        unsafe {
            core::ptr::copy_nonoverlapping(self.buf, self.front, self.buf_len);
        }
    }

    /// Present only the `(x, y, w, h)` rect of the render target over the
    /// physical framebuffer, clipped to the screen.  The display memory is slow
    /// to write, so a full-frame present on every damage redraw is far more
    /// expensive than the redraw itself; copying just the changed bounding box
    /// keeps the present proportional to what actually moved.
    pub fn present_area(&mut self, x: i32, y: i32, w: i32, h: i32) {
        if self.buf == self.front || w <= 0 || h <= 0 {
            return;
        }
        let sx = x.max(0);
        let sy = y.max(0);
        let ex = (x + w).min(self.info.width as i32);
        let ey = (y + h).min(self.info.height as i32);
        if ex <= sx || ey <= sy {
            return;
        }
        let bpp = self.info.bytes_per_pixel;
        let stride = self.info.stride;
        let n = (ex - sx) as usize * bpp;
        // SAFETY: rows are clipped to the screen, so both pointers stay inside
        // their framebuffer-sized buffers; back != front, so non-overlapping.
        unsafe {
            if sx == 0 && n == stride * bpp {
                // FP-2.4: the rect spans the full padded width, so every row is
                // contiguous in both buffers — copy the whole block with one
                // `copy_nonoverlapping` instead of one per row.  Only fires when
                // `stride == width` and the damage box is full-width (the common
                // menu-bar / alert / drag-redraw case on this display).
                let off = (sy as usize * stride) * bpp;
                let block = (ey - sy) as usize * stride * bpp;
                core::ptr::copy_nonoverlapping(self.buf.add(off), self.front.add(off), block);
            } else {
                for row in sy..ey {
                    let off = (row as usize * stride + sx as usize) * bpp;
                    core::ptr::copy_nonoverlapping(self.buf.add(off), self.front.add(off), n);
                }
            }
        }
    }

    /// Turn double buffering off: the render target goes back to being the
    /// physical framebuffer.  The last presented frame stays on screen.
    pub fn end_double_buffer(&mut self) {
        self.buf = self.front;
    }

    fn cols(&self) -> usize {
        self.info.width / CHAR_W
    }

    fn rows(&self) -> usize {
        self.info.height / CHAR_H
    }

    /// Scroll the console up by one character row and clear the last row.
    ///
    /// **FP-3.2.**  `con` stores **absolute** rows and is never shifted: a scroll
    /// moves the visible window down one row (`con_top += 1`), blanks the newly
    /// exposed bottom row, and lets [`flush_console`](Self::flush_console) present
    /// the window in one block copy.  Before this sprint the shift ran over the
    /// physical framebuffer — a `(rows-1) × row_bytes` read *and* write of video
    /// memory, the last framebuffer readback left in a hot path (FP-2.6).  The
    /// first cut of this sprint kept `con` window-aligned and paid *two* passes
    /// per scroll (a RAM memmove plus a RAM→framebuffer present); measured against
    /// the old code that was 2× slower, because the old video memmove was one
    /// pass.  The window offset is one pass, and it never reads video memory.
    ///
    /// The window walks `con`'s scrollback until it reaches the end, then
    /// compacts — one memmove per `con_rows - rows` scrolls.  With no back buffer
    /// (`con == front`, `con_rows == rows`) every scroll compacts, which *is* the
    /// old full-window video shift: unchanged behaviour.
    fn scroll_up(&mut self) {
        let total_rows = self.rows();
        if total_rows == 0 {
            return;
        }
        let row_bytes = CHAR_H * self.info.stride * self.info.bytes_per_pixel;
        self.con_top += 1;
        if self.con_top + total_rows > self.con_rows {
            // Compact: slide the visible window back to the top of `con`.
            // SAFETY: the window is inside `con` by the check above.
            unsafe {
                core::ptr::copy(
                    self.con.add(self.con_top * row_bytes),
                    self.con,
                    total_rows * row_bytes,
                );
            }
            self.con_top = 0;
        }
        // Blank the newly exposed bottom row of the window.
        // SAFETY: `con_top + total_rows <= con_rows`, so the row is inside `con`.
        unsafe {
            core::ptr::write_bytes(
                self.con.add((self.con_top + total_rows - 1) * row_bytes),
                0,
                row_bytes,
            );
        }
        // The whole window changed, so the whole screen is dirty (FP-3.2).
        self.dirty = [0, 0, self.info.width, self.info.height];
    }

    /// Consume `s`, rendering text and acting on CSI escape sequences.
    ///
    /// **FP-3.2.**  Ends with [`flush_console`](Self::flush_console), so one
    /// batch of output costs one copy of its dirty rect from the console's RAM
    /// back buffer to the framebuffer — not a pixel-at-a-time walk of video
    /// memory.  **FP-3.3.**  Escape parameters are accumulated into a fixed
    /// array, not a `String` allocated per sequence (epic finding #7).
    fn parse_ansi(&mut self, s: &str) {
        let mut chars = s.chars();
        'outer: while let Some(c) = chars.next() {
            if c != '\x1B' {
                self.write_char(c);
                continue;
            }
            // Only handle CSI sequences (ESC [).
            if chars.next() != Some('[') {
                continue;
            }
            // FP-3.3: read digits and semicolons until the command character,
            // accumulating into `params` instead of building a `String`.  A
            // segment with no digits parses as 0, exactly as `"".parse()` did.
            // The kernel emits at most two parameters per sequence, so the cap
            // is never reached; anything past it is ignored, not allocated for.
            let mut params = [0usize; MAX_PARAMS];
            let mut nparams = 0usize;
            let mut cur = 0usize;
            let cmd = loop {
                match chars.next() {
                    Some(c) if c.is_ascii_digit() => {
                        cur = cur.saturating_mul(10).saturating_add((c as usize) - '0' as usize);
                    }
                    Some(';') => {
                        if nparams < MAX_PARAMS {
                            params[nparams] = cur;
                        }
                        nparams += 1;
                        cur = 0;
                    }
                    Some(c) => break c,
                    None => break 'outer,
                }
            };
            // The final segment (possibly empty → 0), so `ESC[m` carries one
            // zero parameter and resets, as before.
            if nparams < MAX_PARAMS {
                params[nparams] = cur;
            }
            nparams += 1;
            match cmd {
                'm' => {
                    // SGR — may carry multiple codes separated by ';'.
                    for i in 0..nparams.min(MAX_PARAMS) {
                        let code = params[i];
                        // `parse::<u8>()` rejected out-of-range codes as 0;
                        // truncating would not, so clamp the same way.
                        self.set_color(if code > 255 { 0 } else { code as u8 });
                    }
                }
                'J' => match params[0] {
                    0 => self.clear_to_end_of_screen(),
                    1 => self.clear_to_start_of_screen(),
                    2 => self.clear_screen(),
                    _ => {}
                },
                'K' => match params[0] {
                    0 => self.clear_to_end_of_line(),
                    1 => self.clear_to_start_of_line(),
                    2 => self.clear_line(),
                    _ => {}
                },
                'H' | 'f' => {
                    // Cursor position: 1-based row;col, default 1;1 → 0-based 0;0.
                    let row = params[0].saturating_sub(1);
                    let col = params[1].saturating_sub(1);
                    self.set_cursor_position(row, col);
                }
                // Cursor up — stay in column
                'A' => { self.row = self.row.saturating_sub(params[0].max(1)); }
                // Cursor previous line — move up and reset to col 0
                'F' => { self.row = self.row.saturating_sub(params[0].max(1)); self.col = 0; }
                // Cursor down — stay in column
                'B' => {
                    self.row = (self.row + params[0].max(1)).min(self.rows().saturating_sub(1));
                }
                // Cursor next line — move down and reset to col 0
                'E' => {
                    self.row = (self.row + params[0].max(1)).min(self.rows().saturating_sub(1));
                    self.col = 0;
                }
                // Cursor right
                'C' => {
                    self.col = (self.col + params[0].max(1)).min(self.cols().saturating_sub(1));
                }
                // Cursor left
                'D' => { self.col = self.col.saturating_sub(params[0].max(1)); }
                // Cursor to column (1-based)
                'G' => {
                    self.col = params[0].saturating_sub(1).min(self.cols().saturating_sub(1));
                }
                // Cursor to row (1-based)
                'd' => {
                    self.row = params[0].saturating_sub(1).min(self.rows().saturating_sub(1));
                }
                // Save / restore cursor position
                's' => { self.saved_row = self.row; self.saved_col = self.col; }
                'u' => { self.row = self.saved_row; self.col = self.saved_col; }
                // Insert / delete lines at cursor row
                'L' => self.insert_lines(params[0].max(1)),
                'M' => self.delete_lines(params[0].max(1)),
                _ => {}
            }
        }
        // FP-3.2: one copy of everything this batch touched, RAM → framebuffer.
        self.flush_console();
    }

    fn set_cursor_position(&mut self, row: usize, col: usize) {
        // FP-3.4: `rows()`/`cols()` are 0 on a framebuffer smaller than one
        // character cell (height or width < 8 px), where `n - 1` would wrap to
        // `usize::MAX` and park the cursor off-screen.
        self.row = if self.rows() > 0 { row.min(self.rows() - 1) } else { 0 };
        self.col = if self.cols() > 0 { col.min(self.cols() - 1) } else { 0 };
    }

    /// Erase from cursor to end of screen (cursor row partial + all rows below).
    ///
    /// FP-3.2: every erase in this family now goes through
    /// [`fill_con`](Self::fill_con) — the console render target — instead of
    /// walking pixels into `buf`, and marks the rect dirty for
    /// [`flush_console`](Self::flush_console).
    fn clear_to_end_of_screen(&mut self) {
        self.clear_to_end_of_line();
        let next_row = self.row + 1;
        let total_rows = self.rows();
        if next_row < total_rows {
            self.fill_con(
                0,
                (next_row * CHAR_H) as i32,
                self.info.width as i32,
                ((total_rows - next_row) * CHAR_H) as i32,
                0x0000_0000,
            );
        }
    }

    /// Erase from start of screen to cursor (all rows above + cursor row partial).
    fn clear_to_start_of_screen(&mut self) {
        if self.row > 0 {
            self.fill_con(
                0,
                0,
                self.info.width as i32,
                (self.row * CHAR_H) as i32,
                0x0000_0000,
            );
        }
        self.clear_to_start_of_line();
    }

    /// Erase from cursor to end of the current line.
    fn clear_to_end_of_line(&mut self) {
        let cols = self.cols();
        if self.col >= cols { return; }
        self.fill_con(
            (self.col * CHAR_W) as i32,
            (self.row * CHAR_H) as i32,
            ((cols - self.col) * CHAR_W) as i32,
            CHAR_H as i32,
            Self::pack_color(&self.bg),
        );
    }

    /// Erase from start of the current line to (and including) the cursor cell.
    fn clear_to_start_of_line(&mut self) {
        self.fill_con(
            0,
            (self.row * CHAR_H) as i32,
            ((self.col + 1) * CHAR_W) as i32,
            CHAR_H as i32,
            Self::pack_color(&self.bg),
        );
    }

    /// Insert `n` blank lines at the cursor row, pushing existing lines down.
    /// Lines that scroll past the bottom are discarded.
    fn insert_lines(&mut self, n: usize) {
        let total_rows = self.rows();
        let row = self.row.min(total_rows);
        let n = n.min(total_rows - row);
        if n == 0 { return; }
        let row_bytes = CHAR_H * self.info.stride * self.info.bytes_per_pixel;
        let rows_to_move = total_rows - row - n;
        // `con` holds absolute rows (FP-3.2 scrollback), so a screen row maps to
        // `con_top + row`.
        let base = self.con_off();
        // SAFETY: `con` is a live render target of at least `con_len` bytes and
        // every offset stays inside it.
        unsafe {
            if rows_to_move > 0 {
                core::ptr::copy(
                    self.con.add(base + row * row_bytes),
                    self.con.add(base + (row + n) * row_bytes),
                    rows_to_move * row_bytes,
                );
            }
            core::ptr::write_bytes(self.con.add(base + row * row_bytes), 0, n * row_bytes);
        }
        self.mark_dirty(
            0,
            (row * CHAR_H) as i32,
            self.info.width as i32,
            ((total_rows - row) * CHAR_H) as i32,
        );
    }

    /// Delete `n` lines starting at the cursor row, pulling lines below up.
    /// Blank lines fill in at the bottom.
    fn delete_lines(&mut self, n: usize) {
        let total_rows = self.rows();
        let row = self.row.min(total_rows);
        let n = n.min(total_rows - row);
        if n == 0 { return; }
        let row_bytes = CHAR_H * self.info.stride * self.info.bytes_per_pixel;
        let rows_to_move = total_rows - row - n;
        // `con` holds absolute rows (FP-3.2 scrollback), so a screen row maps to
        // `con_top + row`.
        let base = self.con_off();
        // SAFETY: `con` is a live render target of at least `con_len` bytes and
        // every offset stays inside it.
        unsafe {
            if rows_to_move > 0 {
                core::ptr::copy(
                    self.con.add(base + (row + n) * row_bytes),
                    self.con.add(base + row * row_bytes),
                    rows_to_move * row_bytes,
                );
            }
            core::ptr::write_bytes(self.con.add(base + (total_rows - n) * row_bytes), 0, n * row_bytes);
        }
        self.mark_dirty(
            0,
            (row * CHAR_H) as i32,
            self.info.width as i32,
            ((total_rows - row) * CHAR_H) as i32,
        );
    }

    fn set_color(&mut self, code: u8) {
        match code {
            0  => { self.fg = Color::BRIGHT_WHITE; self.bg = Color::BLACK; }
            // Normal foreground (30–37)
            30 => self.fg = Color::BLACK,
            31 => self.fg = Color::RED,
            32 => self.fg = Color::GREEN,
            33 => self.fg = Color::YELLOW,
            34 => self.fg = Color::BLUE,
            35 => self.fg = Color::MAGENTA,
            36 => self.fg = Color::CYAN,
            37 => self.fg = Color::WHITE,
            // Normal background (40–47)
            40 => self.bg = Color::BLACK,
            41 => self.bg = Color::RED,
            42 => self.bg = Color::GREEN,
            43 => self.bg = Color::YELLOW,
            44 => self.bg = Color::BLUE,
            45 => self.bg = Color::MAGENTA,
            46 => self.bg = Color::CYAN,
            47 => self.bg = Color::WHITE,
            // Bright foreground (90–97)
            90  => self.fg = Color::BRIGHT_BLACK,
            91  => self.fg = Color::BRIGHT_RED,
            92  => self.fg = Color::BRIGHT_GREEN,
            93  => self.fg = Color::BRIGHT_YELLOW,
            94  => self.fg = Color::BRIGHT_BLUE,
            95  => self.fg = Color::BRIGHT_MAGENTA,
            96  => self.fg = Color::BRIGHT_CYAN,
            97  => self.fg = Color::BRIGHT_WHITE,
            // Bright background (100–107)
            100 => self.bg = Color::BRIGHT_BLACK,
            101 => self.bg = Color::BRIGHT_RED,
            102 => self.bg = Color::BRIGHT_GREEN,
            103 => self.bg = Color::BRIGHT_YELLOW,
            104 => self.bg = Color::BRIGHT_BLUE,
            105 => self.bg = Color::BRIGHT_MAGENTA,
            106 => self.bg = Color::BRIGHT_CYAN,
            107 => self.bg = Color::BRIGHT_WHITE,
            _ => {}
        }
    }

    fn put_pixel(&mut self, x: usize, y: usize, r: u8, g: u8, b: u8) {
        let bpp = self.info.bytes_per_pixel;
        let off = (y * self.info.stride + x) * bpp;
        if off + bpp > self.buf_len {
            return;
        }
        // SAFETY: bounds checked above.
        unsafe {
            match self.info.pixel_format {
                PixelFormat::Bgr => {
                    self.buf.add(off).write_volatile(b);
                    self.buf.add(off + 1).write_volatile(g);
                    self.buf.add(off + 2).write_volatile(r);
                }
                _ => {
                    self.buf.add(off).write_volatile(r);
                    self.buf.add(off + 1).write_volatile(g);
                    self.buf.add(off + 2).write_volatile(b);
                }
            }
        }
    }

    /// Pack an `0x00RRGGBB` color into the framebuffer's native pixel layout
    /// as a `u32`, for the 4-bytes-per-pixel fast path (FP-1.3).  A
    /// little-endian `0x00RRGGBB` store already lands as `[B, G, R, 0]`, so a
    /// `Bgr` framebuffer needs no swizzle; `Rgb` swaps the outer bytes.  Only
    /// valid when `bytes_per_pixel == 4` — the 3 bpp path (this display) writes
    /// bytes directly and never calls this.
    #[inline]
    fn pack(&self, rgb: u32) -> u32 {
        match self.info.pixel_format {
            PixelFormat::Bgr => rgb & 0x00FF_FFFF,
            _ => ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF),
        }
    }

    /// Pointer to pixel `(x, y)` of the render target rooted at `base` (FP-1.3).
    /// Pixel coordinates; the caller has clipped them to the screen and holds the
    /// WRITER lock.  `base` is `buf` for the graphics paths and `con` for the
    /// text paths (FP-3.2); both are framebuffer-sized, so one helper serves
    /// either.
    ///
    /// # Safety
    /// `x`/`y` must address a pixel inside the target (`len` bytes from `base`);
    /// the buffer base is valid for the kernel's lifetime.
    #[inline]
    unsafe fn row_ptr(&self, base: *mut u8, y: usize, x: usize) -> *mut u8 {
        base.add((y * self.info.stride + x) * self.info.bytes_per_pixel)
    }

    /// Fill an axis-aligned rectangle with a solid color, clipped to the
    /// framebuffer.  `x`/`y`/`w`/`h` are pixels (top-left origin); `rgb` is
    /// `0x00RRGGBB`.  The caller holds the WRITER lock (the free [`fill_rect`]
    /// acquires it once).
    ///
    /// Two fast paths, both FP-1.4:
    ///   * `bytes_per_pixel == 4` — one native `u32` store per pixel (via
    ///     [`pack`](Self::pack)), instead of three byte stores.
    ///   * any bpp — the format branch and the per-pixel bounds check are
    ///     hoisted out of the inner loop (one check per row).
    ///
    /// Volatile discipline (FP-1.5): stores are volatile only when the render
    /// target *is* the physical framebuffer (single-buffered, `buf == front`),
    /// where the compiler must not elide or reorder them against the scanout.
    /// A draw into the RAM back buffer (`buf != front`) uses plain stores so
    /// LLVM can combine and vectorize them; [`present`](Self::present) reads
    /// the back buffer in the same locked section, so ordering is preserved.
    /// Fill a rect of the **graphics** render target (`buf`).
    fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32) {
        let (dst, len) = (self.buf, self.buf_len);
        self.fill_rect_at(dst, len, self.info.height as i32, x, y, w, h, rgb);
    }

    /// Fill a rect with a 2×2 checkerboard dither — `fg` squares on a `bg`
    /// base, clipped like [`fill_rect`](Self::fill_rect) (E6 epic: the
    /// desktop pattern).  Handles any `bytes_per_pixel` via the same u32 /
    /// byte-path split as [`fill_rect_at`](Self::fill_rect_at) — the display
    /// is Bgr24 (3 bpp), so the byte path is the live one here.
    fn fill_pattern(&mut self, x: i32, y: i32, w: i32, h: i32, fg: u32, bg: u32) {
        let (dst, len) = (self.buf, self.buf_len);
        let sw = self.info.width as i32;
        let sh = self.info.height as i32;
        let x0 = x.max(0).min(sw);
        let y0 = y.max(0).min(sh);
        let x1 = x.saturating_add(w).max(x0).min(sw);
        let y1 = y.saturating_add(h).max(y0).min(sh);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let bpp = self.info.bytes_per_pixel;
        let count = (x1 - x0) as usize;
        let to_front = dst == self.front;
        let (pf, pb) = (self.pack(fg), self.pack(bg));
        // Byte-path components of the two colors, in 0xRRGGBB form (the byte
        // path writes them in scan order, so packed pixels can't be reused).
        let (fr, fg_g, fb) = (((fg >> 16) & 0xFF) as u8, ((fg >> 8) & 0xFF) as u8, (fg & 0xFF) as u8);
        let (br, bg_g, bb) = (((bg >> 16) & 0xFF) as u8, ((bg >> 8) & 0xFF) as u8, (bg & 0xFF) as u8);
        let bgr_order = matches!(self.info.pixel_format, PixelFormat::Bgr);
        for py in y0..y1 {
            let row_start = (py as usize)
                .saturating_mul(self.info.stride)
                .saturating_add(x0 as usize)
                .saturating_mul(bpp);
            if row_start.saturating_add(count.saturating_mul(bpp)) > len {
                break;
            }
            // SAFETY: row bounds checked above; dst is a live render target.
            unsafe {
                let base = dst.add(row_start);
                if bpp == 4 {
                    let row = base as *mut u32;
                    for i in 0..count {
                        let px = if (((x0 + i as i32) >> 1) ^ (py >> 1)) & 1 == 0 { pb } else { pf };
                        if to_front {
                            row.add(i).write_volatile(px);
                        } else {
                            row.add(i).write(px);
                        }
                    }
                } else {
                    for i in 0..count {
                        let on_fg = (((x0 + i as i32) >> 1) ^ (py >> 1)) & 1 == 1;
                        let (r, g, b) = if on_fg { (fr, fg_g, fb) } else { (br, bg_g, bb) };
                        let (c0, c1, c2) = if bgr_order { (b, g, r) } else { (r, g, b) };
                        let o = i * bpp;
                        if to_front {
                            base.add(o).write_volatile(c0);
                            base.add(o + 1).write_volatile(c1);
                            base.add(o + 2).write_volatile(c2);
                        } else {
                            base.add(o).write(c0);
                            base.add(o + 1).write(c1);
                            base.add(o + 2).write(c2);
                        }
                    }
                }
            }
        }
    }

    /// Fill a rect of the **console** render target (`con`) and mark it dirty
    /// (FP-3.2).  The text paths' `fill_rect`: same clipping, same fast paths,
    /// but the erase lands in the RAM buffer [`flush_console`](Self::flush_console)
    /// presents from, instead of straight into video memory.  `y` is a *screen*
    /// row; `con` stores absolute rows, so it is offset by the scrollback window
    /// and clipped to `con`'s (taller) height.
    fn fill_con(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32) {
        let (dst, len) = (self.con, self.con_len);
        let y = y + (self.con_top * CHAR_H) as i32;
        self.fill_rect_at(dst, len, self.con_h(), x, y, w, h, rgb);
        self.mark_dirty(x, y - (self.con_top * CHAR_H) as i32, w, h);
    }

    /// The shared body of [`fill_rect`](Self::fill_rect) and
    /// [`fill_con`](Self::fill_con): fill the clipped rect `(x, y, w, h)` of the
    /// render target rooted at `dst` (which must be `len` bytes, `tgt_h` pixels
    /// tall) with `rgb`.
    fn fill_rect_at(&mut self, dst: *mut u8, len: usize, tgt_h: i32, x: i32, y: i32, w: i32, h: i32, rgb: u32) {
        if w <= 0 || h <= 0 { return; }
        let sw = self.info.width as i32;
        let sh = tgt_h;
        let x0 = x.max(0).min(sw);
        let y0 = y.max(0).min(sh);
        let x1 = x.saturating_add(w).max(x0).min(sw);
        let y1 = y.saturating_add(h).max(y0).min(sh);
        if x0 >= x1 || y0 >= y1 { return; }
        let bpp = self.info.bytes_per_pixel;
        let stride = self.info.stride;
        let count = (x1 - x0) as usize;
        // Volatile only when drawing straight to the physical framebuffer.
        let to_front = dst == self.front;
        let r = ((rgb >> 16) & 0xFF) as u8;
        let g = ((rgb >> 8) & 0xFF) as u8;
        let b = (rgb & 0xFF) as u8;

        if bpp == 4 {
            // Native 32-bit pixel path (FP-1.3/1.4).  The framebuffer base is
            // page aligned and every row offset is a multiple of 4, so the
            // u32 casts are aligned.
            let px = self.pack(rgb);
            for py in y0..y1 {
                let row_start = (py as usize).saturating_mul(stride).saturating_add(x0 as usize).saturating_mul(4);
                if row_start.saturating_add(count.saturating_mul(4)) > len { break; }
                // SAFETY: row bounds checked above; dst is a live render target.
                unsafe {
                    let row = self.row_ptr(dst, py as usize, x0 as usize) as *mut u32;
                    if to_front {
                        for i in 0..count { row.add(i).write_volatile(px); }
                    } else {
                        core::slice::from_raw_parts_mut(row, count).fill(px);
                    }
                }
            }
        } else {
            // Byte path — 3 bpp Bgr/Rgb (this display) and any other format.
            // The format branch is hoisted out of the pixel loop.
            let bgr = matches!(self.info.pixel_format, PixelFormat::Bgr);
            for py in y0..y1 {
                let row_start = (py as usize).saturating_mul(stride).saturating_add(x0 as usize).saturating_mul(bpp);
                if row_start.saturating_add(count.saturating_mul(bpp)) > len { break; }
                // SAFETY: row bounds checked above; dst is a live render target.
                unsafe {
                    let base = dst.add(row_start);
                    if bgr {
                        if to_front {
                            for i in 0..count {
                                let o = i * bpp;
                                base.add(o).write_volatile(b);
                                base.add(o + 1).write_volatile(g);
                                base.add(o + 2).write_volatile(r);
                            }
                        } else {
                            for i in 0..count {
                                let o = i * bpp;
                                base.add(o).write(b);
                                base.add(o + 1).write(g);
                                base.add(o + 2).write(r);
                            }
                        }
                    } else {
                        if to_front {
                            for i in 0..count {
                                let o = i * bpp;
                                base.add(o).write_volatile(r);
                                base.add(o + 1).write_volatile(g);
                                base.add(o + 2).write_volatile(b);
                            }
                        } else {
                            for i in 0..count {
                                let o = i * bpp;
                                base.add(o).write(r);
                                base.add(o + 1).write(g);
                                base.add(o + 2).write(b);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Draw one glyph cell — the row-based replacement for the 64 per-pixel
    /// `put_pixel` calls plus a separate `fill_rect` for the cell background
    /// that text output used to make (epic finding #5, FP-3.1).
    ///
    /// `glyph` is the 8-row bitmap with bit 7 the leftmost column; `fg`/`bg` are
    /// `0x00RRGGBB`; every glyph pixel becomes a `scale`×`scale` block, so
    /// `scale: 2` fills solid 2×2 squares.  (The old `draw_text` spaced cells by
    /// `scale` but still wrote single pixels, so a scaled glyph was a sparse
    /// dot grid — that bug is fixed here; `fbperf` golden-checks a 2×2 block.)
    ///
    /// Each destination **row** is assembled in a small stack buffer and written
    /// with one copy, so the pixel-format branch, the bounds check and the scale
    /// replication all move out of the pixel loop: **8 row copies per glyph**
    /// instead of 64 stores.  The cell is clipped to the screen on both axes;
    /// the row buffer is filled left to right, so a horizontally clipped cell
    /// copies only its visible prefix.
    ///
    /// `to_front` selects volatile stores over plain ones — the FP-1.5
    /// discipline (volatile only when the target *is* the physical framebuffer),
    /// applied per row instead of per pixel.
    ///
    /// `dst_len` is the capacity of the buffer `dst` points into, in bytes.  It
    /// is **not** `buf_len`: the console renders into `con`, which with a console
    /// back buffer is `BACK_BUF` (taller than the screen — the scrollback), so
    /// checking against the framebuffer's length silently dropped every glyph row
    /// past the screen's first rows (the scroll-parity golden check caught
    /// exactly that: lines below the fold were never painted).
    ///
    /// # Safety
    /// `dst` must be a live render target at least `dst_len` bytes from its base,
    /// and the caller must hold [`WRITER`].
    unsafe fn draw_glyph(
        &self,
        dst: *mut u8,
        to_front: bool,
        dst_len: usize,
        tgt_h: i32,
        x: i32,
        y: i32,
        glyph: &[u8; 8],
        fg: u32,
        bg: u32,
        scale: usize,
    ) {
        if scale == 0 { return; }
        let scr_w = self.info.width as i32;
        let x0 = x.max(0);
        let y0 = y.max(0);
        if x0 >= scr_w || y0 >= tgt_h { return; }
        let x = x0 as usize;
        let y = y0 as usize;
        let cw = (CHAR_W * scale) as i32;
        let ch = (CHAR_H * scale) as i32;
        // Visible extent of the cell, in destination pixels.
        let vw = cw.min(scr_w - x0) as usize;
        let vh = ch.min(tgt_h - y0) as usize;
        let bpp = self.info.bytes_per_pixel;
        let stride = self.info.stride;
        let limit = dst_len;

        // Each glyph row's pixel line is assembled ONCE and then written to the
        // `scale` destination rows it covers.  (The first cut of this function
        // looped destination rows and indexed `glyph[ry / scale]`, which put an
        // `idiv` in the inner loop — it cost more than the copies it saved.)
        if bpp == 4 {
            // Native 32-bit rows (FP-1.3): one `u32` per glyph pixel.  The
            // framebuffer base is page aligned and every offset here is a
            // multiple of 4, so the `u32` casts are aligned.
            let pfg = self.pack(fg);
            let pbg = self.pack(bg);
            let mut line = [0u32; 16];
            for gr in 0..CHAR_H {
                let bits = glyph[gr];
                for cx in 0..CHAR_W {
                    let p = if (bits >> (7 - cx)) & 1 != 0 { pfg } else { pbg };
                    for s in 0..scale {
                        line[cx * scale + s] = p;
                    }
                }
                for rep in 0..scale {
                    let ry = gr * scale + rep;
                    if ry >= vh { break; }
                    let py = y + ry;
                    let off = (py * stride + x) * 4;
                    if off + vw * 4 > limit { continue; }
                    let d = dst.add(off) as *mut u32;
                    if to_front {
                        for i in 0..vw {
                            d.add(i).write_volatile(line[i]);
                        }
                    } else {
                        core::slice::from_raw_parts_mut(d, vw).copy_from_slice(&line[..vw]);
                    }
                }
            }
        } else if bpp == 3 {
            // This display: three bytes per pixel, Bgr or Rgb order.
            let bgr = matches!(self.info.pixel_format, PixelFormat::Bgr);
            let (fr, fgc, fb) = (
                ((fg >> 16) & 0xFF) as u8, ((fg >> 8) & 0xFF) as u8, (fg & 0xFF) as u8);
            let (br, bgc, bb) = (
                ((bg >> 16) & 0xFF) as u8, ((bg >> 8) & 0xFF) as u8, (bg & 0xFF) as u8);
            let mut line = [0u8; 48];
            for gr in 0..CHAR_H {
                let bits = glyph[gr];
                for cx in 0..CHAR_W {
                    let on = (bits >> (7 - cx)) & 1 != 0;
                    let (r, g, b) = if on { (fr, fgc, fb) } else { (br, bgc, bb) };
                    for s in 0..scale {
                        let o = (cx * scale + s) * 3;
                        if bgr {
                            line[o] = b;
                            line[o + 1] = g;
                            line[o + 2] = r;
                        } else {
                            line[o] = r;
                            line[o + 1] = g;
                            line[o + 2] = b;
                        }
                    }
                }
                let n = vw * 3;
                for rep in 0..scale {
                    let ry = gr * scale + rep;
                    if ry >= vh { break; }
                    let py = y + ry;
                    let off = (py * stride + x) * 3;
                    if off + n > limit { continue; }
                    let d = dst.add(off);
                    if to_front {
                        for i in 0..n {
                            d.add(i).write_volatile(line[i]);
                        }
                    } else {
                        core::ptr::copy_nonoverlapping(line.as_ptr(), d, n);
                    }
                }
            }
        } else {
            // Defensive: the bootloader only produces 3- and 4-bpp framebuffers,
            // so this arm is unreachable on real hardware.  One pixel at a time,
            // three bytes per pixel slot (what `put_pixel` writes).
            let bgr = matches!(self.info.pixel_format, PixelFormat::Bgr);
            let (fr, fgc, fb) = (
                ((fg >> 16) & 0xFF) as u8, ((fg >> 8) & 0xFF) as u8, (fg & 0xFF) as u8);
            let (br, bgc, bb) = (
                ((bg >> 16) & 0xFF) as u8, ((bg >> 8) & 0xFF) as u8, (bg & 0xFF) as u8);
            for gr in 0..CHAR_H {
                let bits = glyph[gr];
                for cx in 0..CHAR_W {
                    let on = (bits >> (7 - cx)) & 1 != 0;
                    let (r, g, b) = if on { (fr, fgc, fb) } else { (br, bgc, bb) };
                    for rep in 0..scale {
                        let ry = gr * scale + rep;
                        if ry >= vh { continue; }
                        let py = y + ry;
                        for s in 0..scale {
                            let px = x + cx * scale + s;
                            if px >= x + vw { continue; }
                            let off = (py * stride + px) * bpp;
                            if off + 3 > limit { continue; }
                            let d = dst.add(off);
                            if bgr {
                                d.write(b);
                                d.add(1).write(g);
                                d.add(2).write(r);
                            } else {
                                d.write(r);
                                d.add(1).write(g);
                                d.add(2).write(b);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Pack a [`Color`] as `0x00RRGGBB`, the form the draw paths take
    /// (FP-3.1 — `draw_glyph` packs again per format, so this stays the
    /// neutral middle representation).
    #[inline]
    fn pack_color(c: &Color) -> u32 {
        ((c.0 as u32) << 16) | ((c.1 as u32) << 8) | (c.2 as u32)
    }

    /// All-zero glyph: draws a solid `bg` cell (backspace erase, FP-3.1).
    const BLANK_GLYPH: [u8; 8] = [0; 8];

    /// Draw ASCII text from `s` (bytes 32–126; anything else renders as a
    /// space) at (`x`, `y`) using the 8×8 FONT.  `fg`/`bg` are `0x00RRGGBB`;
    /// `scale` is clamped to 1 or 2 and every glyph pixel becomes a `scale`×
    /// `scale` block.  Each cell is drawn by [`draw_glyph`](Self::draw_glyph),
    /// which paints the cell background and the glyph in one row-based pass —
    /// no separate `fill_rect`, no per-pixel `put_pixel` (FP-3.1).  The caller
    /// holds the WRITER lock (the free [`draw_text`] acquires it once).
    /// Advances left-to-right; clips at the right edge.
    fn draw_text(&mut self, x: i32, y: i32, s: &[u8], fg: u32, bg: u32, scale: u32) {
        let scale = if scale >= 2 { 2usize } else { 1usize };
        let cell_w = (CHAR_W * scale) as i32;
        let sw = self.info.width as i32;
        let to_front = self.buf == self.front;
        let mut cx = x;
        for &byte in s {
            let code = byte as usize;
            let glyph = if (32..=126).contains(&code) { FONT[code - 32] } else { FONT[0] };
            // SAFETY: `self.buf` is the render target (>= buf_len bytes) and the
            // glyph clips itself to the screen.
            unsafe {
                self.draw_glyph(self.buf, to_front, self.buf_len, self.info.height as i32, cx, y, &glyph, fg, bg, scale);
            }
            cx += cell_w;
            if cx >= sw { break; }
        }
    }

    /// Write a single character, advancing the cursor.
    ///
    /// - `'\n'` moves to the start of the next row.
    /// - `'\x08'` (backspace) erases the previous character and moves the cursor back.
    /// - All other printable ASCII characters are rendered using the 8×8 font.
    ///
    /// Scrolls up by one row when the cursor passes the last row.
    ///
    /// **FP-3.1/3.2.**  Every glyph is one [`draw_glyph`](Self::draw_glyph) row
    /// pass into the console render target (`con`, RAM) — not 64 `put_pixel`
    /// calls into video memory — and the touched cell is folded into
    /// [`dirty`](Self::dirty) for [`flush_console`](Self::flush_console), which
    /// [`parse_ansi`](Self::parse_ansi) presents once per batch of output.
    pub fn write_char(&mut self, c: char) {
        if c == '\n' {
            self.col = 0;
            self.row += 1;
        } else if c == '\r' {
            self.col = 0;
        } else if c == '\x08' {
            // Backspace: move cursor left one position and erase the glyph.
            if self.col > 0 {
                self.col -= 1;
            } else if self.row > 0 {
                self.row -= 1;
                // FP-3.4: `cols()` is 0 on a sub-cell framebuffer.
                self.col = if self.cols() > 0 { self.cols() - 1 } else { 0 };
            }
            let px = (self.col * CHAR_W) as i32;
            let py = (self.row * CHAR_H) as i32;
            // Erase the cell with the blank glyph (FP-3.1).  Black rather than
            // `bg` — the pre-Sprint-3 behaviour, kept so output is unchanged.
            // `con` holds absolute rows, so the draw is offset by the window.
            let to_front = self.con == self.front;
            let cy = py + (self.con_top * CHAR_H) as i32;
            unsafe {
                self.draw_glyph(self.con, to_front, self.con_len, self.con_h(), px, cy,
                    &Self::BLANK_GLYPH, 0x0000_0000, 0x0000_0000, 1);
            }
            self.mark_dirty(px, py, CHAR_W as i32, CHAR_H as i32);
        } else {
            let code = c as usize;
            let glyph = if (32..=126).contains(&code) {
                FONT[code - 32]
            } else {
                FONT[0]
            };

            let px = (self.col * CHAR_W) as i32;
            let py = (self.row * CHAR_H) as i32;
            // FP-3.1: one row-based pass paints the cell background *and* the
            // glyph — no separate `fill_rect`, no per-pixel stores.
            let to_front = self.con == self.front;
            let fg = Self::pack_color(&self.fg);
            let bg = Self::pack_color(&self.bg);
            // `con` holds absolute rows, so the draw is offset by the window.
            let cy = py + (self.con_top * CHAR_H) as i32;
            unsafe {
                self.draw_glyph(self.con, to_front, self.con_len, self.con_h(), px, cy, &glyph, fg, bg, 1);
            }
            self.mark_dirty(px, py, CHAR_W as i32, CHAR_H as i32);

            self.col += 1;
            if self.col >= self.cols() {
                self.col = 0;
                self.row += 1;
            }
        }

        // Scroll when we go past the last row.
        let total_rows = self.rows();
        if self.row >= total_rows {
            self.scroll_up();
            // FP-3.4: `rows()` is 0 on a framebuffer under one cell tall, where
            // `rows() - 1` would wrap to `usize::MAX`.
            self.row = if total_rows > 0 { total_rows - 1 } else { 0 };
        }
    }

    /// Zero the console render target and reset the cursor to (0, 0).
    ///
    /// **FP-3.2.**  With a console back buffer this zeroes **RAM** and presents
    /// the whole screen in one block copy, so video memory is written once and
    /// the buffer [`scroll_up`](Self::scroll_up) shifts is never read back from
    /// the display.  Without one (`con == front`) it is the old whole-framebuffer
    /// zero, unchanged.
    pub fn clear_screen(&mut self) {
        // SAFETY: `con` is a live render target of at least `con_len` bytes.
        unsafe {
            core::ptr::write_bytes(self.con, 0, self.con_len);
        }
        self.col = 0;
        self.row = 0;
        // FP-3.2: the scrollback window resets with the screen.
        self.con_top = 0;
        // The whole screen changed.
        self.dirty = [0, 0, self.info.width as usize, self.info.height as usize];
        self.flush_console();
    }

    fn clear_line(&mut self) {
        self.fill_con(0, (self.row * CHAR_H) as i32,
            (self.cols() * CHAR_W) as i32, CHAR_H as i32,
            Self::pack_color(&self.bg));
        self.col = 0;
    }
}

// ---------------------------------------------------------------------------
// fmt::Write — enables write!() / format_args!() on VgaBuffer
// ---------------------------------------------------------------------------

impl Write for VgaBuffer {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.parse_ansi(s);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Global writer — initialised once at boot, then used by print!/println!
// ---------------------------------------------------------------------------

static WRITER: Mutex<Option<VgaBuffer>> = Mutex::new(None);

/// `true` while any context holds [`WRITER`] — read by the preemption
/// watchdog (`engine::note_pit_tick`) so it never force-suspends a task
/// mid-blit (E1 finding #7: that suspended holder deadlocks every waiter,
/// including the scheduler that would have resumed it).
///
/// FP-3.4: this used to carry a copy of [`lock_or_die`]'s doc comment (the
/// bounded-spin deadlock report) stacked above its own; the two functions are
/// unrelated and the duplicate described the wrong one.
pub fn writer_held() -> bool {
    WRITER.is_locked()
}

/// Who took `WRITER` last, for the deadlock report below.  Written only
/// while the lock is held, so it is race-free by construction.
static mut WRITER_HOLDER: (&'static str, usize, bool) = ("<none>", 0, false);

/// E1 finding #7 diagnostic: bounded spin before taking [`WRITER`].
///
/// Legitimate hold times are microseconds to ~1 ms (one framebuffer blit).
/// If the lock stays held for orders of magnitude longer than that, whoever
/// holds it is never going to release it and every waiter livelocks silently
/// — which is exactly what the shell's echo does when it stops mid-command
/// while DOOM renders.  Report the site and hang so the serial shows what
/// happened instead of the guest just going quiet.
///
/// The report goes to the **serial port directly**, bypassing the VGA path:
/// printing through [`crate::println!`] would take `WRITER` again and spin
/// forever on the very lock we are reporting about (the same re-entrancy the
/// kernel's panic handler used to have — see `main.rs`).
#[cold]
fn lock_or_die(name: &'static str) -> spin::mutex::MutexGuard<'static, Option<VgaBuffer>> {
    let mut spins: u64 = 0;
    while WRITER.is_locked() {
        spins += 1;
        if spins > 1_000_000_000 {
            let (holder, hslot, hrun) = unsafe { WRITER_HOLDER };
            crate::drivers::serial::write_str(&alloc::format!(
                "VGA DEADLOCK: {} waited on WRITER > 1e9 spins; never released. \
                 holder={} slot={} running={}\n",
                name, holder, hslot, hrun));
            loop {
                core::hint::spin_loop();
            }
        }
    }
    let g = WRITER.lock();
    unsafe {
        WRITER_HOLDER = (name, crate::wasm::engine::current_task_slot(),
                         crate::wasm::engine::task_running());
    }
    g
}

/// Initialise the global writer from the bootloader framebuffer.
/// Must be called before any print!/println! use.
pub fn init(buf: &mut [u8], info: FrameBufferInfo) {
    let mut w = lock_or_die("init");
    *w = Some(VgaBuffer::new(buf, info));
    if let Some(vga) = w.as_mut() {
        // FP-3.2: hand the console a RAM render target before the first draw, so
        // glyph writes and `scroll_up` never touch video memory.
        vga.enable_con_back_buffer();
        vga.clear_screen();
    }
}

/// Clear the screen and reset the cursor to (0, 0).
/// Gated in GUI mode so a shell `clear` can't wipe the WM's framebuffer.
pub fn clear_screen() {
    if GUI_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    if let Some(w) = lock_or_die("clear_screen").as_mut() {
        w.clear_screen();
    }
}

/// Framebuffer dimensions in pixels.  Returns `(0, 0)` if not initialised.
pub fn dims() -> (i32, i32) {
    if let Some(w) = lock_or_die("dims").as_ref() {
        (w.info.width as i32, w.info.height as i32)
    } else {
        (0, 0)
    }
}

/// Snapshot of the framebuffer metadata (pixel format, stride, bytes per
/// pixel) for diagnostics and benchmarks.  `None` before [`init`].
pub fn fb_info() -> Option<FrameBufferInfo> {
    lock_or_die("fb_info").as_ref().map(|w| w.info)
}

/// Back buffer capacity: sized for up to 1920×1080 at 4 bpp.  A framebuffer
/// larger than this simply stays single-buffered ([`begin_double_buffer`]
/// returns false for it — FP-1.6).
const BACK_BUF_SIZE: usize = 1920 * 1080 * 4;

/// Back buffer for double-buffered GUI rendering, aligned to 4096 so the
/// `u32` pixel fast path in [`VgaBuffer::fill_rect`] can cast row pointers
/// without an alignment fault (FP-1.4).  A bare `[u8; N]` static is only
/// 1-aligned; the `#[repr(align)]` wrapper guarantees the framebuffer-sized
/// u32 rows stay aligned.
#[repr(align(4096))]
struct BackBuf([u8; BACK_BUF_SIZE]);

static mut BACK_BUF: BackBuf = BackBuf([0; BACK_BUF_SIZE]);

/// Enable double buffering for GUI rendering — called by `gui_acquire` when a
/// task takes exclusive screen ownership.  See [`VgaBuffer::begin_double_buffer`].
pub fn begin_double_buffer() -> bool {
    let mut w = lock_or_die("vga::begin_double_buffer");
    match w.as_mut() {
        Some(b) => b.begin_double_buffer(
            // `BackBuf` is a newtype over the byte array, so its address is
            // the array start (and carries the 4096 alignment).
            core::ptr::addr_of_mut!(BACK_BUF) as *mut u8,
            BACK_BUF_SIZE,
        ),
        None => false,
    }
}

/// Present the rendered frame to the physical framebuffer — called by
/// `fb_present`.  A no-op when not double buffering.
pub fn present() {
    if let Some(w) = lock_or_die("vga::present").as_mut() {
        w.present();
    }
}

/// Present only a rect of the rendered frame — called by `fb_present_area`.
/// See [`VgaBuffer::present_area`].
pub fn present_area(x: i32, y: i32, w: i32, h: i32) {
    if let Some(vb) = lock_or_die("vga::present_area").as_mut() {
        vb.present_area(x, y, w, h);
    }
}

/// Disable double buffering — called by `gui_release`.  The render target
/// reverts to the physical framebuffer; the last presented frame stays up.
pub fn end_double_buffer() {
    if let Some(w) = lock_or_die("vga::end_double_buffer").as_mut() {
        w.end_double_buffer();
    }
}

/// Blit a packed pixel buffer to the top-left of the framebuffer.
///
/// `buf` contains `width * height` little-endian u32 pixels, each packed as
/// `0x00RRGGBB`.  Bytes are read individually so `buf` may have any alignment.
/// Acquires the framebuffer lock **once** for the whole operation.
///
/// **Sprint 2 (FP-2.2/2.3).**  This blit is inherently 1:1 (no scaling), so the
/// win over the old per-pixel loop is structural: the destination column count is
/// clipped to the row capacity once, the destination bounds check runs **once per
/// row** (the source is packed and length-checked up front, so every source row is
/// in bounds by construction — no per-pixel `buf.len()` check), and the
/// pixel-format / volatile branches are hoisted into four specialised row loops.
/// Output is bit-identical for every `width <= stride` (all real callers — the
/// emulator `fb_blit` path blits at or below the screen width).
///
/// **3 bpp note (FP-2.2).**  The source is 4 bpp and this display is 3 bpp, so a
/// 1:1 blit is a per-pixel 4→3 byte compaction, not a `copy_nonoverlapping` — the
/// densities differ.  See [`blit_scaled_nearest`]'s note for the 4 bpp back-buffer
/// redesign that would make this a pure row copy.
pub fn blit_rgb32(buf: &[u8], width: usize, height: usize) {
    if buf.len() < width.saturating_mul(height).saturating_mul(4) { return; }
    if let Some(w) = lock_or_die("blit_rgb32").as_mut() {
        let bpp    = w.info.bytes_per_pixel;
        let stride = w.info.stride;
        let bgr    = matches!(w.info.pixel_format, PixelFormat::Bgr);
        // FP-1.5 / FP-2.2: volatile only when drawing straight to the physical
        // framebuffer.  (The emulator `fb_blit` path is single-buffered, so this
        // is normally the volatile branch; the plain branch keeps the function
        // correct if it is ever called while double-buffered.)
        let to_front = w.buf == w.front;
        // Clip to the row's pixel capacity once: a blit wider than `stride` would
        // otherwise spill into the next row.  Real callers are never wider.
        let cols = width.min(stride);
        if cols == 0 || height == 0 { return; }
        for y in 0..height {
            // Source row `y` is packed at `y * width * 4` and fully in bounds
            // (the upfront length check covers all `height` rows) — FP-2.3: no
            // per-pixel source check.  Destination: one bounds check per row;
            // the row's last pixel has the largest offset.
            let src_row = y * width * 4;
            let dst_row = (y * stride) * bpp;
            if (y * stride + cols - 1) * bpp + bpp > w.buf_len { continue; }
            let mut sp = unsafe { buf.as_ptr().add(src_row) };
            let mut dp = unsafe { w.buf.add(dst_row) };
            unsafe {
                if bgr {
                    if to_front {
                        for _ in 0..cols {
                            dp.write_volatile(sp.read());
                            dp.add(1).write_volatile(sp.add(1).read());
                            dp.add(2).write_volatile(sp.add(2).read());
                            sp = sp.add(4);
                            dp = dp.add(bpp);
                        }
                    } else {
                        for _ in 0..cols {
                            dp.write(sp.read());
                            dp.add(1).write(sp.add(1).read());
                            dp.add(2).write(sp.add(2).read());
                            sp = sp.add(4);
                            dp = dp.add(bpp);
                        }
                    }
                } else {
                    if to_front {
                        for _ in 0..cols {
                            dp.write_volatile(sp.add(2).read());
                            dp.add(1).write_volatile(sp.add(1).read());
                            dp.add(2).write_volatile(sp.read());
                            sp = sp.add(4);
                            dp = dp.add(bpp);
                        }
                    } else {
                        for _ in 0..cols {
                            dp.write(sp.add(2).read());
                            dp.add(1).write(sp.add(1).read());
                            dp.add(2).write(sp.read());
                            sp = sp.add(4);
                            dp = dp.add(bpp);
                        }
                    }
                }
            }
        }
    }
}

/// Nearest-neighbour scale a `0x00RRGGBB` source into a destination rect on the
/// framebuffer, in **one** lock cycle.  Used by the WM to composite a GUI app's
/// window surface (DE epic, Sprint 3).
///
/// `src` holds little-endian u32 pixels (`0x00RRGGBB`, bytes `[B, G, R, 0]` — the
/// layout `blit_rgb32` reads), laid out at `src_stride` bytes per row.  A surface
/// is stored at a fixed `SURF_MAX_W` stride, so `src_stride` is passed explicitly
/// rather than assumed to be `src_w * 4`.  Destination pixel `(dx + x, dy + y)`
/// samples source pixel `(x * src_w / dst_w, y * src_h / dst_h)` (nearest
/// neighbour), so the frame scales up or down to fit the window.  The destination
/// is clipped to the screen; a zero dimension is a no-op.
///
/// **Sprint 2 (FP-2.1/2.3)** removes the per-pixel work from this hot compositing
/// path: the destination is clipped to the screen **once**, the source column is
/// advanced **incrementally** (one division per row, then a single add/compare per
/// column — never a per-pixel `x * src_w / dst_w`), the source and destination
/// bounds checks run **once per row**, and the pixel-format / volatile branches
/// are hoisted out of the inner loop into four specialised row loops.  The output
/// is bit-identical to the previous per-pixel version (same `floor` sampling, same
/// bytes, same clipping).
///
/// **3 bpp note (FP-2.2).**  The source is 4 bpp but this display is 3 bpp, so a
/// 1:1 blit is a per-pixel 4→3 byte compaction, *not* a `copy_nonoverlapping`:
/// the memcpy fast path needs equal source/destination density, which a 4 bpp
/// source → 3 bpp destination does not have.  The Sprint-2 win here is the
/// hoisted division / branch / bounds-check, not a memcpy.  (A 4 bpp back buffer
/// — converting 4→3 only at present — would make 1:1 a pure row copy; that is a
/// larger redesign, deferred.)
#[allow(clippy::too_many_arguments)]
pub fn blit_scaled_nearest(
    src: &[u8], src_w: usize, src_h: usize, src_stride: usize,
    dx: i32, dy: i32, dst_w: usize, dst_h: usize,
) {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 { return; }
    if src_stride < src_w * 4 { return; }
    if let Some(w) = lock_or_die("blit_scaled_nearest").as_mut() {
        let bpp    = w.info.bytes_per_pixel;
        let stride = w.info.stride;
        let bgr    = matches!(w.info.pixel_format, PixelFormat::Bgr);
        // FP-1.5 / FP-2.1: volatile only when drawing straight to the physical
        // framebuffer (single-buffered); the RAM back buffer gets plain stores.
        let to_front = w.buf == w.front;
        let scr_w  = w.info.width as i32;
        let scr_h  = w.info.height as i32;
        let (sw, sh, dw, dh) = (src_w as i32, src_h as i32, dst_w as i32, dst_h as i32);

        // FP-2.1: clip the destination rect to the screen once.  `cx0..cx1` /
        // `cy0..cy1` are the on-screen part; pixels outside are never touched.
        let cx0 = dx.max(0);
        let cx1 = (dx + dw).min(scr_w);
        let cy0 = dy.max(0);
        let cy1 = (dy + dh).min(scr_h);
        if cx0 >= cx1 || cy0 >= cy1 { return; }
        let ncols = (cx1 - cx0) as usize;

        // Source column for the first on-screen destination column, computed once
        // and then advanced incrementally (FP-2.1).  `sx = floor(lx * sw / dw)`
        // stays in `[0, src_w - 1]` for every `lx < dst_w`, so the advance needs
        // no clamp — `rem` tracks `lx * sw - sx * dw` (kept in `[0, dw)`).
        let lx0  = (cx0 - dx) as usize;
        let sx0  = ((lx0 as i32 * sw) / dw).clamp(0, src_w as i32 - 1) as usize;
        let swi  = sw as i64;
        let dwi  = dw as i64;
        let rem0 = (lx0 as i64 * swi) - (sx0 as i64 * dwi);

        for py in cy0..cy1 {
            // Nearest-neighbour source row: one division per row (FP-2.1).
            let ly = (py - dy) as usize;
            let sy = ((ly as i32 * sh) / dh).clamp(0, src_h as i32 - 1) as usize;
            let src_row = sy * src_stride;
            // FP-2.3: one source-bounds check per row.  The largest source offset
            // this row reads is `src_row + src_w * 4`, so a single check covers
            // every pixel — equivalent to the old per-pixel `i + 4` check for the
            // well-formed (full-size) sources both callers pass.
            if src_row + src_w * 4 > src.len() { continue; }
            // FP-2.3: one destination-bounds check per row; the row's last pixel
            // has the largest offset, so checking it covers the whole row.
            let dst_row = (py as usize * stride + cx0 as usize) * bpp;
            if (py as usize * stride + (cx1 - 1) as usize) * bpp + bpp > w.buf_len { continue; }

            // `sp` points at this row's first sampled source pixel and advances
            // by 4 each time the source column increments; `dp` walks the dest
            // row by `bpp`.  Neither needs a multiply or a divide per pixel.
            let mut sp = unsafe { src.as_ptr().add(src_row + sx0 * 4) };
            let mut dp = unsafe { w.buf.add(dst_row) };
            let mut rem = rem0;
            // FP-2.1: format and volatile hoisted into four specialised loops.
            unsafe {
                if bgr {
                    if to_front {
                        for _ in 0..ncols {
                            dp.write_volatile(sp.read());
                            dp.add(1).write_volatile(sp.add(1).read());
                            dp.add(2).write_volatile(sp.add(2).read());
                            rem += swi;
                            while rem >= dwi { rem -= dwi; sp = sp.add(4); }
                            dp = dp.add(bpp);
                        }
                    } else {
                        for _ in 0..ncols {
                            dp.write(sp.read());
                            dp.add(1).write(sp.add(1).read());
                            dp.add(2).write(sp.add(2).read());
                            rem += swi;
                            while rem >= dwi { rem -= dwi; sp = sp.add(4); }
                            dp = dp.add(bpp);
                        }
                    }
                } else {
                    if to_front {
                        for _ in 0..ncols {
                            dp.write_volatile(sp.add(2).read());
                            dp.add(1).write_volatile(sp.add(1).read());
                            dp.add(2).write_volatile(sp.read());
                            rem += swi;
                            while rem >= dwi { rem -= dwi; sp = sp.add(4); }
                            dp = dp.add(bpp);
                        }
                    } else {
                        for _ in 0..ncols {
                            dp.write(sp.add(2).read());
                            dp.add(1).write(sp.add(1).read());
                            dp.add(2).write(sp.read());
                            rem += swi;
                            while rem >= dwi { rem -= dwi; sp = sp.add(4); }
                            dp = dp.add(bpp);
                        }
                    }
                }
            }
        }
    }
}

/// Write one pixel directly to the framebuffer, bypassing the text cursor.
///
/// `x` and `y` are pixel coordinates from the top-left corner.  Out-of-bounds
/// coordinates are silently ignored.  `rgb` is packed as `0x00RRGGBB`; the
/// function converts to the actual framebuffer pixel format automatically.
pub fn set_pixel(x: i32, y: i32, rgb: u32) {
    if x < 0 || y < 0 { return; }
    let r = ((rgb >> 16) & 0xFF) as u8;
    let g = ((rgb >>  8) & 0xFF) as u8;
    let b = ( rgb        & 0xFF) as u8;
    if let Some(w) = lock_or_die("set_pixel").as_mut() {
        w.put_pixel(x as usize, y as usize, r, g, b);
    }
}

/// Fill a solid-color rectangle (`rgb` = `0x00RRGGBB`) at (`x`, `y`) with
/// size (`w`, `h`) pixels, clipped to the framebuffer.  One lock acquisition.
/// Backs the `fb_rect` host fn (WM epic, Sprint 1).
pub fn fill_rect(x: i32, y: i32, w: i32, h: i32, rgb: u32) {
    if let Some(vb) = lock_or_die("fill_rect").as_mut() {
        vb.fill_rect(x, y, w, h, rgb);
    }
}

/// Fill a rect with a 2×2 checkerboard dither (`fg` squares on `bg`), clipped
/// to the framebuffer.  One lock acquisition.  Backs the `fb_pattern` host fn
/// (E6 epic: the desktop pattern setting).
pub fn fill_pattern(x: i32, y: i32, w: i32, h: i32, fg: u32, bg: u32) {
    if let Some(vb) = lock_or_die("fill_pattern").as_mut() {
        vb.fill_pattern(x, y, w, h, fg, bg);
    }
}

/// Draw ASCII text from `s` (bytes 32–126; anything else → space) at
/// (`x`, `y`) using the kernel 8×8 FONT.  `fg`/`bg` are `0x00RRGGBB`; `scale`
/// is clamped to 1 or 2.  One lock acquisition.  Backs the `fb_text` host fn.
pub fn draw_text(x: i32, y: i32, s: &[u8], fg: u32, bg: u32, scale: u32) {
    if let Some(vb) = lock_or_die("draw_text").as_mut() {
        vb.draw_text(x, y, s, fg, bg, scale);
    }
}

/// Read one pixel as `0x00RRGGBB`; returns 0 if out of bounds.  Test /
/// assertion hook for the WM selftest (golden-pixel checks).  One lock.
///
/// **FP-2.6.**  This is the sanctioned framebuffer *reader* — a test / assertion
/// hook, never a draw hot path.  It reads the render target `buf`: the RAM back
/// buffer while double-buffered, the physical framebuffer only when
/// single-buffered.  It is not on any per-frame path.
pub fn get_pixel(x: i32, y: i32) -> u32 {
    if x < 0 || y < 0 { return 0; }
    if let Some(vb) = lock_or_die("get_pixel").as_ref() {
        let bpp = vb.info.bytes_per_pixel;
        let off = (y as usize).saturating_mul(vb.info.stride).saturating_add(x as usize).saturating_mul(bpp);
        if off + bpp > vb.buf_len { return 0; }
        // SAFETY: bounds checked above; read-only access to valid framebuffer.
        unsafe {
            let (r, g, b) = match vb.info.pixel_format {
                PixelFormat::Bgr => (
                    *vb.buf.add(off + 2), *vb.buf.add(off + 1), *vb.buf.add(off),
                ),
                _ => (
                    *vb.buf.add(off), *vb.buf.add(off + 1), *vb.buf.add(off + 2),
                ),
            };
            ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
        }
    } else {
        0
    }
}

/// Capacity of [`_print`]'s fixed formatting buffer (FP-3.3).  Output longer
/// than this falls back to a heap allocation, so an ordinary prompt or status
/// line never touches the allocator.
const PRINT_BUF: usize = 1024;

/// A [`Write`] over a fixed stack buffer that records overflow instead of
/// allocating (FP-3.3).  [`_print`] formats into one of these so the common
/// case does no heap work; on overflow it falls back to `alloc::format!`
/// rather than truncating, because a cut string could split an escape sequence
/// — the very thing formatting the whole string up front exists to prevent.
struct FixedWriter<'a> {
    buf: &'a mut [u8],
    n: usize,
    overflowed: bool,
}

impl Write for FixedWriter<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let end = self.n + s.len();
        if end > self.buf.len() {
            self.overflowed = true;
            return Err(core::fmt::Error);
        }
        self.buf[self.n..end].copy_from_slice(s.as_bytes());
        self.n = end;
        Ok(())
    }
}

/// Called by the print! macro — writes to the VGA framebuffer only.
/// The print! macro also calls serial::_print separately.
///
/// **FP-3.3.**  Formats into a fixed stack buffer and parses escape parameters
/// from a fixed array, so the VGA half of `print!` no longer allocates per call
/// (epic finding #7); only output longer than [`PRINT_BUF`] takes the heap.
pub fn _print(args: core::fmt::Arguments) {
    // GUI mode: a task exclusively owns the framebuffer, so kernel text is
    // muted here (the serial half of print! still logs it).  See GUI_ACTIVE.
    if GUI_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    // Format to a complete string first so the ANSI parser never sees a
    // sequence split across multiple write_str calls (which write_fmt does
    // for each literal piece and argument in a format string separately).
    let mut buf = [0u8; PRINT_BUF];
    let mut w = FixedWriter { buf: &mut buf, n: 0, overflowed: false };
    let _ = w.write_fmt(args);
    if w.overflowed {
        // Longer than the fixed buffer — the pre-FP-3.3 path, unchanged.
        let s = alloc::format!("{}", args);
        if let Some(vb) = lock_or_die("_print").as_mut() {
            vb.parse_ansi(&s);
        }
        return;
    }
    // SAFETY-free: every piece written above came from a `&str`, so the
    // concatenation is valid UTF-8.
    let s = core::str::from_utf8(&w.buf[..w.n]).unwrap_or("");
    if let Some(vb) = lock_or_die("_print").as_mut() {
        vb.parse_ansi(s);
    }
}