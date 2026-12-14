//! Per-task input event queues + keyboard focus routing (DE epic, Sprint 0 —
//! docs/DE_Agile_plan.md).
//!
//! Two producers, one consumer per task:
//!
//! * **Keyboard** — [`crate::drivers::keyboard::feed`] decodes every PS/2
//!   scancode, then calls [`InputState::route_key`]: if the window manager
//!   has set a *focus* (an engine pool handle), the decoded key goes to that
//!   task's queue and the shell queues never see it.  Ctrl+C is never routed
//!   (it stays a kernel-level foreground kill); with no focus set, every key
//!   keeps flowing to the shell exactly as before.  Focus clears
//!   automatically when the focused task dies (`engine::destroy`).
//! * **Mouse / injected events** — the WM translates the absolute cursor to
//!   window-local coordinates and pushes events with
//!   `env.input_push(handle, kind, a, b)`.
//!
//! Apps consume their queue with `env.input_next()` (non-blocking pop,
//! packed i64 — the `net.recv` polling pattern).  Queue overflow drops the
//! *incoming* event, mirroring the keyboard driver's shallow-buffer behavior.
//!
//! # Purity
//!
//! Like [`super::ipc`], this module has **no kernel dependencies**: the state
//! machine is host-side unit-testable via `#[path]` include
//! (`wasm-test/tests/input.rs`).  The thin `static mut STATE` wrappers at the
//! bottom are the kernel coupling.
//!
//! # Slot keying
//!
//! Queues and focus are keyed by *engine pool slot* (the handle returned by
//! `env.task_spawn`) — the same currency the IPC mailboxes use.  Task-queue
//! ids never appear here; `engine.rs` converts at the host-fn boundary where
//! a handle is needed, and `destroy`/`spawn` maintain the invariants.

// ── Capacity ──────────────────────────────────────────────────────────────────

/// Number of input slots — must match `engine::MAX_INSTANCES` (asserted there).
pub const INPUT_SLOTS: usize = 8;

/// Events per task queue.  A console window draining every frame never comes
/// close; on overflow the queue evicts its oldest mouse move, then (for a
/// *lifecycle* event only) its oldest ordinary event, and otherwise drops the
/// incoming one — see [`EventQueue::first_evictable`].
pub const INPUT_QUEUE_CAP: usize = 32;

// ── Event encoding ────────────────────────────────────────────────────────────

/// Keyboard event (`env.input_next` kind field).
pub const EV_KEY: u16 = 1;
/// Mouse move, window-local: `a` = x, `b` = y (both clamped ≥ 0 by the WM).
#[allow(dead_code)] // WM-side ABI (Sprint 3/4), unused inside the kernel
pub const EV_MOUSE_MOVE: u16 = 2;
/// Mouse button: `a` = button mask (bit0 L, bit1 R, bit2 M),
/// `b` = 1 pressed / 0 released.
#[allow(dead_code)] // WM-side ABI (Sprint 3/4), unused inside the kernel
pub const EV_MOUSE_BUTTON: u16 = 3;
/// Gamepad injection (E2 epic, Sprint 0): `env.input_push(handle, 4, bit,
/// down)` sets/clears a button bit in the *global* gamepad state
/// (`wasm::gamepad`) — `a` = a single button bit (`gamepad::BTN_*`),
/// `b` = 1 press / 0 release.  The handle is validated for liveness (the
/// ABI is uniform) but the state is not per-task: this is the source a
/// test — and later a USB/Bluetooth gamepad driver — injects controller
/// input through.  Gamepad events are state, never queued.
#[allow(dead_code)] // unused in host-test builds
pub const EV_GAMEPAD: u16 = 4;

// ── Window-lifecycle events (E4 epic, Sprint 2) ──────────────────────────────
//
// WM → app notifications riding the *existing* per-task input queues: no new
// transport, and `env.input_push` already forwards any `kind` unmodified.  See
// the protocol spec, docs/E4_Window_server_protocol.md §4.

