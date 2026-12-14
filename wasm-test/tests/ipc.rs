//! Host-side unit tests for the IPC mailbox state machine (IPC epic,
//! Sprint 0 — docs/IPC_Agile_plan.md).
//!
//! `kernel/src/wasm/ipc.rs` is included directly via `#[path]` — the same
//! trick `wasm-test/tests/mouse.rs` uses — so these tests exercise the real
//! kernel code.  The module is deliberately pure (no kernel deps): the
//! kernel couplings (PIT ticks, task-name lookup, the fiber switch) live in
//! the engine/task/scheduler wrappers and are covered by the QEMU E2E
//! checks (Sprint 2).
//!
//! Run: cd wasm-test && cargo test --test ipc

#[path = "../../kernel/src/wasm/ipc.rs"]
mod ipc;

use ipc::{IpcState, OK, ERR_SELF, ERR_BUSY, ERR_ARGC, ERR_TIMEOUT, ERR_DEAD,
          ERR_NO_TASK, ERR_CYCLE, MAX_IPC_ARGS, MAX_IPC_NAME, MAX_IPC_QUEUE, NO_DEADLINE};

const CALLER: usize = 0;
const CALLEE: usize = 1;

fn state_with_request(deadline: u64) -> IpcState {
    let mut s = IpcState::new();
    assert_eq!(s.submit(CALLER, CALLEE, b"add", &[3, 4], deadline), OK);
    s
}

/// A real callee peeks the head before answering it (`ipc.recv` → dispatch →
/// `ipc.respond`), and the **peek** is what records which request the answer
/// is for (E7 Sprint 2 — `respond` answers by id, not by head position).
/// A test that skips the peek would be exercising a path no userland takes.
fn respond_peeked(s: &mut IpcState, callee: usize, result: i64) -> i32 {
    assert!(s.recv_pending(callee), "no request to answer");
    s.respond(callee, result)
}

// ── Happy path ────────────────────────────────────────────────────────────────

#[test]
fn submit_round_trip() {
    let mut s = state_with_request(NO_DEADLINE);

    // Caller is blocked; callee sees a pending request.
    assert!(s.is_blocked(CALLER));
    assert!(!s.is_blocked(CALLEE));
    assert!(s.recv_pending(CALLEE));
    assert!(!s.recv_pending(CALLER));

    // Callee reads the request.
    assert_eq!(s.argc(CALLEE), 2);
    assert_eq!(s.arg(CALLEE, 0), 3);
    assert_eq!(s.arg(CALLEE, 1), 4);
    assert_eq!(s.arg(CALLEE, 2), 0); // out of range reads zero

    let mut name = [0u8; MAX_IPC_NAME];
    assert_eq!(s.copy_func_name(CALLEE, &mut name), 3);
    assert_eq!(&name[..3], b"add");

    // Respond → caller unblocked with the result.
    assert_eq!(s.respond(CALLEE, 7), OK);
    assert!(!s.recv_pending(CALLEE));
    assert!(!s.is_blocked(CALLER));

    let (status, result) = s.take_response(CALLER);
    assert_eq!(status, OK);
    assert_eq!(result, 7);
    assert_eq!(s.last_status(CALLER), OK); // status persists for ipc.status()
}

#[test]
fn negative_results_survive() {
    let mut s = state_with_request(NO_DEADLINE);
    respond_peeked(&mut s, CALLEE, -42);
    let (status, result) = s.take_response(CALLER);
    // status is OK (the call succeeded); the result is legitimately negative.
    assert_eq!(status, OK);
    assert_eq!(result, -42);
}

// ── Caller-side rejection ─────────────────────────────────────────────────────

#[test]
fn self_call_rejected() {
    let mut s = IpcState::new();
    assert_eq!(s.submit(CALLER, CALLER, b"add", &[], NO_DEADLINE), ERR_SELF);
    assert!(!s.is_blocked(CALLER));
    assert_eq!(s.last_status(CALLER), ERR_SELF); // recorded for ipc.status()
}

