//! Kernel-mediated inter-task RPC (IPC) — mailbox state machine.
//!
//! One [`IpcQueue`] per engine pool slot (keyed by *callee*) plus one
//! [`IpcBlocked`] record per slot (keyed by *caller*).  The caller side
//! submits a request and becomes blocked; the callee polls its own mailbox
//! (`recv_pending` / `argc` / `arg` / `copy_func_name`), dispatches via
//! normal wasm calls, and completes with `respond`.  The scheduler's
//! [`pump`] expires deadlines; [`cancel_waiters`] (called from
//! `engine::destroy`) unblocks everyone waiting on a dead slot with
//! [`ERR_DEAD`].
//!
//! Since E7 Sprint 1 a callee mailbox is a **queue** of up to
//! [`MAX_IPC_QUEUE`] requests, served FIFO, so several callers can have a
//! request in flight to one service instead of the second one getting
//! [`ERR_BUSY`].  The host-fn ABI is unchanged: the callee still peeks the
//! head and answers it.
//!
//! # Purity
//!
//! This file deliberately has **no dependencies on other kernel modules** —
//! every kernel coupling (PIT ticks, task-name lookup, export validation,
//! the fiber switch that actually blocks a caller) lives in the thin host-fn
//! wrappers in `engine.rs`, `task.rs`, and `scheduler.rs`.  The state
//! machine below is therefore unit-testable host-side: `wasm-test/tests/ipc.rs`
//! includes it via `#[path]` and drives `IpcState` directly.
//!
//! Design and rationale: `docs/IPC_Agile_plan.md`.

// ── Capacity ──────────────────────────────────────────────────────────────────

/// Number of IPC slots — must match `engine::MAX_INSTANCES` (asserted there).
pub const IPC_SLOTS: usize = 8;

/// Outstanding requests one callee mailbox holds (E7 Sprint 1).  A blocked
/// caller is not running, so it can never queue a second request — the queue
/// fills only with *distinct* callers, and 4 is a service's realistic
/// concurrency (a window server answering a few apps at once).  The 5th gets
/// [`ERR_BUSY`] rather than unbounded BSS.  `shortcut: 4 is a guess, not a
/// measurement — raise it if a real service ever reports -5 under load.`
pub const MAX_IPC_QUEUE: usize = 4;

/// Max i32 arguments per request (mirrors `task::MAX_TASK_ARGS`).
pub const MAX_IPC_ARGS: usize = 8;

/// Max function-name length in bytes (mirrors `task::MAX_NAME`).  Longer
/// names are truncated at [`IpcState::submit`]; the callee's export check in
/// `engine.rs` then rejects the truncated name with [`ERR_NO_EXPORT`].
pub const MAX_IPC_NAME: usize = 32;

// ── Status codes ──────────────────────────────────────────────────────────────

/// Success.
pub const OK: i32 = 0;
/// No live task with that name (callee side of `ipc.call`).
pub const ERR_NO_TASK: i32 = -1;
/// The callee name resolves to the calling task itself.
pub const ERR_SELF: i32 = -2;
/// The deadline elapsed before the callee responded.
pub const ERR_TIMEOUT: i32 = -3;
/// The callee task died while the caller was blocked.
pub const ERR_DEAD: i32 = -4;
/// The callee mailbox queue is full — all [`MAX_IPC_QUEUE`] slots hold an
/// outstanding request from a *different* caller (a caller that is already
/// blocked cannot submit another).  E7 Sprint 1 turned this from "one request
/// per callee" into "queue full".
pub const ERR_BUSY: i32 = -5;
/// A `(ptr, len)` argument fell outside the caller's linear memory.
#[allow(dead_code)] // unused in host-test builds
pub const ERR_BAD_PTR: i32 = -6;
/// `argc` was negative or exceeded [`MAX_IPC_ARGS`].
pub const ERR_ARGC: i32 = -7;
/// The requested function is not exported by the callee module.
#[allow(dead_code)] // unused in host-test builds
pub const ERR_NO_EXPORT: i32 = -8;
/// Call cycle (A→B→A): blocking `caller` on `callee` would complete a wait
/// chain — nobody can respond, so [`IpcState::submit`] rejects it at block
/// time instead of hanging (see [`IpcState::would_cycle`]).
#[allow(dead_code)]
pub const ERR_CYCLE: i32 = -9;
/// `ipc.call` from a foreground `run` context: only `task-run` tasks are
/// registered in the task queue, and only they can be blocked/unblocked by
/// the scheduler (a foreground module's RPC could never be answered — the
/// scheduler doesn't run while the shell is inside `engine::run`).
#[allow(dead_code)] // unused in host-test builds
pub const ERR_FOREGROUND: i32 = -10;