/// Window focus change: `a` = 1 gained / 0 lost, `b` unused.  Pushed alongside
/// `env.input_focus` so an app can pause animation or show a caret.
#[allow(dead_code)]
pub const EV_FOCUS: u16 = 5;
/// Window content resize: `a` = new content width, `b` = new content height.
/// **WM-driven** — the WM owns window geometry, computes the new content size
/// and updates its own record in the same step; the app re-attaches
/// (`SurfaceState::attach` re-attaches in place).  Content-driven resize (the
/// app asking for a size) is a *request* and belongs on the IPC plane, which
/// E4's core deliberately does not use.
#[allow(dead_code)]
pub const EV_RESIZE: u16 = 6;
/// Window close request: advisory only.  The WM kills the task on window close
/// regardless, so a task that ignores this is closed exactly as before — this
/// is a courtesy for apps that want to clean up and exit themselves, not a new
/// responsibility.  Unlike the kinds above it **must not be dropped** by a full
/// queue; see [`InputState::push`].
#[allow(dead_code)]
pub const EV_CLOSE: u16 = 7;

/// True for the window-lifecycle kinds (focus / resize / close).  They are rare
/// and must survive a full queue, so [`InputState::push`] will sacrifice an
/// ordinary event rather than them.
pub fn is_lifecycle(kind: u16) -> bool {
    matches!(kind, EV_FOCUS | EV_RESIZE | EV_CLOSE)
}

/// Printable characters use their ASCII code in the key event's `a` field.
/// Special keys use codes ≥ 0x8000 so they never collide with ASCII.
///
/// These mirror `drivers/keyboard.rs`'s local copies (the pure driver can't
/// depend on this module); `wasm-test/tests/keyboard_routing.rs` includes
/// both files and asserts the values agree.
#[allow(dead_code)] // ABI constants; the driver mirrors them locally
pub const KEY_ENTER: u16 = 13;    // matches ASCII CR, the terminal convention
#[allow(dead_code)]
pub const KEY_BACKSPACE: u16 = 8; // matches ASCII BS
#[allow(dead_code)]
pub const KEY_TAB: u16 = 9;
#[allow(dead_code)]
pub const KEY_DELETE: u16 = 127;
#[allow(dead_code)]
pub const KEY_UP: u16 = 0x8001;
#[allow(dead_code)]
pub const KEY_DOWN: u16 = 0x8002;
#[allow(dead_code)]
pub const KEY_LEFT: u16 = 0x8003;
#[allow(dead_code)]
pub const KEY_RIGHT: u16 = 0x8004;
#[allow(dead_code)]
pub const KEY_HOME: u16 = 0x8005;
#[allow(dead_code)]
pub const KEY_END: u16 = 0x8006;
/// Routing-only keys (the modifiers and Escape): the driver offers their make
/// and break to the routing hook and never enqueues them for the shell.
#[allow(dead_code)]
pub const KEY_ESCAPE: u16 = 27;
#[allow(dead_code)]
pub const KEY_LCTRL: u16 = 0x8007;
#[allow(dead_code)]
pub const KEY_LALT: u16 = 0x8008;
#[allow(dead_code)]
pub const KEY_LSHIFT: u16 = 0x8009;

/// Modifier bits in a key event's `b` field.
#[allow(dead_code)] // decoded by consumers (WM/apps), not the kernel
pub const MOD_SHIFT: u16 = 1;
#[allow(dead_code)]
pub const MOD_CTRL: u16 = 2;
/// Marker bit in a key event's `b` field marking a key *release* (E2 epic,
/// Sprint 0): the driver offers releases to the routing hook with this bit
/// set so the gamepad layer can clear held bits.  A focused task's queue
/// receives the release (true press/release edges are what held bindings
/// need); releases never reach the shell queues.  Mirrors
/// `drivers::keyboard::KEY_RELEASE` and `wasm::gamepad::REL_MASK` (asserted
/// equal host-side).
pub const MOD_RELEASE: u16 = 0x8000;

/// One queued input event.  `a`/`b` are 16-bit fields (keycode + modifiers,
/// or window-local coordinates); [`pack`] renders the i64 the app sees.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Event {
    pub kind: u16,
    pub a:    u16,
    pub b:    u16,
}

impl Event {
    /// Pack into the `env.input_next` i64: `(kind << 32) | (a << 16) | b`.
    /// 0 is never produced (kind ≥ 1), so "0 = queue empty" is unambiguous.
    #[allow(dead_code)] // unused in host-test builds
    pub const fn pack(&self) -> i64 {
        ((self.kind as i64) << 32) | ((self.a as i64) << 16) | (self.b as i64)
    }
}

// ── Queue ─────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
struct EventQueue {
    evs:  [Event; INPUT_QUEUE_CAP],
    head: usize,
    len:  usize,
}