#[test]
fn timed_out_request_is_withdrawn() {
    // E7 Sprint 2: a timeout now *cancels*.  The request leaves the callee's
    // queue, so a stale one occupies no slot — and (pre-Sprint-1) cannot
    // reject a resubmit with -5 either.
    let mut s = IpcState::new();
    assert_eq!(s.submit(CALLER, CALLEE, b"add", &[1], 100), OK);
    s.expire(100);                    // caller unblocked with timeout…
    assert!(!s.is_blocked(CALLER));
    let (st, _) = s.take_response(CALLER);
    assert_eq!(st, ERR_TIMEOUT);      // …and the caller sees it.
    assert!(!s.recv_pending(CALLEE)); // the request is withdrawn.
    assert_eq!(s.dump(CALLEE).queued, 0);

    // A retry is accepted straight away, with nothing behind it.
    assert_eq!(s.submit(CALLER, CALLEE, b"add", &[1], NO_DEADLINE), OK);
    assert_eq!(s.dump(CALLEE).queued, 1);
    respond_peeked(&mut s, CALLEE, 2);
    assert_eq!(s.dump(CALLEE).queued, 0);
}

#[test]
fn withdrawal_frees_a_queue_slot() {
    // The point of Sprint 2: four timed-out callers do not lock the service.
    const C: usize = 7;
    let mut s = IpcState::new();
    for caller in 0..MAX_IPC_QUEUE {
        assert_eq!(s.submit(caller, C, b"add", &[], 100), OK);
    }
    assert_eq!(s.dump(C).queued, MAX_IPC_QUEUE);
    s.expire(100);                    // all four time out and are withdrawn
    assert_eq!(s.dump(C).queued, 0);
    assert_eq!(s.submit(0, C, b"add", &[], NO_DEADLINE), OK); // not -5
}

#[test]
fn caller_identity_names_the_peeked_request() {
    // E7 Sprint 3: a service can tell *who* asked — but only about the request
    // it actually peeked, and only while that request is still queued.
    const C: usize = 3;
    let mut s = IpcState::new();
    assert_eq!(s.peeked_caller(C), None);            // nothing peeked yet
    s.submit(0, C, b"add", &[], NO_DEADLINE);
    s.submit(1, C, b"add", &[], NO_DEADLINE);
    assert_eq!(s.peeked_caller(C), None);            // queued, not yet peeked
    assert!(s.recv_pending(C));                      // …peek the head
    assert_eq!(s.peeked_caller(C), Some(0));
    respond_peeked(&mut s, C, 1);                    // answers caller 0
    assert_eq!(s.peeked_caller(C), None);            // …its identity is consumed
    assert!(s.recv_pending(C));
    assert_eq!(s.peeked_caller(C), Some(1));         // the next peek names caller 1
}

#[test]
fn caller_identity_goes_stale_with_the_request() {
    // A withdrawn request must not leave a stale identity behind — the service
    // would attribute the next answer to a caller that is gone.
    const C: usize = 3;
    let mut s = IpcState::new();
    s.submit(0, C, b"add", &[], 100);
    assert!(s.recv_pending(C));
    assert_eq!(s.peeked_caller(C), Some(0));
    s.expire(100);                                   // withdrawn under the callee
    assert_eq!(s.peeked_caller(C), None);
    assert_eq!(s.respond(C, 7), -1);
}

#[test]
fn late_respond_does_not_eat_the_next_callers_request() {
    // The hazard withdrawal creates, and the reason requests carry an id.
    // The callee peeked A; A times out and is withdrawn; B's request is now at
    // the head.  Popping the head would hand **B** A's result — answering by id
    // drops the stale answer and leaves B untouched.
    const C: usize = 3;
    let mut s = IpcState::new();
    s.submit(0, C, b"add", &[1], 100);        // A → C
    assert!(s.recv_pending(C));               // …the callee peeks A
    s.submit(1, C, b"add", &[2], NO_DEADLINE); // B queues behind A
    s.expire(100);                            // A times out; A is withdrawn
    assert_eq!(s.dump(C).queued, 1);          // only B is left
    assert_eq!(s.respond(C, 7), -1);          // the stale answer finds nothing
    assert_eq!(s.arg(C, 0), 2);               // B's request is untouched
    assert!(s.is_blocked(1));
    respond_peeked(&mut s, C, 8);             // …and B is answered normally
    let (st, r) = s.take_response(1);
    assert_eq!((st, r), (OK, 8));
    assert!(!s.is_blocked(1));
}