/// Sentinel deadline meaning "block forever".
pub const NO_DEADLINE: u64 = u64::MAX;

// ── State ─────────────────────────────────────────────────────────────────────

/// One queued request in a callee mailbox (E7 Sprint 1 — was the whole
/// mailbox; the per-request `result`/`status` fields went with it, since
/// `respond` copies the payload straight into the caller's blocked record and
/// nothing ever read them back off the request).
#[derive(Clone, Copy)]
pub struct IpcRequest {
    /// Unique id (from [`IpcState::next_id`], never reused within a boot).
    ///
    /// E7 Sprint 2: a request must be *nameable*, because withdrawal (a
    /// timed-out caller's request leaving the queue) can move the head
    /// underneath a callee that has already peeked it.  Without an id, that
    /// callee's `respond` would pop the **next** caller's request and deliver
    /// the wrong result — silently.  [`IpcState::respond`] answers the request
    /// the callee last *peeked*, by id, wherever it now sits.
    pub id:  u64,
    /// Pool slot of the blocked caller.
    pub caller_slot: usize,
    /// Requested export name (truncated to [`MAX_IPC_NAME`]).
    pub func_name:  [u8; MAX_IPC_NAME],
    pub func_len:   usize,
    /// i32 arguments, zero-padded to [`MAX_IPC_ARGS`].
    pub args:       [i32; MAX_IPC_ARGS],
    pub argc:       usize,
}

impl IpcRequest {
    /// An empty request (queue filler; never read while `len` is 0).
    const fn blank() -> Self {
        IpcRequest {
            id:          0,
            caller_slot: usize::MAX,
            func_name:   [0u8; MAX_IPC_NAME],
            func_len:    0,
            args:        [0i32; MAX_IPC_ARGS],
            argc:        0,
        }
    }
}

/// A callee's mailbox: a FIFO of outstanding requests (E7 Sprint 1).  The
/// callee peeks the head, answers it, and the next request becomes the head.
#[derive(Clone, Copy)]
pub struct IpcQueue {
    reqs: [IpcRequest; MAX_IPC_QUEUE],
    len:  usize,
}

impl IpcQueue {
    /// An empty mailbox.
    const fn blank() -> Self {
        IpcQueue { reqs: [IpcRequest::blank(); MAX_IPC_QUEUE], len: 0 }
    }

    /// Append at the tail; `false` when full (the caller gets [`ERR_BUSY`]).
    fn push(&mut self, req: IpcRequest) -> bool {
        if self.len >= MAX_IPC_QUEUE { return false; }
        self.reqs[self.len] = req;
        self.len += 1;
        true
    }

    /// The request the callee is looking at, or `None` when idle.
    fn head(&self) -> Option<&IpcRequest> {
        if self.len == 0 { None } else { Some(&self.reqs[0]) }
    }

    /// The queued request with this id, wherever it sits (E7 Sprint 3 — the
    /// peeked request is not necessarily the head any more).
    fn find_id(&self, id: u64) -> Option<&IpcRequest> {
        self.reqs[..self.len].iter().find(|r| r.id == id)
    }

    /// Remove one request by id, returning it; `None` if it is not queued
    /// (already withdrawn or answered).  Used by [`IpcState::respond`], which
    /// must answer *the request the callee peeked* rather than whatever
    /// happens to be at the head now.
    fn remove_id(&mut self, id: u64) -> Option<IpcRequest> {
        let mut i = 0;
        while i < self.len {
            if self.reqs[i].id == id {
                let req = self.reqs[i];
                for j in i..self.len - 1 { self.reqs[j] = self.reqs[j + 1]; }
                self.len -= 1;
                return Some(req);
            }
            i += 1;
        }
        None
    }

    /// Drop every request whose caller is `slot` (that caller died); returns
    /// how many went.  Used by [`IpcState::cancel_waiters`].
    fn remove_caller(&mut self, slot: usize) -> usize {
        let mut out = 0;
        let mut i = 0;
        while i < self.len {
            if self.reqs[i].caller_slot == slot {
                for j in i..self.len - 1 { self.reqs[j] = self.reqs[j + 1]; }
                self.len -= 1;
                out += 1;
            } else {
                i += 1;
            }
        }
        out
    }
}

