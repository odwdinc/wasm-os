//! Per-task console capture rings (DE epic, Sprint 0 — docs/DE_Agile_plan.md).
//!
//! When a task is spawned with the console-capture flag, every byte its
//! `env.print*` host functions emit is *also* appended to a fixed-size ring
//! buffer here.  The window manager drains the rings (`env.console_read`)
//! and renders them in terminal-style windows; the serial console keeps the
//! full trail either way (GUI mode only mutes the VGA half of `print!`).
//!
//! # Purity
//!
//! Like [`super::ipc`], this module has **no kernel dependencies**: the state
//! machine below is host-side unit-testable via `#[path]` include
//! (`wasm-test/tests/console.rs`).  The thin `static mut STATE` wrappers at
//! the bottom are the kernel coupling.
//!
//! # Lifetime
//!
//! Rings are keyed by *engine pool slot* (the handle returned by
//! `env.task_spawn`).  `destroy` deliberately does **not** clear a dead
//! task's ring: the WM keeps draining it after exit so a console window can
//! show the app's final output plus its exit banner.  The ring is reset only
//! when the slot is reused by [`ConsoleState::reset`] at spawn time.
//!
//! Overflow drops the *oldest* bytes and raises a sticky per-slot flag the
//! reader can surface (4 KiB/task holds ~500 terminal lines — generous for
//! the demo apps; a WM that drains every frame never sees it).

// ── Capacity ──────────────────────────────────────────────────────────────────

/// Ring size per task, in bytes.
pub const CONSOLE_RING_SIZE: usize = 4096;

/// Number of capture slots — must match `engine::MAX_INSTANCES` (asserted there).
pub const CONSOLE_SLOTS: usize = 8;

// ── State ─────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
pub struct ConsoleState {
    rings:    [[u8; CONSOLE_RING_SIZE]; CONSOLE_SLOTS],
    /// Index of the oldest held byte.
    head:     [usize; CONSOLE_SLOTS],
    /// Bytes currently held.
    len:      [usize; CONSOLE_SLOTS],
    /// Capture enabled for this slot (set at spawn from the flag bit).
    enabled:  [bool; CONSOLE_SLOTS],
    /// Sticky "oldest bytes were dropped" flag; cleared by `reset`/`take`.
    overflow: [bool; CONSOLE_SLOTS],
}

impl ConsoleState {
    /// Zeroed state (nothing enabled, no output held).
    pub const fn new() -> Self {
        ConsoleState {
            rings:    [[0u8; CONSOLE_RING_SIZE]; CONSOLE_SLOTS],
            head:     [0; CONSOLE_SLOTS],
            len:      [0; CONSOLE_SLOTS],
            enabled:  [false; CONSOLE_SLOTS],
            overflow: [false; CONSOLE_SLOTS],
        }
    }

    /// Enable capture for `slot` (idempotent).  Out-of-range is a no-op.
    pub fn enable(&mut self, slot: usize) {
        if slot < CONSOLE_SLOTS { self.enabled[slot] = true; }
    }

    /// Disable capture for `slot`.  Held bytes survive (see module docs).
    pub fn disable(&mut self, slot: usize) {
        if slot < CONSOLE_SLOTS { self.enabled[slot] = false; }
    }

    /// `true` if capture is enabled for `slot` (the WM's `task_list` flags bit).
    pub fn is_enabled(&self, slot: usize) -> bool {
        slot < CONSOLE_SLOTS && self.enabled[slot]
    }

    /// Full reset for a slot being reused by `engine::spawn`: ring emptied,
    /// capture disabled, overflow flag cleared.
    pub fn reset(&mut self, slot: usize) {
        if slot >= CONSOLE_SLOTS { return; }
        self.head[slot]   = 0;
        self.len[slot]    = 0;
        self.enabled[slot] = false;
        self.overflow[slot] = false;
    }

    /// Bytes currently held for `slot` (0 if invalid).
    pub fn len(&self, slot: usize) -> usize {
        if slot >= CONSOLE_SLOTS { return 0; }
        self.len[slot]
    }

    /// Sticky overflow flag for `slot` (0/false if invalid).
    pub fn overflow(&self, slot: usize) -> bool {
        slot < CONSOLE_SLOTS && self.overflow[slot]
    }

