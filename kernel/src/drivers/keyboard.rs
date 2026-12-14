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

// ── Focus-routing hook (DE epic, Sprint 0) ───────────────────────────────────
//
// The kernel installs `crate::wasm::input::route_key` at boot
// (`engine::init_host_fns`).  When set, every decoded key except Ctrl+C is
// offered to the hook first: if it returns `true` the focused task consumed
// the key and the shell queues never see it.  Left `None` (the host-side
// test default) the driver stays pure — `feed` behaves exactly as before
// the DE epic.

/// Keycode/routing hook: `(keycode, modifiers) → consumed`.
pub static mut ROUTE_KEY_HOOK: Option<fn(u16, u16) -> bool> = None;

/// Install (or clear, with `None`) the focus-routing hook.  Called once at
/// boot from `engine::init_host_fns`.
#[allow(dead_code)] // unused in host-test builds
pub fn set_route_hook(hook: Option<fn(u16, u16) -> bool>) {
    // SAFETY: single-core kernel; boot-time wiring only.
    unsafe { ROUTE_KEY_HOOK = hook; }
}

/// Tracks whether either Shift key is currently held.
static SHIFT: AtomicBool = AtomicBool::new(false);
/// Tracks whether either Ctrl key is currently held (scancode `0x1D`).
static CTRL: AtomicBool = AtomicBool::new(false);

// ── Auto-repeat (E6 epic) ─────────────────────────────────────────────────────
//
// A held key re-fires through [`feed`] after [`REP_DELAY`] ticks and then
// every [`REP_INTERVAL`] ticks, so the shell editor, focused tasks and the
// gamepad layer all see repeats exactly like fresh presses (they arrive
// through the same decode + routing path).  [`pump_repeat`] is driven by
// [`crate::drivers::mouse::pump`], which feeds [`set_now`] the PIT tick
// count; host tests drive both with fake ticks.  Simplification: only the
// *last* pressed key repeats — releasing it stops repeat even if another
// key is still physically held (a re-press resumes).  Modifier and Escape
// events are routing-only and never repeat; Ctrl+C and unmapped scancodes
// are excluded too.

/// Ticks (ms) a key must be held before its first repeat.
pub const REP_DELAY: u64 = 500;
/// Repeat-interval bounds (ms) and default; [`set_repeat_interval`] clamps
/// into `MIN..=MAX` (0 disables repeat entirely).
pub const REP_INTERVAL_MIN: u64 = 30;
pub const REP_INTERVAL_MAX: u64 = 500;
pub const REP_INTERVAL_DEFAULT: u64 = 100;

/// Last decoded make scancode being held (0 = nothing held).
static mut HELD_SC: u8 = 0;
/// Tick count at the held key's press (or at the last repeat that did not
/// reset it — a repeat re-feed carries the same scancode and keeps the
/// original press time).
static mut HELD_SINCE: u64 = 0;
/// Tick count at which the next repeat is due.
static mut NEXT_REP: u64 = 0;
/// Ticks between repeats; 0 = repeat off.
static mut REP_INTERVAL: u64 = REP_INTERVAL_DEFAULT;
/// Latest tick count, set by [`set_now`] each pump.
static mut NOW: u64 = 0;

/// Feed the current tick count (PIT ticks are ms) — called by
/// [`crate::drivers::mouse::pump`] before [`pump_repeat`].
pub fn set_now(t: u64) {
    unsafe { NOW = t; }
}

/// Set the repeat interval in ms; 0 disables repeat, otherwise clamped to
/// [`REP_INTERVAL_MIN`]..=[`REP_INTERVAL_MAX`].  Driven by
/// `sys.key_repeat` from the settings window.
pub fn set_repeat_interval(ms: u64) {
    unsafe {
        REP_INTERVAL = if ms == 0 { 0 } else { ms.clamp(REP_INTERVAL_MIN, REP_INTERVAL_MAX) };
    }
}

/// The current repeat interval in ms (0 = off).
pub fn repeat_interval() -> u64 {
    unsafe { REP_INTERVAL }
}