/// Per-caller blocked record, keyed by *caller* pool slot.
#[derive(Clone, Copy)]
pub struct IpcBlocked {
    /// `true` while the caller task must stay out of the scheduler's run
    /// queue (`task::is_task_runnable` consults [`IpcState::is_blocked`]).
    pub blocked:     bool,
    /// Pool slot of the callee this caller is waiting on.
    pub callee_slot: usize,
    /// Absolute PIT tick at which the wait expires ([`NO_DEADLINE`] = forever).
    pub deadline:    u64,
    /// Last `ipc.call` status: the unblock reason (ok / timeout / dead) or a
    /// fast-path error code.  Persists after unblock — this is what the
    /// `ipc.status` host fn reads to disambiguate negative results.
    pub status:      i32,
    /// Result payload delivered by `respond` (valid when `status == OK`).
    pub result:      i64,
}

impl IpcBlocked {
    /// A clear record (task not blocked; status resets to [`OK`]).
    pub const fn blank() -> Self {
        IpcBlocked {
            blocked:     false,
            callee_slot: usize::MAX,
            deadline:    NO_DEADLINE,
            status:      OK,
            result:      0,
        }
    }
}

/// All IPC state: one mailbox queue plus one blocked record per pool slot.
#[derive(Clone, Copy)]
pub struct IpcState {
    mailboxes: [IpcQueue; IPC_SLOTS],
    blocked:   [IpcBlocked;  IPC_SLOTS],
    /// Id handed to the next submitted request (E7 Sprint 2).  Starts at 1 so
    /// `0` can mean "no request" in [`IpcState::peeked`].
    next_id:   u64,
    /// Per slot: the id of the request that slot's task most recently **peeked**
    /// (`recv` / `argc` / `arg` / `func_name`).  `0` = never peeked.  This is
    /// what makes [`IpcState::respond`] precise — see [`IpcRequest::id`].
    peeked:    [u64; IPC_SLOTS],
}

impl IpcState {
    /// Zeroed state (no requests, nobody blocked).
    pub const fn new() -> Self {
        IpcState {
            mailboxes: [IpcQueue::blank(); IPC_SLOTS],
            blocked:   [IpcBlocked::blank();  IPC_SLOTS],
            next_id:   1,
            peeked:    [0u64; IPC_SLOTS],
        }
    }

    // ── Caller side ───────────────────────────────────────────────────────────

