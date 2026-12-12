//! Gamepad host API — the controller-state layer (E2 epic, Sprint 0 —
//! docs/E2_Input_Playability_Agile_plan.md).
//!
//! One global controller state: 8 buttons in the canonical `stdctl` bit
//! layout (A/B/SELECT/START/UP/DOWN/LEFT/RIGHT, `1<<n`, NULL = 0) plus a
//! connected-button mask.  Every emulator and game in this epic consumes
//! this API instead of raw keys — the epic's design principle: *apps
//! consume the gamepad API, never raw keys.*  Raw-key input (`read_char`,
//! `input_next` key events) stays the shell's and the console apps'
//! business.
//!
//! # Sources (one state, several producers)
//!
//! * **Keyboard, focused path** — the DE-epic routing hook
//!   (`drivers/keyboard.rs` → `engine::route_key_hook`) feeds every decoded
//!   key event through [`GamepadState::apply_key`]: a press sets the mapped
//!   bit only when a task is focused (the shell keeps everything otherwise),
//!   a release — the driver's `KEY_RELEASE` marker in the modifier field —
//!   clears it.  Ctrl+C and unmapped keys never reach the table.
//! * **Keyboard, `run` path** — [`press_scancode`] maps the raw set-1 make
//!   scancodes `env.read_char` pops, so a synchronous-`run` app that polls
//!   per frame drives the same state without any focus routing.  (A focused
//!   task's `read_char` never sees a routed key, so the two paths cannot
//!   double-update.)
//! * **Injected events** — `env.input_push(handle, kind = EV_GAMEPAD, bit,
//!   down)` sets/clears a bit directly: the hook a test — and later a
//!   USB/Bluetooth gamepad driver — uses to inject controller input without
//!   any keyboard.
//!
//! A future real gamepad is just another source behind the same ABI: the
//! state layer and the clients do not change.
//!
//! # Purity
//!
//! Like [`super::input`], this module has **no kernel dependencies**: the
//! state machine is host-side unit-testable via `#[path]` include
//! (`wasm-test/tests/gamepad.rs`).  The thin `static mut STATE` wrappers at
//! the bottom are the kernel coupling.

// ── Button bits — the canonical `stdctl` layout ───────────────────────────────
//
// One layout for the whole epic (the plan's "API design" risk): NES `stdctl`
// is bit-shaped natively (`poll() -> u8`), so the API *is* the NES's shape.
// The GB's `BIT_*` ordering and DOOM's key events map onto these bits in
// their sprints; nothing downstream re-derives a scancode table.

/// Button A.
pub const BTN_A: u8 = 1 << 0;
/// Button B.
pub const BTN_B: u8 = 1 << 1;
/// Select / back.
pub const BTN_SELECT: u8 = 1 << 2;
/// Start / pause.
pub const BTN_START: u8 = 1 << 3;
/// D-pad up.
pub const BTN_UP: u8 = 1 << 4;
/// D-pad down.
pub const BTN_DOWN: u8 = 1 << 5;
/// D-pad left.
pub const BTN_LEFT: u8 = 1 << 6;
/// D-pad right.
pub const BTN_RIGHT: u8 = 1 << 7;
/// Every button the keyboard source maps.
pub const BTN_ALL: u8 = 0xFF;

/// Release marker in the modifier field of a key event (the driver's
/// `KEY_RELEASE` / the input ABI's `MOD_RELEASE`; asserted equal by
/// `wasm-test/tests/gamepad.rs`).  A release clears the mapped button bit;
/// releases are never queued for tasks and never reach the shell queues.
pub const REL_MASK: u16 = 0x8000;

// ── Key mappings ──────────────────────────────────────────────────────────────
//
// Two tables, one per input domain, kept in sync by the host-side test
// (which asserts they agree on every mapped key):
//
// * [`button_from_keycode`] — the routing hook's *decoded* keycodes (ASCII
//   for printable chars, `input::KEY_*` for specials).  Used for presses
//   (focused path) and releases (the driver decodes break codes through the
//   same table as makes, so press and release always map identically).
// * [`button_from_scancode`] — raw PS/2 set-1 *make* scancodes, as popped by
//   `env.read_char` (the synchronous-`run` path, where no focus routing
//   exists).
//
// The canonical keyboard mapping (the epic's one table): arrows = D-pad,
// `A`/`S` = A/B, Enter = START, Tab = SELECT.  It supersedes the draft
// mappings in the app crates (nes-wasm's commented `read_char` table,
// gb-wasm's `key_bit`) — those sprints consume this API instead.

/// Decoded keycode → button bit (routing-hook path).
///
/// The `KEY_*` values are mirrored locally (the driver and this module stay
/// pure for host-side tests; `wasm-test/tests/gamepad.rs` asserts they
/// agree with `input::KEY_*`).
pub fn button_from_keycode(code: u16) -> Option<u8> {
    Some(match code {
        0x8001 => BTN_UP,     // input::KEY_UP
        0x8002 => BTN_DOWN,   // input::KEY_DOWN
        0x8003 => BTN_LEFT,   // input::KEY_LEFT
        0x8004 => BTN_RIGHT,  // input::KEY_RIGHT
        0x61 => BTN_A,       // 'a'
        0x73 => BTN_B,       // 's'
        13 => BTN_START,      // Enter (CR)
        9  => BTN_SELECT,     // Tab
        _ => return None,
    })
}