// ── Request queues (E7 Sprint 1) ───────────────────────────────────────────────

#[test]
fn second_caller_queues_behind_the_first() {
    // The headline: two callers can have a request in flight to one callee
    // (this used to be -5 busy for the second).  Served FIFO.
    const C: usize = 3;
    let mut s = IpcState::new();
    assert_eq!(s.submit(0, C, b"add", &[1], NO_DEADLINE), OK);
    assert_eq!(s.submit(1, C, b"add", &[2], NO_DEADLINE), OK);
    assert!(s.is_blocked(0) && s.is_blocked(1));
    assert_eq!(s.dump(C).queued, 2);
    assert_eq!(s.arg(C, 0), 1); // the head is the first caller's request

    assert_eq!(s.respond(C, 10), OK);
    assert!(!s.is_blocked(0));
    assert!(s.is_blocked(1));            // still waiting, now at the head
    let (st, r) = s.take_response(0);
    assert_eq!((st, r), (OK, 10));

    assert_eq!(s.arg(C, 0), 2); // slot 1's request is now the head
    assert_eq!(s.respond(C, 20), OK);
    let (st, r) = s.take_response(1);
    assert_eq!((st, r), (OK, 20));
    assert_eq!(s.dump(C).queued, 0);
    assert!(!s.recv_pending(C));
}

#[test]
fn queue_full_rejects_with_busy() {
    // -5 survives, but only for a genuinely full queue: MAX_IPC_QUEUE
    // *distinct* callers, not "any request outstanding".
    const C: usize = 7;
    let mut s = IpcState::new();
    for caller in 0..MAX_IPC_QUEUE {
        assert_eq!(s.submit(caller, C, b"add", &[], NO_DEADLINE), OK);
    }
    assert_eq!(s.dump(C).queued, MAX_IPC_QUEUE);
    assert_eq!(s.submit(MAX_IPC_QUEUE, C, b"add", &[], NO_DEADLINE), ERR_BUSY);
    assert_eq!(s.last_status(MAX_IPC_QUEUE), ERR_BUSY);
    assert!(!s.is_blocked(MAX_IPC_QUEUE)); // the rejected caller keeps running

    // Answering one frees a slot for the rejected caller.
    respond_peeked(&mut s, C, 1);
    assert_eq!(s.submit(MAX_IPC_QUEUE, C, b"add", &[], NO_DEADLINE), OK);
    assert_eq!(s.dump(C).queued, MAX_IPC_QUEUE);
}

#[test]
fn dead_caller_is_swept_from_mid_queue() {
    // cancel_waiters removes the dead caller's request wherever it sits, not
    // just at the head — the survivors close up and still get answered.
    const C: usize = 3;
    let mut s = IpcState::new();
    for (i, caller) in [0usize, 1, 2].into_iter().enumerate() {
        assert_eq!(s.submit(caller, C, b"add", &[i as i32], NO_DEADLINE), OK);
    }
    assert_eq!(s.dump(C).queued, 3);
    s.cancel_waiters(1); // the middle caller dies
    assert_eq!(s.dump(C).queued, 2);
    assert!(!s.is_blocked(1));
    assert_eq!(s.arg(C, 0), 0); // head untouched — still caller 0's request
    assert_eq!(s.respond(C, 10), OK);
    assert_eq!(s.arg(C, 0), 2); // caller 2's request closed up to the head
    assert_eq!(s.respond(C, 30), OK);
    assert_eq!(s.dump(C).queued, 0);
    // …and each answer went to the caller that asked for it.
    let (st, r) = s.take_response(0);
    assert_eq!((st, r), (OK, 10));
    let (st, r) = s.take_response(2);
    assert_eq!((st, r), (OK, 30));
}

#[test]
fn queue_does_not_defeat_the_cycle_guard() {
    // A service holding queued requests from A and B that calls A back is the
    // A→B→A wedge: the guard still rejects it, because A is blocked on the
    // service and that edge is what the walk follows.
    const C: usize = 3;
    let mut s = IpcState::new();
    assert_eq!(s.submit(0, C, b"add", &[], NO_DEADLINE), OK); // A → C
    assert_eq!(s.submit(1, C, b"add", &[], NO_DEADLINE), OK); // B → C (queued)
    assert_eq!(s.submit(C, 0, b"sub", &[], NO_DEADLINE), ERR_CYCLE);
    assert_eq!(s.dump(C).queued, 2); // both original requests intact
}