    /// Submit a request from `caller` to `callee` and block the caller.
    ///
    /// `func_name` is truncated to [`MAX_IPC_NAME`]; `args` must have at
    /// most [`MAX_IPC_ARGS`] entries.  `deadline` is an absolute PIT tick
    /// ([`NO_DEADLINE`] blocks forever).  On success the caller's blocked
    /// record is armed and [`OK`] is returned; on failure the error code is
    /// recorded as the caller's last status (so `ipc.status` reports it)
    /// and returned — nothing is blocked.
    pub fn submit(&mut self, caller: usize, callee: usize, func_name: &[u8],
                  args: &[i32], deadline: u64) -> i32 {
        if caller >= IPC_SLOTS || callee >= IPC_SLOTS {
            return ERR_NO_TASK;
        }
        if caller == callee {
            return self.note_error(caller, ERR_SELF);
        }
        if self.mailboxes[callee].len >= MAX_IPC_QUEUE {
            return self.note_error(caller, ERR_BUSY);
        }
        if args.len() > MAX_IPC_ARGS {
            return self.note_error(caller, ERR_ARGC);
        }

        // Cycle guard (IPC epic, Sprint 2): if the callee — or anything
        // further down its wait chain — is already waiting on the caller,
        // blocking would deadlock both tasks (nobody can respond, and with
        // `deadline == NO_DEADLINE` neither can a timeout).  Reject at block
        // time with -9 instead.  A blocked task never runs `ipc.call`, so
        // this is exactly the A→B→A shape (any slot count ≥ 2).
        if self.would_cycle(caller, callee) {
            return self.note_error(caller, ERR_CYCLE);
        }

        let len = func_name.len().min(MAX_IPC_NAME);
        let mut name = [0u8; MAX_IPC_NAME];
        name[..len].copy_from_slice(&func_name[..len]);

        let mut mbox_args = [0i32; MAX_IPC_ARGS];
        mbox_args[..args.len()].copy_from_slice(args);

        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1); // never hand out 0
        let pushed = self.mailboxes[callee].push(IpcRequest {
            id,
            caller_slot: caller,
            func_name:   name,
            func_len:    len,
            args:        mbox_args,
            argc:        args.len(),
        });
        debug_assert!(pushed); // the ERR_BUSY check above bounds the queue
        self.blocked[caller] = IpcBlocked {
            blocked:     true,
            callee_slot: callee,
            deadline,
            status:      OK,
            result:      0,
        };
        OK
    }

    /// Record a fast-path error as the caller's last status (the caller
    /// keeps running — nothing was blocked).  Returns the code.
    pub fn note_error(&mut self, caller: usize, status: i32) -> i32 {
        if caller < IPC_SLOTS {
            self.blocked[caller].status = status;
        }
        status
    }

    /// Pool slot of the task whose request this slot's task last **peeked** —
    /// the `ipc.caller` host fn (E7 Sprint 3).  `None` when nothing is peeked
    /// or that request has since left the queue (withdrawn, answered, or
    /// swept), so a service can never be handed a stale identity.
    ///
    /// This is what lets a service tell *who* asked: per-caller state, or
    /// replying to one specific caller.  E4's window server is the case that
    /// needs it — a `win.create` request has to be attributed to an app.
    pub fn peeked_caller(&self, slot: usize) -> Option<usize> {
        if slot >= IPC_SLOTS { return None; }
        let id = self.peeked[slot];
        if id == 0 { return None; }
        self.mailboxes[slot].find_id(id).map(|r| r.caller_slot)
    }

    /// Last `ipc.call` status for this slot — the `ipc.status` host fn.
    pub fn last_status(&self, caller: usize) -> i32 {
        if caller >= IPC_SLOTS { return ERR_NO_TASK; }
        self.blocked[caller].status
    }

    /// Take the outcome of a completed / unblocked call: clears the blocked
    /// flag but keeps `status`/`result` recorded for `ipc.status`.
    ///
    /// `status == OK` → the callee responded and `result` is its payload;
    /// otherwise `status` is the error code (timeout / dead) to surface.
    pub fn take_response(&mut self, caller: usize) -> (i32, i64) {
        if caller >= IPC_SLOTS { return (ERR_NO_TASK, 0); }
        let b = &mut self.blocked[caller];
        b.blocked = false;
        (b.status, b.result)
    }

    /// `true` while the slot's task must stay out of the run queue.
    pub fn is_blocked(&self, slot: usize) -> bool {
        slot < IPC_SLOTS && self.blocked[slot].blocked
    }

    /// The pool slot this slot's task is blocked waiting on, or `None` if
    /// it isn't blocked (or the slot is out of range).  Feeds
    /// [`IpcState::would_cycle`] and the `ipc dump` debug command.
    pub fn blocked_on(&self, slot: usize) -> Option<usize> {
        if slot < IPC_SLOTS && self.blocked[slot].blocked {
            Some(self.blocked[slot].callee_slot)
        } else {
            None
        }
    }

    /// Cycle probe (IPC epic, Sprint 2): would blocking `caller` on `callee`
    /// complete a wait chain — A→B→…→caller?  Called from [`IpcState::submit`]
    /// at block time; a `true` verdict is rejected with [`ERR_CYCLE`].
    ///
    /// The walk follows the *callee's* chain: a blocked task never runs
    /// `ipc.call`, so the blocked graph is acyclic by construction and each
    /// hop lands on a distinct slot.  A **queued** request (E7 Sprint 1) does
    /// not add a hop — its caller is blocked on the callee, which is exactly
    /// the edge the walk already follows, so a service holding queued requests
    /// from A and B that calls A back is still caught (`blocked_on(A)` is the
    /// service).
    pub fn would_cycle(&self, caller: usize, callee: usize) -> bool {
        let mut probe = callee;
        for _ in 0..IPC_SLOTS {
            match self.blocked_on(probe) {
                Some(next) if next == caller => return true,
                Some(next) => probe = next,
                None => return false,
            }
        }
        false
    }

    // ── Callee side ───────────────────────────────────────────────────────────

    /// Id of the head request, recorded as this slot's **peek** so
    /// [`IpcState::respond`] answers that one and no other.  `0` = idle mailbox
    /// (nothing to look at; the previous peek stays recorded).
    fn peek_head(&mut self, slot: usize) -> u64 {
        if slot >= IPC_SLOTS { return 0; }
        let id = match self.mailboxes[slot].head() { Some(r) => r.id, None => 0 };
        if id != 0 { self.peeked[slot] = id; }
        id
    }

    /// `true` if a request is pending for this slot (`ipc.recv`).  Peek; the
    /// head request survives until [`IpcState::respond`] or the callee dies.
    pub fn recv_pending(&mut self, slot: usize) -> bool {
        self.peek_head(slot) != 0
    }

    /// Arg count of the head request (`0` if none) — `ipc.argc`.
    pub fn argc(&mut self, slot: usize) -> usize {
        self.peek_head(slot);
        if slot >= IPC_SLOTS { return 0; }
        match self.mailboxes[slot].head() { Some(r) => r.argc, None => 0 }
    }

    /// Arg `i` of the head request; `0` if out of range — `ipc.arg`.
    pub fn arg(&mut self, slot: usize, i: usize) -> i32 {
        self.peek_head(slot);
        if slot >= IPC_SLOTS { return 0; }
        match self.mailboxes[slot].head() {
            Some(r) if i < r.argc => r.args[i],
            _ => 0,
        }
    }

    /// Copy the pending request's function name into `dst`; returns bytes
    /// copied (truncated to `dst.len()`), or `-1` if no request — the
    /// `ipc.func_name` host fn.  Identity for dispatch is the *name*, not a
    /// numeric export index, so it can't break when the callee's module
    /// layout changes.
    pub fn copy_func_name(&mut self, slot: usize, dst: &mut [u8]) -> i32 {
        self.peek_head(slot);
        if slot >= IPC_SLOTS { return -1; }
        let Some(mb) = self.mailboxes[slot].head() else { return -1; };
        let n = mb.func_len.min(dst.len());
        dst[..n].copy_from_slice(&mb.func_name[..n]);
        n as i32
    }

    /// Answer the request this slot's task last **peeked** with `result`,
    /// unblock its caller and remove it from the queue.  Returns `0` on
    /// success, `-1` if nothing was peeked or that request is already gone.
    ///
    /// Answering *by id* rather than "whatever is at the head" is what makes
    /// withdrawal (E7 Sprint 2) safe: a request withdrawn under a callee that
    /// has already peeked it moves the head, and a head-pop here would hand
    /// the **next** caller this caller's result.
    ///
    /// A response that arrives *after* the caller was unblocked (timeout) or
    /// killed is dropped: the request is gone from the queue, and the caller's
    /// blocked record is only touched while it is actually blocked here.
    pub fn respond(&mut self, slot: usize, result: i64) -> i32 {
        if slot >= IPC_SLOTS { return -1; }
        let id = self.peeked[slot];
        if id == 0 { return -1; } // never peeked — nothing to answer
        let Some(req) = self.mailboxes[slot].remove_id(id) else { return -1; };
        self.peeked[slot] = 0;
        let caller = req.caller_slot;
        if caller < IPC_SLOTS {
            let b = &mut self.blocked[caller];
            if b.blocked && b.callee_slot == slot {
                b.blocked = false;
                b.status  = OK;
                b.result  = result;
            }
        }
        OK
    }

    // ── Scheduler / lifecycle ─────────────────────────────────────────────────

    /// Unblock every caller whose deadline has passed (`now >= deadline`) and
    /// **withdraw** its request from the callee's queue (E7 Sprint 2).  Called
    /// from the scheduler loop with the current PIT tick.
    ///
    /// Withdrawal is what stops a timed-out caller from poisoning the service:
    /// before it, the request lingered until the callee served it or the caller
    /// died, occupying a [`MAX_IPC_QUEUE`] slot the whole time.  A callee that
    /// had already peeked the request finds it gone and its `respond` returns
    /// `-1` — it cannot eat the next caller's request, because
    /// [`IpcState::respond`] answers by id.
    pub fn expire(&mut self, now: u64) {
        // Two passes: the withdrawal below needs `&mut mailboxes` while the
        // deadline loop holds `&mut blocked`, and Rust won't lend both fields
        // of one `&mut self` across a single loop.
        let mut expired = [(usize::MAX, usize::MAX); IPC_SLOTS];
        let mut n = 0;
        for (caller, b) in self.blocked.iter_mut().enumerate() {
            if b.blocked && b.deadline != NO_DEADLINE && now >= b.deadline {
                b.blocked = false;
                b.status  = ERR_TIMEOUT;
                b.result  = 0;
                if n < IPC_SLOTS {
                    expired[n] = (caller, b.callee_slot);
                    n += 1;
                }
            }
        }
        for i in 0..n {
            let (caller, callee) = expired[i];
            if callee < IPC_SLOTS {
                self.mailboxes[callee].remove_caller(caller);
            }
        }
    }

    /// A pool slot has died (`engine::destroy`).  Three cleanups, in order:
    ///
    /// 1. Callers blocked on the dead slot are unblocked with [`ERR_DEAD`].
    /// 2. Requests the dead task sent *as a caller* are swept out of every
    ///    living callee's queue — the dead slot may be reused, and a late
    ///    `respond` must never touch the new occupant's blocked record.
    /// 3. The dead slot's own records are cleared (it may itself have been a
    ///    blocked caller, and its queue may still hold requests nobody can
    ///    answer now).
    pub fn cancel_waiters(&mut self, dead: usize) {
        for b in self.blocked.iter_mut() {
            if b.blocked && b.callee_slot == dead {
                b.blocked = false;
                b.status  = ERR_DEAD;
                b.result  = 0;
            }
        }
        for q in self.mailboxes.iter_mut() {
            q.remove_caller(dead);
        }
        if dead < IPC_SLOTS {
            self.blocked[dead]   = IpcBlocked::blank();
            self.mailboxes[dead] = IpcQueue::blank();
            self.peeked[dead]    = 0;
        }
    }

    // ── Debug ─────────────────────────────────────────────────────────────────

    /// Snapshot one slot's mailbox + blocked record for the `ipc dump` shell
    /// command (IPC epic, Sprint 2).  Copies everything the dump prints, so
    /// the shell needs no further accessors; out-of-range slots read empty.
    pub fn dump(&self, slot: usize) -> SlotDump {
        let mut d = SlotDump {
            queued:      0,
            req_valid:   false,
            caller_slot: usize::MAX,
            func_name:   [0u8; MAX_IPC_NAME],
            func_len:    0,
            args:        [0i32; MAX_IPC_ARGS],
            argc:        0,
            blocked:     false,
            callee_slot: usize::MAX,
            deadline:    NO_DEADLINE,
            status:      OK,
        };
        if slot >= IPC_SLOTS { return d; }
        let q = &self.mailboxes[slot];
        d.queued = q.len;
        if let Some(mb) = q.head() {
            d.req_valid   = true;
            d.caller_slot = mb.caller_slot;
            d.func_name   = mb.func_name;
            d.func_len    = mb.func_len;
            d.args        = mb.args;
            d.argc        = mb.argc;
        }
        let b = &self.blocked[slot];
        if b.blocked {
            d.blocked     = true;
            d.callee_slot = b.callee_slot;
            d.deadline    = b.deadline;
        }
        d.status = b.status;
        d
    }
}