impl EventQueue {
    const fn blank() -> Self {
        EventQueue {
            evs:  [Event { kind: 0, a: 0, b: 0 }; INPUT_QUEUE_CAP],
            head: 0,
            len:  0,
        }
    }

    /// Offset (counted from `head`) of the oldest queued mouse **move**, or
    /// `None` when the queue holds none.
    fn first_move(&self) -> Option<usize> {
        (0..self.len).find(|k| {
            self.evs[(self.head + k) % INPUT_QUEUE_CAP].kind == EV_MOUSE_MOVE
        })
    }

    /// Offset of the event a **full** queue may sacrifice to let `incoming` in,
    /// or `None` when nothing may be dropped.
    ///
    /// Order matters.  First the oldest mouse **move** — its loss is harmless,
    /// the cursor position is a latest-wins sample.  Then, for a *lifecycle*
    /// event only, the oldest ordinary event: `EV_CLOSE` must never be dropped
    /// while the queue still holds a key or a button (E4 epic, Sprint 2 — a
    /// lost close would leave a window hanging).  An ordinary event never
    /// sacrifices a lifecycle one, and a queue of nothing but lifecycle events
    /// has nothing to give, so the incoming event is dropped there.
    fn first_evictable(&self, incoming_is_lifecycle: bool) -> Option<usize> {
        if let Some(k) = self.first_move() { return Some(k); }
        if incoming_is_lifecycle {
            return (0..self.len).find(|k| {
                !is_lifecycle(self.evs[(self.head + k) % INPUT_QUEUE_CAP].kind)
            });
        }
        None
    }

    /// Remove the element `offset` places behind `head`, shifting everything
    /// after it one slot down so FIFO order survives.  O(cap) = 32 per
    /// evicted event — the queue is tiny and this runs on the input path.
    fn remove_at(&mut self, offset: usize) {
        for k in offset..self.len - 1 {
            self.evs[(self.head + k) % INPUT_QUEUE_CAP] =
                self.evs[(self.head + k + 1) % INPUT_QUEUE_CAP];
        }
        self.len -= 1;
    }
}

// ── State ─────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
pub struct InputState {
    queues: [EventQueue; INPUT_SLOTS],
    /// Focused engine pool handle, or `usize::MAX` when the shell keeps keys.
    focus: usize,
    /// Last `(btn, x, y)` triple fed to [`InputState::route_mouse`], packed
    /// `btn << 32 | x << 16 | y` — the change-dedup memory for the mouse
    /// fallback router (an idle cursor must not flood the queue).
    m_last: u64,
    /// Whether [`InputState::route_mouse`] has seen a cursor yet (the first
    /// feed establishes the baseline and emits no button edges).
    m_have: bool,
}

impl InputState {
    /// Zeroed state (empty queues, no focus).
    pub const fn new() -> Self {
        InputState {
            queues: [EventQueue::blank(); INPUT_SLOTS],
            focus:  usize::MAX,
            m_last: 0,
            m_have: false,
        }
    }

    // ── Focus ──────────────────────────────────────────────────────────────

    /// Set the keyboard-routing target.  Returns `false` (focus unchanged)
    /// for an out-of-range handle; the caller validates liveness.
    pub fn set_focus(&mut self, handle: usize) -> bool {
        if handle >= INPUT_SLOTS { return false; }
        self.focus = handle;
        true
    }

    /// Clear focus, but only if it points at `handle` (task-death hook).
    pub fn clear_focus(&mut self, handle: usize) {
        if self.focus == handle { self.focus = usize::MAX; }
    }

    /// Clear focus unconditionally (`env.input_focus(-1)`).
    pub fn clear_focus_any(&mut self) {
        self.focus = usize::MAX;
    }

    /// Current focus: engine pool handle, or `usize::MAX` for "shell keeps keys".
    #[allow(dead_code)] // debug/dump surface; no kernel caller yet
    pub fn focus(&self) -> usize {
        self.focus
    }

    // ── Queues ─────────────────────────────────────────────────────────────