    /// Append `bytes` to `slot`'s ring if capture is enabled.
    ///
    /// When the ring is full the *oldest* byte is dropped to make room and
    /// the sticky overflow flag is raised.  Invalid slot: no-op.
    pub fn push(&mut self, slot: usize, bytes: &[u8]) {
        if slot >= CONSOLE_SLOTS || !self.enabled[slot] { return; }
        for &b in bytes {
            if self.len[slot] == CONSOLE_RING_SIZE {
                // Drop oldest.
                self.head[slot] = (self.head[slot] + 1) % CONSOLE_RING_SIZE;
                self.len[slot] -= 1;
                self.overflow[slot] = true;
            }
            self.rings[slot][(self.head[slot] + self.len[slot]) % CONSOLE_RING_SIZE] = b;
            self.len[slot] += 1;
        }
    }

    /// Copy up to `dst.len()` held bytes out of `slot`'s ring (FIFO order).
    ///
    /// Returns the number of bytes copied.  `clear` additionally truncates
    /// the whole ring and the overflow flag (the WM keeps its own scrollback,
    /// so a full drain-with-clear keeps the kernel ring small in practice).
    /// Invalid slot: returns 0.
    pub fn read(&mut self, slot: usize, dst: &mut [u8], clear: bool) -> usize {
        if slot >= CONSOLE_SLOTS { return 0; }
        let n = self.len[slot].min(dst.len());
        for i in 0..n {
            dst[i] = self.rings[slot][(self.head[slot] + i) % CONSOLE_RING_SIZE];
        }
        self.head[slot] = (self.head[slot] + n) % CONSOLE_RING_SIZE;
        self.len[slot] -= n;
        if clear {
            self.head[slot]   = 0;
            self.len[slot]    = 0;
            self.overflow[slot] = false;
        }
        n
    }
}

// ── Kernel wrappers ───────────────────────────────────────────────────────────
//
// The engine owns one global state; every caller is single-core cooperative
// (host fns on the caller's fiber, `destroy`/`spawn` in scheduler context).
// Host tests drive `ConsoleState` directly and never touch these.

// SAFETY: single-core cooperative kernel; no ISR touches this state.
//
// NOTE: the wrappers below access STATE through `(*&raw mut STATE)` — a
// plain reference to a `static mut` trips the warn-by-default
// `static_mut_refs` lint; the single-core invariant above is what makes
// the raw-pointer form sound.
static mut STATE: ConsoleState = ConsoleState::new();

/// See [`ConsoleState::enable`].
#[allow(dead_code)] // unused in host-test builds
pub fn enable(slot: usize) {
    unsafe { (*&raw mut STATE).enable(slot); }
}

/// See [`ConsoleState::disable`].
#[allow(dead_code)]
pub fn disable(slot: usize) {
    unsafe { (*&raw mut STATE).disable(slot); }
}

/// See [`ConsoleState::is_enabled`].
#[allow(dead_code)]
pub fn is_enabled(slot: usize) -> bool {
    unsafe { (*&raw mut STATE).is_enabled(slot) }
}

/// See [`ConsoleState::reset`].
#[allow(dead_code)]
pub fn reset(slot: usize) {
    unsafe { (*&raw mut STATE).reset(slot); }
}

/// See [`ConsoleState::len`].
#[allow(dead_code)]
pub fn len(slot: usize) -> usize {
    unsafe { (*&raw mut STATE).len(slot) }
}

/// See [`ConsoleState::overflow`].
#[allow(dead_code)]
pub fn overflow(slot: usize) -> bool {
    unsafe { (*&raw mut STATE).overflow(slot) }
}

/// See [`ConsoleState::push`].
#[allow(dead_code)]
pub fn push(slot: usize, bytes: &[u8]) {
    unsafe { (*&raw mut STATE).push(slot, bytes); }
}

/// See [`ConsoleState::read`].
#[allow(dead_code)]
pub fn read(slot: usize, dst: &mut [u8], clear: bool) -> usize {
    unsafe { (*&raw mut STATE).read(slot, dst, clear) }
}