/// Everything [`IpcState::dump`] prints for one slot — a flat copy so the
/// shell command needs no further IPC accessors.
#[derive(Clone, Copy)]
pub struct SlotDump {
    /// Mailbox: requests outstanding.  `0` = idle, `1` = only the head below,
    /// `>1` = that many queued behind it (E7 Sprint 1).
    pub queued: usize,
    /// Mailbox: a request is outstanding (the head — the one below).
    pub req_valid: bool,
    /// Mailbox: pool slot of the blocked caller.
    pub caller_slot: usize,
    /// Mailbox: requested function name (first `func_len` bytes).
    pub func_name: [u8; MAX_IPC_NAME],
    pub func_len:  usize,
    /// Mailbox: i32 arguments (first `argc` entries).
    pub args: [i32; MAX_IPC_ARGS],
    pub argc: usize,
    /// Blocked record: this slot's task is waiting on `callee_slot`.
    pub blocked: bool,
    /// Blocked record: pool slot being waited on.
    pub callee_slot: usize,
    /// Blocked record: absolute PIT tick of the deadline.
    pub deadline: u64,
    /// Blocked record: last `ipc.call` status (ok, or the error code).
    pub status: i32,
}

// ── Kernel-global state and thin wrappers ─────────────────────────────────────
//
// The kernel owns exactly one [`IpcState`]; the wrappers below are the only
// entry points used by `engine.rs` / `task.rs` / `scheduler.rs`.  Host-side
// tests drive `IpcState` directly and never touch these.
//
// SAFETY: single-core cooperative kernel.  Mutations happen from one context
// at a time: host fns run on the caller's fiber (between scheduler steps),
// `pump` runs in scheduler context, `cancel_waiters` runs inside `destroy`
// (scheduler/task_step context).  No ISR touches this state.