#[test]
fn argc_overflow_rejected() {
    let mut s = IpcState::new();
    let args = [1i32; MAX_IPC_ARGS + 1];
    assert_eq!(s.submit(CALLER, CALLEE, b"add", &args, NO_DEADLINE), ERR_ARGC);
    assert!(!s.is_blocked(CALLER));
    // Exactly MAX_IPC_ARGS is fine.
    let args = [1i32; MAX_IPC_ARGS];
    assert_eq!(s.submit(CALLER, CALLEE, b"add", &args, NO_DEADLINE), OK);
}

#[test]
fn unknown_slot_rejected() {
    let mut s = IpcState::new();
    assert_eq!(s.submit(CALLER, 99, b"add", &[], NO_DEADLINE), ERR_NO_TASK);
    assert_eq!(s.submit(99, CALLEE, b"add", &[], NO_DEADLINE), ERR_NO_TASK);
}

#[test]
fn func_name_truncated_to_buffer() {
    let mut s = IpcState::new();
    let long = b"a_very_long_function_name_exceeding_the_buffer";
    assert!(long.len() > MAX_IPC_NAME);
    assert_eq!(s.submit(CALLER, CALLEE, long, &[], NO_DEADLINE), OK);
    let mut name = [0u8; MAX_IPC_NAME];
    assert_eq!(s.copy_func_name(CALLEE, &mut name), MAX_IPC_NAME as i32);
    assert_eq!(&name[..], &long[..MAX_IPC_NAME]);
}

// ── Callee-side edge cases ────────────────────────────────────────────────────

#[test]
fn respond_without_request_fails() {
    let mut s = IpcState::new();
    assert_eq!(s.respond(CALLEE, 0), -1);
    assert!(!s.is_blocked(CALLER)); // nothing was touched
}

#[test]
fn accessors_on_empty_mailbox_are_inert() {
    let mut s = IpcState::new();
    assert!(!s.recv_pending(CALLEE));
    assert_eq!(s.argc(CALLEE), 0);
    assert_eq!(s.arg(CALLEE, 0), 0);
    let mut name = [0u8; 8];
    assert_eq!(s.copy_func_name(CALLEE, &mut name), -1);
}

#[test]
fn copy_func_name_caps_at_dst() {
    let mut s = IpcState::new();
    s.submit(CALLER, CALLEE, b"multiply", &[], NO_DEADLINE);
    let mut small = [0u8; 4];
    assert_eq!(s.copy_func_name(CALLEE, &mut small), 4);
    assert_eq!(&small, b"mult");
}

// ── Deadlines ─────────────────────────────────────────────────────────────────

#[test]
fn deadline_expires_caller() {
    let mut s = IpcState::new();
    assert_eq!(s.submit(CALLER, CALLEE, b"add", &[], 1000), OK);
    s.expire(999);
    assert!(s.is_blocked(CALLER)); // not yet
    s.expire(1000);
    assert!(!s.is_blocked(CALLER)); // now >= deadline
    let (status, _) = s.take_response(CALLER);
    assert_eq!(status, ERR_TIMEOUT);
    assert_eq!(s.last_status(CALLER), ERR_TIMEOUT);
}

#[test]
fn no_deadline_never_expires() {
    let mut s = state_with_request(NO_DEADLINE);
    s.expire(u64::MAX);
    assert!(s.is_blocked(CALLER));
}

#[test]
fn late_respond_after_timeout_is_dropped() {
    let mut s = IpcState::new();
    s.submit(CALLER, CALLEE, b"add", &[], 100);
    assert!(s.recv_pending(CALLEE)); // the callee peeks the request…
    s.expire(100);                   // …then the caller times out and it is withdrawn.
    // The callee finally responds — nothing is left to answer, and the
    // caller's record (already unblocked, status=TIMEOUT) is not overwritten.
    assert_eq!(s.respond(CALLEE, 7), -1);
    assert!(!s.recv_pending(CALLEE));
    let (status, _) = s.take_response(CALLER);
    assert_eq!(status, ERR_TIMEOUT);
}

// ── Task death (engine::destroy → cancel_waiters) ─────────────────────────────