/// Re-fire the held key when due.  Pure timing: called from
/// [`crate::drivers::mouse::pump`] with [`set_now`] already updated.
pub fn pump_repeat() {
    unsafe {
        if HELD_SC == 0 || REP_INTERVAL == 0 {
            return;
        }
        if NOW.wrapping_sub(HELD_SINCE) < REP_DELAY {
            return;
        }
        if NOW.wrapping_sub(NEXT_REP) < REP_INTERVAL {
            return;
        }
        let sc = HELD_SC;
        // Re-feed the same make code: the `sc != HELD_SC` guard in `feed`
        // keeps the original press time, and the decode/route/enqueue path
        // is exactly the fresh-press one.
        feed(sc);
        NEXT_REP = NOW;
    }
}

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
            0x2A | 0x36 => { SHIFT.store(true,  Ordering::Relaxed); }
            0xAA | 0xB6 => { SHIFT.store(false, Ordering::Relaxed); }
            0x1D      => { CTRL.store(true,  Ordering::Relaxed); }
            0x9D      => { CTRL.store(false, Ordering::Relaxed); }
            _ => {}
        }
        let shift = SHIFT.load(Ordering::Relaxed);
        let ctrl  = CTRL.load(Ordering::Relaxed);

        // Routing-only keys (the modifiers and Escape): offered to the hook
        // with the release marker on the break code, and never enqueued
        // anywhere else — the shell has no use for them and `read_char` must
        // not see them.  A focused task thus gets true press/release edges,
        // which is what held bindings (Shift = run, Ctrl = fire) need.
        let routed: Option<(u16, bool)> = match sc {
            0x2A | 0x36 | 0xAA | 0xB6 => Some((KEY_LSHIFT, sc == 0xAA || sc == 0xB6)),
            0x1D | 0x9D               => Some((KEY_LCTRL,  sc == 0x9D)),
            0x38 | 0xB8               => Some((KEY_LALT,   sc == 0xB8)),
            0x01 | 0x81               => Some((KEY_ESCAPE, sc == 0x81)),
            _                         => None,
        };
        if let Some((code, rel)) = routed {
            if let Some(hook) = ROUTE_KEY_HOOK {
                let mods = (shift as u16) | ((ctrl as u16) << 1)
                    | (if rel { KEY_RELEASE } else { 0 });
                hook(code, mods);
            }
            return;
        }

        if sc & 0x80 != 0 {
            // E6 epic: a break for the held key stops auto-repeat.
            if HELD_SC != 0 && sc & 0x7F == HELD_SC {
                HELD_SC = 0;
            }
            // Key-release: the shell queues never see it (unchanged), but the
            // E2 gamepad layer clears held bits from it — the break code
            // decodes through the same table as the make code, so press and
            // release always map to the same button.  The hook's return value
            // is ignored: a release is consumed either way.
            if let Some(hook) = ROUTE_KEY_HOOK {
                let key = decode_key(sc & 0x7F, shift);
                if !matches!(key, Key::CtrlC | Key::Unknown) {
                    let mods = (shift as u16) | ((ctrl as u16) << 1) | KEY_RELEASE;
                    if let Some((a, b)) = key_to_event(key, mods) {
                        hook(a, b);
                    }
                }
            }
            return;
        }

        let key = match sc {
            0x2E if ctrl => Key::CtrlC,
            _ => decode_key(sc, shift),
        };

        // E6 epic: auto-repeat tracking.  A *new* make starts the hold timer
        // (a repeat re-feed carries the same scancode and must not reset it);
        // Ctrl+C (kernel kill) and unmapped scancodes never repeat.  Placed
        // before the routing hook so a focused task's consumed keys repeat
        // through the same path.
        if !matches!(key, Key::CtrlC | Key::Unknown) && sc != HELD_SC {
            HELD_SC = sc;
            HELD_SINCE = NOW;
            // "Eligible now" — the `REP_DELAY` guard in `pump_repeat` is what
            // actually holds the first repeat back, so it fires at press +
            // delay (not delay + interval) whatever the interval is.
            NEXT_REP = NOW;
        }

        // DE epic (Sprint 0): keyboard focus routing.  When the WM has set a
        // focus, every decoded key except Ctrl+C goes to the focused task's
        // input queue and the shell queues never see it (Ctrl+C stays a
        // kernel-level foreground kill).  With no focus — no hook installed,
        // or for keys the mapping doesn't cover — the existing shell queues
        // keep the event exactly as before.
        if !matches!(key, Key::CtrlC | Key::Unknown) {
            let mods = (shift as u16) | ((ctrl as u16) << 1);
            if let Some((a, b)) = key_to_event(key, mods) {
                if let Some(hook) = ROUTE_KEY_HOOK {
                    if hook(a, b) { return; }
                }
            }
        }

        // Raw queue (drained by try_sc).
        if RAW_QLEN < KBD_QUEUE_CAP {
            RAW_Q[(RAW_QHEAD + RAW_QLEN) % KBD_QUEUE_CAP] = sc;
            RAW_QLEN += 1;
        }

        // Decoded queue (drained by try_next_key).
        if KEY_QLEN < KBD_QUEUE_CAP {
            KEY_Q[(KEY_QHEAD + KEY_QLEN) % KBD_QUEUE_CAP] = key;
            KEY_QLEN += 1;
        }
    }
}