//
// NOTE: the wrappers below access STATE through `(*&raw mut STATE)` — a
// plain reference to a `static mut` trips the warn-by-default
// `static_mut_refs` lint; the single-core invariant above is what makes
// the raw-pointer form sound.
static mut STATE: IpcState = IpcState::new();

/// See [`IpcState::submit`].
#[allow(dead_code)] // unused in host-test builds
pub fn submit(caller: usize, callee: usize, func_name: &[u8], args: &[i32], deadline: u64) -> i32 {
    unsafe { (*&raw mut STATE).submit(caller, callee, func_name, args, deadline) }
}

/// See [`IpcState::note_error`].
#[allow(dead_code)] // unused in host-test builds
pub fn note_error(caller: usize, status: i32) {
    unsafe { (*&raw mut STATE).note_error(caller, status); }
}

/// See [`IpcState::last_status`].
#[allow(dead_code)] // unused in host-test builds
pub fn last_status(caller: usize) -> i32 {
    unsafe { (*&raw mut STATE).last_status(caller) }
}

/// See [`IpcState::peeked_caller`].
#[allow(dead_code)] // unused in host-test builds
pub fn peeked_caller(slot: usize) -> Option<usize> {
    unsafe { (*&raw mut STATE).peeked_caller(slot) }
}

