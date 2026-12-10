//! Low-level PS/2 keyboard driver — scancode set 1.
//!
//! Input is demultiplexed by [`crate::drivers::mouse::pump`], the *sole*
//! reader of the i8042 output buffer (port 0x60): bytes attributed to the
//! mouse (via IRQ12) are consumed by the mouse driver, and everything else
//! is pushed here through [`feed`].  [`try_next_key`] / [`try_sc`] drain the
//! software queues that `feed` fills, so shell consumers see exactly the keys
//! they saw before the mouse driver existed — no mouse byte is ever decoded
//! as a scancode, and no scancode is ever lost to packet mis-assembly.
//!
//! `feed` runs the same decode logic the old direct-read implementation used:
//! Shift/Ctrl state tracking, key-release and modifier-only events dropped,
//! printable keys mapped through the set-1 table.

use core::sync::atomic::{AtomicBool, Ordering};

/// Tracks whether either Shift key is currently held.
static SHIFT: AtomicBool = AtomicBool::new(false);
/// Tracks whether either Ctrl key is currently held (scancode `0x1D`).
static CTRL: AtomicBool = AtomicBool::new(false);

// ── Decode queues ─────────────────────────────────────────────────────────────
//
// Filled exclusively by `feed` (called from mouse::pump, kernel thread);
// drained by `try_next_key` / `try_sc` (also kernel thread).  A full queue
// drops the *incoming* byte — the 8042 hardware buffer is similarly shallow,
// so overflow behaviour is comparable to the old direct-read design.

const KBD_QUEUE_CAP: usize = 16;

/// Raw scancode queue — drained by [`try_sc`] (`env.read_char`).
static mut RAW_Q: [u8; KBD_QUEUE_CAP] = [0; KBD_QUEUE_CAP];
static mut RAW_QHEAD: usize = 0;
static mut RAW_QLEN: usize = 0;

/// A decoded key event from the PS/2 keyboard (or serial terminal).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Key {
    /// A printable character.
    Char(char),
    /// The Backspace key (scancode `0x0E`).
    Backspace,
    /// The Enter / Return key (scancode `0x1C`).
    Enter,
    /// Ctrl+C — sent as raw `0x03` over serial, or Ctrl+`C` (scancode `0x2E`)
    /// over PS/2.  The shell/scheduler turns this into a task kill request.
    CtrlC,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    Delete,
    Home,
    End,
    Tab,
    /// Any scancode that could not be mapped to a character.
    Unknown,
}

/// Decoded-key queue — drained by [`try_next_key`] (shell editor, `read_line`).
static mut KEY_Q: [Key; KBD_QUEUE_CAP] = [Key::Unknown; KBD_QUEUE_CAP];
static mut KEY_QHEAD: usize = 0;
static mut KEY_QLEN: usize = 0;

/// Feed one raw PS/2 byte (set-1 scancode) into the keyboard decode path.
///
/// Called by [`crate::drivers::mouse::pump`] for every byte it attributes to
/// the keyboard.  Updates Shift/Ctrl state, drops key-release and
/// modifier-only events, and enqueues the byte twice: raw (for [`try_sc`])
/// and decoded (for [`try_next_key`]).
pub fn feed(sc: u8) {
    unsafe {
        // Modifier state — same rules as the old direct-read implementation.
        match sc {
            0x2A | 0x36 => { SHIFT.store(true,  Ordering::Relaxed); return; }
            0xAA | 0xB6 => { SHIFT.store(false, Ordering::Relaxed); return; }
            0x1D      => { CTRL.store(true,  Ordering::Relaxed); return; }
            0x9D      => { CTRL.store(false, Ordering::Relaxed); return; }
            _ => {}
        }
        if sc & 0x80 != 0 { return; } // key-release

        // Raw queue (drained by try_sc).
        if RAW_QLEN < KBD_QUEUE_CAP {
            RAW_Q[(RAW_QHEAD + RAW_QLEN) % KBD_QUEUE_CAP] = sc;
            RAW_QLEN += 1;
        }

        // Decoded queue (drained by try_next_key).
        let shift = SHIFT.load(Ordering::Relaxed);
        let ctrl  = CTRL.load(Ordering::Relaxed);
        let key = match sc {
            0x0E => Key::Backspace,
            0x1C => Key::Enter,
            0x2E if ctrl => Key::CtrlC,
            0x4B => Key::ArrowLeft,
            0x4D => Key::ArrowRight,
            0x48 => Key::ArrowUp,
            0x50 => Key::ArrowDown,
            0x53 => Key::Delete,
            0x47 => Key::Home,
            0x4F => Key::End,
            0x0F => Key::Tab,
            _ => match scancode_to_char(sc, shift) {
                Some(c) => Key::Char(c),
                None    => Key::Unknown,
            },
        };
        if KEY_QLEN < KBD_QUEUE_CAP {
            KEY_Q[(KEY_QHEAD + KEY_QLEN) % KBD_QUEUE_CAP] = key;
            KEY_QLEN += 1;
        }
    }
}