/// Marker bit in the modifier field of a *release* event offered to the
/// routing hook (E2 epic, Sprint 0): the gamepad layer clears the held
/// button bit from it.  Mirrors `wasm::input::MOD_RELEASE` and
/// `wasm::gamepad::REL_MASK` (asserted equal by
/// `wasm-test/tests/keyboard_routing.rs`).  Releases never reach the shell
/// queues (the driver returns before enqueueing either way).
pub const KEY_RELEASE: u16 = 0x8000;

/// Decode a set-1 make or break scancode (the caller masks the release bit
/// off a break code) to a [`Key`].  Shared by [`feed`]'s make and release
/// paths so a press and its release always decode identically — the E2
/// gamepad layer relies on that symmetry to clear held bits.
fn decode_key(sc: u8, shift: bool) -> Key {
    match sc {
        0x0E => Key::Backspace,
        0x1C => Key::Enter,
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
    }
}

/// Keycode constants for the routing hook — these mirror the `KEY_*`
/// constants in `kernel/src/wasm/input.rs` (the driver can't depend on the
/// wasm module and stay pure for host-side tests).  `tests/keyboard_routing.rs`
/// includes both files and asserts the values agree.
pub const KEY_ENTER: u16 = 13;
pub const KEY_BACKSPACE: u16 = 8;
pub const KEY_TAB: u16 = 9;
pub const KEY_DELETE: u16 = 127;
pub const KEY_UP: u16 = 0x8001;
pub const KEY_DOWN: u16 = 0x8002;
pub const KEY_LEFT: u16 = 0x8003;
pub const KEY_RIGHT: u16 = 0x8004;
pub const KEY_HOME: u16 = 0x8005;
pub const KEY_END: u16 = 0x8006;

/// Routing-only keys: the modifiers and Escape.  Their make and break are
/// offered to the routing hook (the focused task gets true press/release
/// edges; the gamepad layer ignores them — no button bit) and they never
/// reach the shell queues or `read_char`.  Mirrored in `wasm/input.rs`.
pub const KEY_ESCAPE: u16 = 27;
pub const KEY_LCTRL: u16 = 0x8007;
pub const KEY_LALT: u16 = 0x8008;
pub const KEY_LSHIFT: u16 = 0x8009;

/// Map a decoded [`Key`] to the DE-epic input event `(keycode, modifiers)`,
/// or `None` for events that are never routed (Ctrl+C — kernel kill — and
/// unmapped keys).  Keycodes: ASCII for printable chars; the specials above;
/// modifier mask bit0 Shift / bit1 Ctrl.
fn key_to_event(key: Key, mods: u16) -> Option<(u16, u16)> {
    Some(match key {
        Key::Char(c)    => (c as u16, mods),
        Key::Enter      => (KEY_ENTER, mods),
        Key::Backspace  => (KEY_BACKSPACE, mods),
        Key::Tab        => (KEY_TAB, mods),
        Key::Delete     => (KEY_DELETE, mods),
        Key::ArrowUp    => (KEY_UP, mods),
        Key::ArrowDown  => (KEY_DOWN, mods),
        Key::ArrowLeft  => (KEY_LEFT, mods),
        Key::ArrowRight => (KEY_RIGHT, mods),
        Key::Home       => (KEY_HOME, mods),
        Key::End        => (KEY_END, mods),
        Key::CtrlC | Key::Unknown => return None,
    })
}

/// Non-blocking: pop the next decoded key event.  Returns `None` if the queue
/// is empty.  Key-release and modifier events are dropped by [`feed`].
#[allow(dead_code)] // unused in host-test builds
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
#[allow(dead_code)] // unused in host-test builds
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