/// See [`IpcState::take_response`].
#[allow(dead_code)] // unused in host-test builds
pub fn take_response(caller: usize) -> (i32, i64) {
    unsafe { (*&raw mut STATE).take_response(caller) }
}

/// See [`IpcState::is_blocked`].
#[allow(dead_code)] // unused in host-test builds
pub fn is_blocked(slot: usize) -> bool {
    unsafe { (*&raw mut STATE).is_blocked(slot) }
}

/// See [`IpcState::recv_pending`].
#[allow(dead_code)] // unused in host-test builds
pub fn recv_pending(slot: usize) -> bool {
    unsafe { (*&raw mut STATE).recv_pending(slot) }
}

/// See [`IpcState::argc`].
#[allow(dead_code)] // unused in host-test builds
pub fn argc(slot: usize) -> usize {
    unsafe { (*&raw mut STATE).argc(slot) }
}

/// See [`IpcState::arg`].
#[allow(dead_code)] // unused in host-test builds
pub fn arg(slot: usize, i: usize) -> i32 {
    unsafe { (*&raw mut STATE).arg(slot, i) }
}

/// See [`IpcState::copy_func_name`].
#[allow(dead_code)] // unused in host-test builds
pub fn copy_func_name(slot: usize, dst: &mut [u8]) -> i32 {
    unsafe { (*&raw mut STATE).copy_func_name(slot, dst) }
}

/// See [`IpcState::respond`].
#[allow(dead_code)] // unused in host-test builds
pub fn respond(slot: usize, result: i64) -> i32 {
    unsafe { (*&raw mut STATE).respond(slot, result) }
}

/// Scheduler hook: expire IPC deadlines (see [`IpcState::expire`]).
#[allow(dead_code)] // unused in host-test builds
pub fn pump(now: u64) {
    unsafe { (*&raw mut STATE).expire(now); }
}

/// See [`IpcState::would_cycle`].
#[allow(dead_code)] // unused in host-test builds
pub fn would_cycle(caller: usize, callee: usize) -> bool {
    unsafe { (*&raw mut STATE).would_cycle(caller, callee) }
}

/// See [`IpcState::dump`] — snapshot for the `ipc` shell command.
#[allow(dead_code)] // unused in host-test builds
pub fn dump(slot: usize) -> SlotDump {
    unsafe { (*&raw mut STATE).dump(slot) }
}

/// Death hook: unblock waiters on a dead slot (see [`IpcState::cancel_waiters`]).
#[allow(dead_code)] // unused in host-test builds
pub fn cancel_waiters_for(dead: usize) {
    unsafe { (*&raw mut STATE).cancel_waiters(dead); }
}