    /// Push one event into `handle`'s queue.  Returns `false` for an
    /// out-of-range slot or a full queue (the incoming event is dropped).
    ///
    /// E2 epic (Sprint 4, item 2.7) — **queue fairness**: a *key* is never
    /// dropped while a mouse **move** is still queued.  A move is the one
    /// event type whose loss is harmless — the pointer's position is a
    /// latest-wins sample and the next move supersedes it — so a full queue
    /// evicts its oldest move to make room for the key.  Buttons, keys and
    /// gamepad events keep plain FIFO semantics, and a key push into a queue
    /// with no move to evict still drops, as before.  This is what keeps a
    /// mouse-move flood from starving the keyboard in a polling app.
    pub fn push(&mut self, handle: usize, ev: Event) -> bool {
        if handle >= INPUT_SLOTS { return false; }
        let q = &mut self.queues[handle];
        if q.len == INPUT_QUEUE_CAP {
            match q.first_evictable(is_lifecycle(ev.kind)) {
                Some(offset) => q.remove_at(offset),
                None         => return false,
            }
        }
        q.evs[(q.head + q.len) % INPUT_QUEUE_CAP] = ev;
        q.len += 1;
        true
    }

    /// Pop the next event from `handle`'s queue (`env.input_next`).
    pub fn pop(&mut self, handle: usize) -> Option<Event> {
        if handle >= INPUT_SLOTS { return None; }
        let q = &mut self.queues[handle];
        if q.len == 0 { return None; }
        let ev = q.evs[q.head];
        q.head = (q.head + 1) % INPUT_QUEUE_CAP;
        q.len -= 1;
        Some(ev)
    }

    /// Held-event count for `handle` (debug/dump).
    pub fn queued(&self, handle: usize) -> usize {
        if handle >= INPUT_SLOTS { return 0; }
        self.queues[handle].len
    }

    /// Full reset for a slot being reused by `engine::spawn`: queue emptied.
    pub fn reset_slot(&mut self, handle: usize) {
        if handle < INPUT_SLOTS { self.queues[handle] = EventQueue::blank(); }
    }

    /// Task-death hook (`engine::destroy`): drop the slot's queue and clear
    /// focus if it pointed here — the shell must regain keys immediately.
    pub fn slot_died(&mut self, handle: usize) {
        self.reset_slot(handle);
        self.clear_focus(handle);
    }

    // ── Keyboard routing ───────────────────────────────────────────────────

    /// Route one decoded key event (kind [`EV_KEY`], `a` = keycode,
    /// `b` = modifier mask) to the focused task's queue.
    ///
    /// Returns `true` when the event was *consumed* — i.e. a focus is set
    /// (so the shell queues must not also see the key).  A full focused
    /// queue still consumes: under the Sprint-4 fairness rule the key
    /// evicts the queue's oldest mouse move, and is dropped only when the
    /// queue holds no move (as the shell queues drop overflow).  With no
    /// focus set, returns `false` and the caller enqueues to the shell as
    /// before.
    ///
    /// A key *release* (`MOD_RELEASE` in `b`) is consumed either way — the
    /// driver never shell-queues it — but a focused task's queue receives
    /// it: true press/release edges are what held bindings (Shift = run,
    /// Ctrl = fire) need to stop when the key is let go.
    ///
    /// A *release* event (`MOD_RELEASE` in `b`, E2 epic Sprint 0) is never
    /// queued — it returns `true` (consumed) and the gamepad layer clears
    /// the held bit from it.
    pub fn route_key(&mut self, a: u16, b: u16) -> bool {
        // A release event (MOD_RELEASE in the modifier field) is consumed
        // either way — the driver never shell-queues it — but a focused task
        // receives it: true press/release edges are what held bindings need.
        if b & MOD_RELEASE != 0 {
            if self.focus != usize::MAX {
                self.push(self.focus, Event { kind: EV_KEY, a, b });
            }
            return true;
        }
        if self.focus == usize::MAX { return false; }
        self.push(self.focus, Event { kind: EV_KEY, a, b });
        true
    }

    // ── Mouse fallback routing (the no-WM producer) ──────────────────────────