/// Non-blocking: pop the next decoded key event.  Returns `None` if the queue
/// is empty.  Key-release and modifier events are dropped by [`feed`].
pub fn try_next_key() -> Option<Key> {
    unsafe {
        if KEY_QLEN == 0 { return None; }
        let k = KEY_Q[KEY_QHEAD];
        KEY_QHEAD = (KEY_QHEAD + 1) % KBD_QUEUE_CAP;
        KEY_QLEN -= 1;
        Some(k)
    }
}

/// Non-blocking: pop the next raw scancode.  Returns `None` if the queue is
/// empty.  Used by `env.read_char`.  Shift/Ctrl state is updated by [`feed`],
/// not here.
///
/// Note: unlike the old direct-read version, modifier *press* scancodes
/// (`0x1D` Ctrl) are state-only and never surface as raw bytes — the old
/// `try_next_key`/`try_sc` pair disagreed about `0x1D`; `feed` unifies on the
/// `try_next_key` semantics (state update, no event).
pub fn try_sc() -> Option<u8> {
    unsafe {
        if RAW_QLEN == 0 { return None; }
        let sc = RAW_Q[RAW_QHEAD];
        RAW_QHEAD = (RAW_QHEAD + 1) % KBD_QUEUE_CAP;
        RAW_QLEN -= 1;
        Some(sc)
    }
}

/// Map a scancode (set 1, make code only) to a Unicode character.
fn scancode_to_char(sc: u8, shift: bool) -> Option<char> {
    Some(match sc {
        0x02 => if shift { '!' } else { '1' },
        0x03 => if shift { '@' } else { '2' },
        0x04 => if shift { '#' } else { '3' },
        0x05 => if shift { '$' } else { '4' },
        0x06 => if shift { '%' } else { '5' },
        0x07 => if shift { '^' } else { '6' },
        0x08 => if shift { '&' } else { '7' },
        0x09 => if shift { '*' } else { '8' },
        0x0A => if shift { '(' } else { '9' },
        0x0B => if shift { ')' } else { '0' },
        0x0C => if shift { '_' } else { '-' },
        0x0D => if shift { '+' } else { '=' },
        0x10 => if shift { 'Q' } else { 'q' },
        0x11 => if shift { 'W' } else { 'w' },
        0x12 => if shift { 'E' } else { 'e' },
        0x13 => if shift { 'R' } else { 'r' },
        0x14 => if shift { 'T' } else { 't' },
        0x15 => if shift { 'Y' } else { 'y' },
        0x16 => if shift { 'U' } else { 'u' },
        0x17 => if shift { 'I' } else { 'i' },
        0x18 => if shift { 'O' } else { 'o' },
        0x19 => if shift { 'P' } else { 'p' },
        0x1A => if shift { '{' } else { '[' },
        0x1B => if shift { '}' } else { ']' },
        0x1E => if shift { 'A' } else { 'a' },
        0x1F => if shift { 'S' } else { 's' },
        0x20 => if shift { 'D' } else { 'd' },
        0x21 => if shift { 'F' } else { 'f' },
        0x22 => if shift { 'G' } else { 'g' },
        0x23 => if shift { 'H' } else { 'h' },
        0x24 => if shift { 'J' } else { 'j' },
        0x25 => if shift { 'K' } else { 'k' },
        0x26 => if shift { 'L' } else { 'l' },
        0x27 => if shift { ':' } else { ';' },
        0x28 => if shift { '"' } else { '\'' },
        0x29 => if shift { '~' } else { '`' },
        0x2B => if shift { '|' } else { '\\' },
        0x2C => if shift { 'Z' } else { 'z' },
        0x2D => if shift { 'X' } else { 'x' },
        0x2E => if shift { 'C' } else { 'c' },
        0x2F => if shift { 'V' } else { 'v' },
        0x30 => if shift { 'B' } else { 'b' },
        0x31 => if shift { 'N' } else { 'n' },
        0x32 => if shift { 'M' } else { 'm' },
        0x33 => if shift { '<' } else { ',' },
        0x34 => if shift { '>' } else { '.' },
        0x35 => if shift { '?' } else { '/' },
        0x39 => ' ',
        _ => return None,
    })
}