(module
  ;; ── IPC cycle-guard fixture (E7 item 7.7) ───────────────────────────────────
  ;; Exercises the A→B→A deadlock guard **end to end**, which until now had only
  ;; host-side unit tests (`IpcState::would_cycle`).
  ;;
  ;;   task-run ipc_cli 4      → A: blocks calling this task's `ping`
  ;;   task-run ipc_cycle.wasm → B: this fixture
  ;;
  ;; B waits for A's request, then calls *back* into A while A is still blocked
  ;; on it.  Blocking there would deadlock both sides — nobody can respond, and
  ;; with no deadline neither can a timeout — so the kernel rejects it at block
  ;; time with **-9** instead.  B reports the code, then responds so A unblocks
  ;; and both tasks exit cleanly.
  ;;
  ;; Why B calls `main` and not some purpose-built name: `ipc.call` validates
  ;; the callee's export **before** it reaches `ipc::submit`, where the cycle
  ;; guard lives (`kernel/src/wasm/engine.rs`).  A name `ipc_cli` does not
  ;; export would fail -8 and never get as far as -9, so the test would silently
  ;; assert the wrong thing.  `main` is the one export `ipc_cli` has.  Nothing is
  ;; ever dispatched — the call is rejected at submit.
  ;;
  ;; Plan: docs/E7_IPC_Enhancements_Agile_plan.md item 7.7

  (import "env" "print"     (func $print     (param i32 i32)))
  (import "env" "print_int" (func $print_int (param i32)))
  (import "env" "sleep_ms"  (func $sleep_ms  (param i32)))
  (import "ipc" "recv"    (func $ipc_recv    (result i32)))
  (import "ipc" "status"  (func $ipc_status  (result i32)))
  (import "ipc" "respond" (func $ipc_respond (param i64) (result i32)))
  (import "ipc" "call"    (func $ipc_call    (param i32 i32 i32 i32 i32 i32 i32) (result i64)))

  (memory 1)

  ;; Memory layout:
  ;;    0..12  "ipc_cli.wasm"   the task we call back into
  ;;   16..20  "main"           its only export (see the note above)
  ;;   48..80  argument slots (unused; argc is 0)
  ;;  128..    NUL-terminated output labels, 32-byte spacing
  (data (i32.const 0)   "ipc_cli.wasm")
  (data (i32.const 16)  "main")
  (data (i32.const 128) "IPC_CYCLE callback = \00")
  (data (i32.const 160) "IPC_CYCLE PASS\00")
  (data (i32.const 192) "IPC_CYCLE FAIL\00")
  ;; Distinct from FAIL on purpose: "the caller never started" must not read the
  ;; same as "the guard returned the wrong code".
  (data (i32.const 224) "IPC_CYCLE NO_REQUEST\00")

  ;; ── Output helpers (same shape as ipc_cli.wat) ──────────────────────────────

  (func $puts (param $p i32)
    (local $start i32)
    (local $q i32)
    (local.set $start (local.get $p))
    (local.set $q (local.get $p))
    (block $done
      (loop $scan
        (br_if $done (i32.eqz (i32.load8_u (local.get $q))))
        (local.set $q (i32.add (local.get $q) (i32.const 1)))
        (br $scan)))
    (call $print (local.get $start)
                 (i32.sub (local.get $q) (local.get $start))))

  (func $report (param $label i32) (param $result i64)
    (call $puts (local.get $label))
    (call $print_int (i32.wrap_i64 (local.get $result))))

  ;; ── The export A calls ──────────────────────────────────────────────────────
  ;; A blocks waiting for this task's *respond*, not for this function to
  ;; return, so the body is irrelevant — it exists only so A's call resolves
  ;; instead of failing -8 before it ever blocks.
  (func (export "ping") (result i64)
    (i64.const 0))

  ;; ── Entry ───────────────────────────────────────────────────────────────────
  (func (export "main")
    (local $tries i32)
    (local $got i32)
    (local $st i32)

    ;; Wait for A's request.  Bounded and sleeping so a missing A cannot leave
    ;; this task spinning at full rate against the preemption watchdog.
    ;;
    ;; The flag is load-bearing.  An earlier version did `(br $got_request)` out
    ;; of an inner block and put the NO_REQUEST print immediately after it — but
    ;; a `br` to that block *lands* on the following instruction, so the success
    ;; path fell straight into the failure print and every run reported
    ;; NO_REQUEST.  One block plus a tested flag is the shape that cannot be got
    ;; wrong.
    (block $poll_done
      (loop $poll
        (if (call $ipc_recv)
          (then
            (local.set $got (i32.const 1))
            (br $poll_done)))
        (local.set $tries (i32.add (local.get $tries) (i32.const 1)))
        ;; 3000 × 10 ms = 30 s.  Deliberately generous: the caller is started by
        ;; a separate shell command, so the gap between the two is human (or
        ;; harness) latency, not something this fixture controls.
        (if (i32.gt_s (local.get $tries) (i32.const 3000))
          (then (br $poll_done)))
        (call $sleep_ms (i32.const 10))
        (br $poll)))

    ;; No request arrived — the fixture was run without `ipc_cli 4`.
    (if (i32.eqz (local.get $got))
      (then
        (call $puts (i32.const 224))
        (return)))

    ;; ── A is blocked on us right now: this call must be rejected -9 ───────────
    (call $ipc_call
      (i32.const 0)  (i32.const 12)     ;; callee: "ipc_cli.wasm"
      (i32.const 16) (i32.const 4)      ;; function: "main"
      (i32.const 48) (i32.const 0)      ;; no arguments
      (i32.const 1000))
    (drop)                              ;; the return value is fabricated on error
    ;; `ipc.status` is the real code — the documented way to tell an error from
    ;; a legitimately-negative result.
    (local.set $st (call $ipc_status))
    (call $report (i32.const 128) (i64.extend_i32_s (local.get $st)))
    (if (i32.eq (local.get $st) (i32.const -9))
      (then (call $puts (i32.const 160)))   ;; PASS
      (else (call $puts (i32.const 192))))  ;; FAIL

    ;; Release A so it is not left blocked until its own 5 s deadline.
    (drop (call $ipc_respond (i64.const 0))))
)