#[test]
fn dead_callee_unblocks_waiters() {
    let mut s = state_with_request(NO_DEADLINE);
    s.cancel_waiters(CALLEE);
    assert!(!s.is_blocked(CALLER));
    let (status, _) = s.take_response(CALLER);
    assert_eq!(status, ERR_DEAD);
    assert_eq!(s.last_status(CALLER), ERR_DEAD);
}

#[test]
fn dead_callee_clears_its_own_records() {
    let mut s = state_with_request(NO_DEADLINE);
    s.cancel_waiters(CALLEE);
    // Slot reused by a new task: no phantom request, no stale block.
    assert!(!s.recv_pending(CALLEE));
    assert!(!s.is_blocked(CALLEE));
    assert_eq!(s.argc(CALLEE), 0);
}

#[test]
fn dead_caller_sweeps_its_request_from_living_callee() {
    // Caller A (slot 0) requests from B (slot 1) and blocks.  A is killed:
    // B's mailbox must be swept so a late respond — or slot reuse — can't
    // corrupt A's new occupant.
    let mut s = state_with_request(NO_DEADLINE);
    s.cancel_waiters(CALLER); // A died
    assert!(!s.recv_pending(CALLEE)); // request swept from B
    // B responds to the swept request: no-op, and nothing touches slot 0.
    assert_eq!(s.respond(CALLEE, 99), -1);
    assert!(!s.is_blocked(CALLER));
}

#[test]
fn dead_caller_that_was_itself_blocked() {
    // Sprint 2: the A→B→A wedge is rejected at submit time (cycle guard),
    // so a caller that dies *while blocked* leaves only its own outgoing
    // request behind — cancel_waiters must sweep it from the living
    // callee's mailbox (slot reuse can't inherit it) and clear the dead
    // slot's own records.
    let mut s = IpcState::new();
    s.submit(CALLER, CALLEE, b"add", &[2], NO_DEADLINE); // A → B; A blocks.
    assert!(s.is_blocked(CALLER) && s.recv_pending(CALLEE));
    // B calling A back is the wedge — now rejected, not wedged.
    assert_eq!(s.submit(CALLEE, CALLER, b"sub", &[1], NO_DEADLINE), ERR_CYCLE);

    s.cancel_waiters(CALLER); // A killed while blocked on B
    // Nobody was waiting on A (a blocked slot can't gain waiters — the
    // cycle guard rejects the only shape that could), so B keeps running.
    assert!(!s.is_blocked(CALLER));           // dead slot's record cleared
    assert!(!s.recv_pending(CALLEE));         // A's request swept from B
    assert!(!s.is_blocked(CALLEE));           // B still runnable…
    assert_eq!(s.last_status(CALLEE), ERR_CYCLE); // …its status untouched
}

// ── Status bookkeeping ────────────────────────────────────────────────────────

#[test]
fn note_error_records_fast_path_failures() {
    let mut s = IpcState::new();
    assert_eq!(s.note_error(CALLER, ERR_NO_TASK), ERR_NO_TASK);
    assert_eq!(s.last_status(CALLER), ERR_NO_TASK);
    // A later successful call resets the recorded status.
    s.submit(CALLER, CALLEE, b"add", &[], NO_DEADLINE);
    s.respond(CALLEE, 1);
    let (status, _) = s.take_response(CALLER);
    assert_eq!(status, OK);
}

#[test]
fn take_response_is_idempotent_after_unblock() {
    let mut s = state_with_request(NO_DEADLINE);
    respond_peeked(&mut s, CALLEE, 5);
    let (st1, r1) = s.take_response(CALLER);
    let (st2, r2) = s.take_response(CALLER); // engine takes exactly once,
    assert_eq!((st1, r1), (st2, r2));        // but repeated reads are safe.
    assert_eq!((st1, r1), (OK, 5));
}

// ── Cycle detection (IPC epic, Sprint 2) ─────────────────────────────────────

