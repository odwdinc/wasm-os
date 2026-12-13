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
use alloc::string::String;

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
    info: FrameBufferInfo,
    col: usize,       // current character column
    row: usize,       // current character row
    saved_col: usize, // last ESC[s position
    saved_row: usize,
    fg: Color,
    bg: Color,
}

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
            info,
            col: 0,
            row: 0,
            saved_col: 0,
            saved_row: 0,
            fg: Color::BRIGHT_WHITE,
            bg: Color::BLACK,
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

    /// Scroll the framebuffer up by one character row and clear the last row.
    ///
    /// **FP-2.6 / Sprint 3 target.**  When the console is single-buffered
    /// (`buf == front` — the shell case) this *reads* the physical framebuffer to
    /// shift rows: the last non-test framebuffer readback in a hot path (every
    /// newline at the bottom of the screen, `(rows-1) × row_bytes` of it).  The
    /// Sprint-2 blit/present paths never read the framebuffer (they write it, or
    /// read the RAM back buffer), so this is the only reader left outside tests;
    /// Sprint 3's FP-3.2 renders the console into a RAM back buffer so `scroll_up`
    /// stops touching video memory entirely.
    fn scroll_up(&mut self) {
        let bpp = self.info.bytes_per_pixel;
        let stride = self.info.stride;
        let row_bytes = CHAR_H * stride * bpp;
        let total_rows = self.rows();
        if total_rows == 0 {
            return;
        }
        // SAFETY: buf is a valid allocation of buf_len bytes.
        unsafe {
            // Shift every row except the first up by one character row.
            core::ptr::copy(
                self.buf.add(row_bytes),
                self.buf,
                (total_rows - 1) * row_bytes,
            );
            // Blank the last character row.
            core::ptr::write_bytes(
                self.buf.add((total_rows - 1) * row_bytes),
                0,
                row_bytes,
            );
        }
    }

    fn parse_ansi(&mut self, s: &str) {
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c != '\x1B' {
                self.write_char(c);
                continue;
            }
            // Only handle CSI sequences (ESC [).
            if chars.next() != Some('[') {
                continue;
            }
            // Read digits and semicolons until the command character.
            let mut param_str = String::new();
            let cmd = loop {
                match chars.next() {
                    Some(c) if c.is_ascii_digit() || c == ';' => param_str.push(c),
                    Some(c) => break c,
                    None => return,
                }
            };
            // Parse up to two numeric params (0 means "use default").
            let mut p = [0usize; 2];
            for (i, part) in param_str.splitn(3, ';').take(2).enumerate() {
                p[i] = part.parse().unwrap_or(0);
            }
            match cmd {
                'm' => {
                    // SGR — may carry multiple codes separated by ';'.
                    if param_str.is_empty() {
                        self.set_color(0);
                    } else {
                        for part in param_str.split(';') {
                            self.set_color(part.parse::<u8>().unwrap_or(0));
                        }
                    }
                }
                'J' => match p[0] {
                    0 => self.clear_to_end_of_screen(),
                    1 => self.clear_to_start_of_screen(),
                    2 => self.clear_screen(),
                    _ => {}
                },
                'K' => match p[0] {
                    0 => self.clear_to_end_of_line(),
                    1 => self.clear_to_start_of_line(),
                    2 => self.clear_line(),
                    _ => {}
                },
                'H' | 'f' => {
                    // Cursor position: 1-based row;col, default 1;1 → 0-based 0;0.
                    let row = p[0].saturating_sub(1);
                    let col = p[1].saturating_sub(1);
                    self.set_cursor_position(row, col);
                }
                // Cursor up — stay in column
                'A' => { self.row = self.row.saturating_sub(p[0].max(1)); }
                // Cursor previous line — move up and reset to col 0
                'F' => { self.row = self.row.saturating_sub(p[0].max(1)); self.col = 0; }
                // Cursor down — stay in column
                'B' => {
                    self.row = (self.row + p[0].max(1)).min(self.rows().saturating_sub(1));
                }
                // Cursor next line — move down and reset to col 0
                'E' => {
                    self.row = (self.row + p[0].max(1)).min(self.rows().saturating_sub(1));
                    self.col = 0;
                }
                // Cursor right
                'C' => {
                    self.col = (self.col + p[0].max(1)).min(self.cols().saturating_sub(1));
                }
                // Cursor left
                'D' => { self.col = self.col.saturating_sub(p[0].max(1)); }
                // Cursor to column (1-based)
                'G' => {
                    self.col = p[0].saturating_sub(1).min(self.cols().saturating_sub(1));
                }
                // Cursor to row (1-based)
                'd' => {
                    self.row = p[0].saturating_sub(1).min(self.rows().saturating_sub(1));
                }
                // Save / restore cursor position
                's' => { self.saved_row = self.row; self.saved_col = self.col; }
                'u' => { self.row = self.saved_row; self.col = self.saved_col; }
                // Insert / delete lines at cursor row
                'L' => self.insert_lines(p[0].max(1)),
                'M' => self.delete_lines(p[0].max(1)),
                _ => {}
            }
        }
    }

    fn set_cursor_position(&mut self, row: usize, col: usize) {
        self.row = row.min(self.rows() - 1);
        self.col = col.min(self.cols() - 1);
    }

    /// Erase from cursor to end of screen (cursor row partial + all rows below).
    fn clear_to_end_of_screen(&mut self) {
        self.clear_to_end_of_line();
        let next_row = self.row + 1;
        let total_rows = self.rows();
        if next_row < total_rows {
            let row_bytes = CHAR_H * self.info.stride * self.info.bytes_per_pixel;
            unsafe {
                core::ptr::write_bytes(
                    self.buf.add(next_row * row_bytes),
                    0,
                    (total_rows - next_row) * row_bytes,
                );
            }
        }
    }

    /// Erase from start of screen to cursor (all rows above + cursor row partial).
    fn clear_to_start_of_screen(&mut self) {
        let row_bytes = CHAR_H * self.info.stride * self.info.bytes_per_pixel;
        if self.row > 0 {
            unsafe {
                core::ptr::write_bytes(self.buf, 0, self.row * row_bytes);
            }
        }
        self.clear_to_start_of_line();
    }

    /// Erase from cursor to end of the current line.
    fn clear_to_end_of_line(&mut self) {
        let py = self.row * CHAR_H;
        let start_px = self.col * CHAR_W;
        for row_i in 0..CHAR_H {
            for col_i in start_px..self.cols() * CHAR_W {
                self.put_pixel(col_i, py + row_i, self.bg.0, self.bg.1, self.bg.2);
            }
        }
    }

    /// Erase from start of the current line to (and including) the cursor cell.
    fn clear_to_start_of_line(&mut self) {
        let py = self.row * CHAR_H;
        let end_px = (self.col + 1) * CHAR_W;
        for row_i in 0..CHAR_H {
            for col_i in 0..end_px {
                self.put_pixel(col_i, py + row_i, self.bg.0, self.bg.1, self.bg.2);
            }
        }
    }

    /// Insert `n` blank lines at the cursor row, pushing existing lines down.
    /// Lines that scroll past the bottom are discarded.
    fn insert_lines(&mut self, n: usize) {
        let total_rows = self.rows();
        let n = n.min(total_rows - self.row);
        let row_bytes = CHAR_H * self.info.stride * self.info.bytes_per_pixel;
        let rows_to_move = total_rows - self.row - n;
        if rows_to_move > 0 {
            unsafe {
                core::ptr::copy(
                    self.buf.add(self.row * row_bytes),
                    self.buf.add((self.row + n) * row_bytes),
                    rows_to_move * row_bytes,
                );
            }
        }
        unsafe {
            core::ptr::write_bytes(self.buf.add(self.row * row_bytes), 0, n * row_bytes);
        }
    }

    /// Delete `n` lines starting at the cursor row, pulling lines below up.
    /// Blank lines fill in at the bottom.
    fn delete_lines(&mut self, n: usize) {
        let total_rows = self.rows();
        let n = n.min(total_rows - self.row);
        let row_bytes = CHAR_H * self.info.stride * self.info.bytes_per_pixel;
        let rows_to_move = total_rows - self.row - n;
        if rows_to_move > 0 {
            unsafe {
                core::ptr::copy(
                    self.buf.add((self.row + n) * row_bytes),
                    self.buf.add(self.row * row_bytes),
                    rows_to_move * row_bytes,
                );
            }
        }
        unsafe {
            core::ptr::write_bytes(
                self.buf.add((total_rows - n) * row_bytes),
                0,
                n * row_bytes,
            );
        }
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

    /// Pointer to pixel `(x, y)` in the render target (FP-1.3).  Pixel
    /// coordinates; the caller has clipped them to the screen and holds the
    /// WRITER lock.
    ///
    /// # Safety
    /// `x`/`y` must address a pixel inside the framebuffer (`buf_len` bytes
    /// from `buf`); the framebuffer base is valid for the kernel's lifetime.
    #[inline]
    unsafe fn row_ptr(&self, y: usize, x: usize) -> *mut u8 {
        self.buf.add((y * self.info.stride + x) * self.info.bytes_per_pixel)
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
    fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32) {
        if w <= 0 || h <= 0 { return; }
        let sw = self.info.width as i32;
        let sh = self.info.height as i32;
        let x0 = x.max(0).min(sw);
        let y0 = y.max(0).min(sh);
        let x1 = x.saturating_add(w).max(x0).min(sw);
        let y1 = y.saturating_add(h).max(y0).min(sh);
        if x0 >= x1 || y0 >= y1 { return; }
        let bpp = self.info.bytes_per_pixel;
        let stride = self.info.stride;
        let count = (x1 - x0) as usize;
        // Volatile only when drawing straight to the physical framebuffer.
        let to_front = self.buf == self.front;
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
                if row_start.saturating_add(count.saturating_mul(4)) > self.buf_len { break; }
                // SAFETY: row bounds checked above; buf is valid.
                unsafe {
                    let row = self.row_ptr(py as usize, x0 as usize) as *mut u32;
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
                if row_start.saturating_add(count.saturating_mul(bpp)) > self.buf_len { break; }
                // SAFETY: row bounds checked above; buf is valid.
                unsafe {
                    let base = self.buf.add(row_start);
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

    /// Draw ASCII text from `s` (bytes 32–126; anything else renders as a
    /// space) at (`x`, `y`) using the 8×8 FONT.  `fg`/`bg` are `0x00RRGGBB`;
    /// `scale` is clamped to 1 or 2 (each glyph pixel becomes scale×scale).
    /// Each cell is filled with `bg` first, then the glyph pixels drawn in
    /// `fg`.  The caller holds the WRITER lock (the free [`draw_text`]
    /// acquires it once).  Advances left-to-right; clips at the right edge.
    fn draw_text(&mut self, x: i32, y: i32, s: &[u8], fg: u32, bg: u32, scale: u32) {
        let scale = if scale >= 2 { 2usize } else { 1usize };
        let fr = ((fg >> 16) & 0xFF) as u8;
        let fgc = ((fg >> 8) & 0xFF) as u8;
        let fb = (fg & 0xFF) as u8;
        let cell_w = (CHAR_W * scale) as i32;
        let cell_h = (CHAR_H * scale) as i32;
        let sw = self.info.width as i32;
        let mut cx = x;
        for &byte in s {
            let code = byte as usize;
            let glyph = if (32..=126).contains(&code) { FONT[code - 32] } else { FONT[0] };
            // Cell background.
            self.fill_rect(cx, y, cell_w, cell_h, bg);
            // Glyph pixels as scale×scale blocks (skip off-screen).
            for (row_i, &row_bits) in glyph.iter().enumerate() {
                for col_i in 0..CHAR_W {
                    if (row_bits >> (7 - col_i)) & 1 == 1 {
                        let px = cx + col_i as i32 * scale as i32;
                        let py = y + row_i as i32 * scale as i32;
                        if px >= 0 && py >= 0 && px < sw && (py as usize) < self.info.height {
                            self.put_pixel(px as usize, py as usize, fr, fgc, fb);
                        }
                    }
                }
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
                self.col = self.cols() - 1;
            }
            let px = self.col * CHAR_W;
            let py = self.row * CHAR_H;
            for row_i in 0..CHAR_H {
                for col_i in 0..CHAR_W {
                    self.put_pixel(px + col_i, py + row_i, 0, 0, 0);
                }
            }
        } else {
            let code = c as usize;
            let glyph = if (32..=126).contains(&code) {
                FONT[code - 32]
            } else {
                FONT[0]
            };

            let px = self.col * CHAR_W;
            let py = self.row * CHAR_H;

            for (row_i, &row_bits) in glyph.iter().enumerate() {
                for col_i in 0..CHAR_W {
                    if (row_bits >> (7 - col_i)) & 1 == 1 {
                        self.put_pixel(px + col_i, py + row_i, self.fg.0, self.fg.1, self.fg.2);
                    } else {
                        self.put_pixel(px + col_i, py + row_i, self.bg.0, self.bg.1, self.bg.2);
                    }
                }
            }

            self.col += 1;
            if self.col >= self.cols() {
                self.col = 0;
                self.row += 1;
            }
        }

        // Scroll when we go past the last row.
        if self.row >= self.rows() {
            self.scroll_up();
            self.row = self.rows() - 1;
        }
    }

    /// Zero the entire framebuffer and reset the cursor to (0, 0).
    pub fn clear_screen(&mut self) {
        // SAFETY: buf and buf_len describe the full framebuffer allocation.
        unsafe {
            core::ptr::write_bytes(self.buf, 0, self.buf_len);
        }
        self.col = 0;
        self.row = 0;
    }

    fn clear_line(&mut self) {
        let py = self.row * CHAR_H;
        for row_i in 0..CHAR_H {
            for col_i in 0..self.cols() * CHAR_W {
                self.put_pixel(col_i, py + row_i, self.bg.0, self.bg.1, self.bg.2);
            }
        }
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

/// E1 finding #7 diagnostic: bounded spin before taking [`WRITER`].
///
/// Legitimate hold times are microseconds to ~1 ms (one framebuffer blit).
/// If the lock stays held for orders of magnitude longer than that, whoever
/// holds it is never going to release it and every waiter livelocks silently
/// — which is exactly what the shell's echo does when it stops mid-command
/// while DOOM renders.  Report the site and hang so the serial shows what
/// happened instead of the guest just going quiet.
/// `true` while any context holds [`WRITER`] — read by the preemption
/// watchdog (`engine::note_pit_tick`) so it never force-suspends a task
/// mid-blit (E1 finding #7: that suspended holder deadlocks every waiter,
/// including the scheduler that would have resumed it).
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

/// Called by the print! macro — writes to the VGA framebuffer only.
/// The print! macro also calls serial::_print separately.
pub fn _print(args: core::fmt::Arguments) {
    // GUI mode: a task exclusively owns the framebuffer, so kernel text is
    // muted here (the serial half of print! still logs it).  See GUI_ACTIVE.
    if GUI_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    // Format to a complete string first so the ANSI parser never sees a
    // sequence split across multiple write_str calls (which write_fmt does
    // for each literal piece and argument in a format string separately).
    let s = alloc::format!("{}", args);
    if let Some(w) = lock_or_die("_print").as_mut() {
        w.parse_ansi(&s);
    }
}