    /// Feed one cursor sample (`x`, `y`, button mask) from the scheduler's
    /// mouse pump to the focused task as content-local events — the same
    /// queues the WM pushes into when it runs.  Absolute screen coordinates
    /// are fine as "content-local" for delta consumers; the WM's
    /// window-local translation only matters to windowed apps.
    ///
    /// Emits an [`EV_MOUSE_MOVE`] when `(x, y)` changed and an
    /// [`EV_MOUSE_BUTTON`] edge (press mask with `b = 1`, release mask with
    /// `b = 0`) when the mask changed, move first; an unchanged sample emits
    /// nothing, so an idle cursor is silent.  Inert when `gui_owned` (the WM
    /// is running and pushing window-local events itself — routing twice
    /// would mix two coordinate frames in one queue) or when no task is
    /// focused.  The first feed establishes the baseline and emits no button
    /// edges.
    pub fn route_mouse(&mut self, x: u16, y: u16, btn: u8, gui_owned: bool) {
        if gui_owned || self.focus == usize::MAX { return; }
        let seen = ((btn as u64) << 32) | ((x as u64) << 16) | (y as u64);
        if self.m_have && self.m_last == seen { return; }
        let first = !self.m_have;
        let prev_btn = (self.m_last >> 32) as u8;
        let moved = first
            || ((self.m_last >> 16) as u16) != x
            || (self.m_last as u16) != y;
        self.m_last = seen;
        self.m_have = true;
        if moved {
            self.push(self.focus, Event { kind: EV_MOUSE_MOVE, a: x, b: y });
        }
        if !first && prev_btn != btn {
            let pressed  = btn & !prev_btn;
            let released = prev_btn & !btn;
            if pressed  != 0 {
                self.push(self.focus, Event { kind: EV_MOUSE_BUTTON, a: pressed as u16, b: 1 });
            }
            if released != 0 {
                self.push(self.focus, Event { kind: EV_MOUSE_BUTTON, a: released as u16, b: 0 });
            }
        }
    }
}

// ── Kernel wrappers ───────────────────────────────────────────────────────────
//
// The engine owns one global state; every caller is single-core cooperative
// (host fns on the caller's fiber, `destroy`/`spawn` in scheduler context,
// `route_key` from the keyboard path inside `mouse::pump`).  Host tests
// drive `InputState` directly and never touch these.

// SAFETY: single-core cooperative kernel; no ISR touches this state directly
// (keyboard bytes are demuxed in scheduler context by `mouse::pump`).
//
// NOTE: the wrappers below access STATE through `(*&raw mut STATE)` — a
// plain reference to a `static mut` trips the warn-by-default
// `static_mut_refs` lint; the single-core invariant above is what makes
// the raw-pointer form sound.
static mut STATE: InputState = InputState::new();

/// See [`InputState::set_focus`].
#[allow(dead_code)] // unused in host-test builds
pub fn set_focus(handle: usize) -> bool {
    unsafe { (*&raw mut STATE).set_focus(handle) }
}

/// See [`InputState::clear_focus`].
#[allow(dead_code)]
pub fn clear_focus(handle: usize) {
    unsafe { (*&raw mut STATE).clear_focus(handle); }
}

/// See [`InputState::clear_focus_any`].
#[allow(dead_code)]
pub fn clear_focus_any() {
    unsafe { (*&raw mut STATE).clear_focus_any(); }
}

/// See [`InputState::focus`].
#[allow(dead_code)]
pub fn focus() -> usize {
    unsafe { STATE.focus }
}

/// See [`InputState::push`].
#[allow(dead_code)]
pub fn push(handle: usize, ev: Event) -> bool {
    unsafe { (*&raw mut STATE).push(handle, ev) }
}

/// See [`InputState::pop`].
#[allow(dead_code)]
pub fn pop(handle: usize) -> Option<Event> {
    unsafe { (*&raw mut STATE).pop(handle) }
}

/// See [`InputState::queued`].
#[allow(dead_code)]
pub fn queued(handle: usize) -> usize {
    unsafe { (*&raw mut STATE).queued(handle) }
}

/// See [`InputState::reset_slot`].
#[allow(dead_code)]
pub fn reset_slot(handle: usize) {
    unsafe { (*&raw mut STATE).reset_slot(handle); }
}

/// See [`InputState::slot_died`].
#[allow(dead_code)]
pub fn slot_died(handle: usize) {
    unsafe { (*&raw mut STATE).slot_died(handle); }
}

/// See [`InputState::route_key`].
#[allow(dead_code)]
pub fn route_key(a: u16, b: u16) -> bool {
    unsafe { (*&raw mut STATE).route_key(a, b) }
}

/// See [`InputState::route_mouse`].
pub fn route_mouse(x: u16, y: u16, btn: u8, gui_owned: bool) {
    unsafe { (*&raw mut STATE).route_mouse(x, y, btn, gui_owned); }
}