/// Raw set-1 make scancode → button bit (`read_char` path).
pub fn button_from_scancode(sc: u8) -> Option<u8> {
    Some(match sc {
        0x48 => BTN_UP,     // ↑
        0x50 => BTN_DOWN,   // ↓
        0x4B => BTN_LEFT,   // ←
        0x4D => BTN_RIGHT,  // →
        0x1E => BTN_A,      // A
        0x1F => BTN_B,      // S
        0x1C => BTN_START,  // Enter
        0x0F => BTN_SELECT, // Tab
        _ => return None,
    })
}

// ── State ─────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
pub struct GamepadState {
    /// Held button bits (`stdctl` layout; masked by `connected` on press).
    buttons: u8,
    /// Connected-button mask: which buttons the current source supports.
    /// The keyboard source maps all 8; a future USB/Bluetooth driver sets
    /// this to its own button set (0 = no controller connected).
    connected: u8,
}

impl GamepadState {
    /// Zeroed state: no buttons held, keyboard source connected (all 8).
    pub const fn new() -> Self {
        GamepadState { buttons: 0, connected: BTN_ALL }
    }

    /// Set a held bit (press).  Bits outside `connected` are ignored — an
    /// unsupported button can never be "held".
    pub fn press(&mut self, bit: u8) {
        self.buttons |= bit & self.connected;
    }

    /// Clear a held bit (release).
    pub fn release(&mut self, bit: u8) {
        self.buttons &= !bit;
    }

    /// Inject one press/release (the `EV_GAMEPAD` source).
    pub fn inject(&mut self, bit: u8, down: bool) {
        if down { self.press(bit); } else { self.release(bit); }
    }

    /// The keyboard→gamepad bridge core: apply one decoded key event (from
    /// the DE routing hook) to the state.  A release (`REL_MASK` in `mods`)
    /// clears the mapped bit; a press sets it only when `focused` — the
    /// shell keeps everything when no task is focused (the synchronous-`run`
    /// path feeds the state from `read_char` instead).
    pub fn apply_key(&mut self, code: u16, mods: u16, focused: bool) {
        if let Some(bit) = button_from_keycode(code) {
            if mods & REL_MASK != 0 {
                self.release(bit);
            } else if focused {
                self.press(bit);
            }
        }
    }

    /// The held bitmask — what `env.gamepad_state()` returns.
    pub fn state(&self) -> u8 { self.buttons }

    /// Is `bit` held?
    pub fn held(&self, bit: u8) -> bool { self.buttons & bit != 0 }

    /// The connected-button mask — what `env.gamepad_present()` returns.
    pub fn present(&self) -> u8 { self.connected }
}

// ── Kernel wrappers ───────────────────────────────────────────────────────────
//
// The engine owns one global state; every caller is single-core cooperative
// (host fns on the caller's fiber, the routing hook from the keyboard path
// inside `mouse::pump`, `input_push` from a task's fiber).  Host tests drive
// `GamepadState` directly and never touch these.

// SAFETY: single-core cooperative kernel; no ISR touches this state directly
// (keyboard bytes are demuxed in scheduler context by `mouse::pump`).
//
// NOTE: the wrappers below access STATE through `(*&raw mut STATE)` — a
// plain reference to a `static mut` trips the warn-by-default
// `static_mut_refs` lint; the single-core invariant above is what makes
// the raw-pointer form sound.
static mut STATE: GamepadState = GamepadState::new();

/// See [`GamepadState::apply_key`] against the global state.
#[allow(dead_code)] // unused in host-test builds
pub fn apply_key(code: u16, mods: u16, focused: bool) {
    unsafe { (*&raw mut STATE).apply_key(code, mods, focused); }
}

/// Press the button a raw set-1 make scancode maps to (`read_char` path).
#[allow(dead_code)]
pub fn press_scancode(sc: u8) {
    if let Some(bit) = button_from_scancode(sc) {
        unsafe { (*&raw mut STATE).press(bit); }
    }
}

/// Inject one press/release (the `EV_GAMEPAD` source).
#[allow(dead_code)]
pub fn inject(bit: u8, down: bool) {
    unsafe { (*&raw mut STATE).inject(bit, down); }
}

/// The held bitmask (`env.gamepad_state`).
#[allow(dead_code)]
pub fn state() -> u8 {
    unsafe { (*&raw mut STATE).state() }
}

/// Is `bit` held (`env.gamepad_held`)?
#[allow(dead_code)]
pub fn held(bit: u8) -> bool {
    unsafe { (*&raw mut STATE).held(bit) }
}

/// The connected-button mask (`env.gamepad_present`).
#[allow(dead_code)]
pub fn present() -> u8 {
    unsafe { (*&raw mut STATE).present() }
}