#[test]
fn reverse_call_cycle_rejected() {
    // Slot 0 is blocked waiting on slot 1; slot 1 now calls slot 0 →
    // A→B→A deadlock (with NO_DEADLINE nobody can ever respond).  The
    // reverse call is rejected with -9; nothing blocks, the original wait
    // is untouched.
    let mut s = state_with_request(NO_DEADLINE);
    assert_eq!(s.submit(CALLEE, CALLER, b"add", &[1, 2], NO_DEADLINE), ERR_CYCLE);
    assert!(!s.is_blocked(CALLEE));            // caller keeps running
    assert_eq!(s.last_status(CALLEE), ERR_CYCLE);
    assert!(s.is_blocked(CALLER));             // original wait intact
    assert!(s.recv_pending(CALLEE));           // original request intact
}

#[test]
fn cycle_probe_follows_blocked_chain() {
    let mut s = IpcState::new();
    assert_eq!(s.blocked_on(CALLER), None);
    assert!(!s.would_cycle(CALLEE, CALLER));   // nobody blocked → no cycle
    assert_eq!(s.submit(CALLER, CALLEE, b"add", &[], NO_DEADLINE), OK);
    assert_eq!(s.blocked_on(CALLER), Some(CALLEE));
    assert!(s.would_cycle(CALLEE, CALLER));    // the reverse direction closes A→B→A
    assert!(!s.would_cycle(9, 9));             // out-of-range probe is inert
    respond_peeked(&mut s, CALLEE, 0);
    assert_eq!(s.blocked_on(CALLER), None);
    assert!(!s.would_cycle(CALLEE, CALLER));   // chain cleared → free again
}

// ── `ipc dump` snapshot (IPC epic, Sprint 2) ──────────────────────────────────

#[test]
fn dump_reflects_mailbox_and_blocked_records() {
    let mut s = state_with_request(1234);

    let d = s.dump(CALLEE);                    // callee slot: the mailbox view
    assert!(d.req_valid && d.caller_slot == CALLER && d.argc == 2);
    assert_eq!(&d.func_name[..3], b"add");
    assert_eq!(&d.args[..2], &[3, 4]);
    assert!(!d.blocked);
    assert_eq!(d.status, OK);

    let c = s.dump(CALLER);                    // caller slot: the blocked view
    assert!(!c.req_valid);                     // caller's own mailbox is idle
    assert!(c.blocked && c.callee_slot == CALLEE && c.deadline == 1234);

    respond_peeked(&mut s, CALLEE, 7);
    let d2 = s.dump(CALLEE);
    assert!(!d2.req_valid);                    // mailbox cleared by respond
    assert_eq!(d2.status, OK);

    // Withdrawal (E7 Sprint 2): the timeout empties the callee's queue, and
    // the caller's record shows the timeout.
    let mut s2 = state_with_request(10);
    s2.expire(20);
    let d3 = s2.dump(CALLEE);
    assert!(!d3.req_valid && d3.queued == 0);
    let c3 = s2.dump(CALLER);
    assert!(!c3.blocked && c3.status == ERR_TIMEOUT);
}

#[test]
fn dump_out_of_range_is_empty() {
    let d = IpcState::new().dump(9);
    assert!(!d.req_valid && !d.blocked);
    assert_eq!(d.status, OK);
    assert_eq!(d.caller_slot, usize::MAX);
    assert_eq!(d.deadline, NO_DEADLINE);
}

// ── Kernel wrappers compile on the host too ───────────────────────────────────
// (smoke: the #[path]-included module's kernel-facing API exists; the
// global STATE is untouched by these tests.)

#[test]
fn kernel_wrappers_are_present() {
    assert_eq!(ipc::is_blocked(0), false);
    assert_eq!(ipc::last_status(0), OK);
    assert_eq!(ipc::argc(1), 0);
    assert_eq!(ipc::arg(1, 0), 0);
    assert_eq!(ipc::recv_pending(1), false);
    let mut buf = [0u8; 4];
    assert_eq!(ipc::copy_func_name(1, &mut buf), -1);
    assert_eq!(ipc::respond(1, 0), -1);
    ipc::pump(0); // no-op on empty state
    ipc::cancel_waiters_for(0); // no-op on empty state
    assert_eq!(ipc::submit(9, 9, b"x", &[], 0), ERR_NO_TASK);
    ipc::note_error(0, OK);
    assert!(!ipc::would_cycle(0, 1));          // empty state: no cycle
    let dd = ipc::dump(0);                     // empty state: empty dump
    assert!(!dd.req_valid && !dd.blocked && dd.status == OK);
}