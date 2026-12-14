(module
  ;; ── IPC client demo (IPC epic, Sprint 1) ───────────────────────────────────
  ;; Calls exported functions of the `ipc_srv.wasm` math service through
  ;; ipc.call and prints the results.
  ;;
  ;;   task-run ipc_cli      → happy path: add(3,4)=7 sub(9,4)=5 mul(6,7)=42
  ;;                           fib(10)=55 fib(20)=6765   (needs `ipc_srv` running)
  ;;   task-run ipc_cli 1    → error paths: unknown callee (-1), self-call
  ;;                           (-2), argc overflow (-7), bad pointer (-6)
  ;;   task-run ipc_cli 2    → timeout demo (-3): needs `ipc_srv 2` (hang mode)
  ;;   task-run ipc_cli 3    → cancellation demo: timeout, then resubmit.  The
  ;;                           timed-out request is **withdrawn** from the
  ;;                           callee's queue (E7 Sprint 2), so the resubmit is
  ;;                           accepted instead of rejected -5 busy.
  ;;                           Needs `ipc_srv 2`.
  ;;   task-run ipc_cli 4    → cycle guard (-9): calls `ipc_cycle.wasm`, which
  ;;                           calls back into *this* task while it is blocked.
  ;;                           Needs `ipc_cycle`.  See E7 item 7.7.
  ;;
  ;; Plan: docs/IPC_Agile_plan.md

  (import "env" "print"     (func $print (param i32 i32)))
  (import "env" "print_int" (func $print_int (param i32)))
  (import "env" "sleep_ms"  (func $sleep_ms (param i32)))
  (import "ipc" "call"   (func $ipc_call   (param i32 i32 i32 i32 i32 i32 i32) (result i64)))
  (import "ipc" "status" (func $ipc_status (result i32)))

  (memory 1)

  ;; Memory layout:
  ;;    0..12  "ipc_srv.wasm"       (callee name — the task name the shell
  ;;                                  spawns, filename included)
  ;;   16..19  "add"     20..23 "sub"     24..27 "mul"     28..31 "fib"
  ;;   32..64  argument slots (i32 × 8), written at call time
  ;;   64..81  "no_such_task.wasm"  (unknown-callee demo)
  ;;   96..108 "ipc_cli.wasm"       (self-call demo)
  ;;  128..    NUL-terminated output labels, 32-byte spacing
  (data (i32.const 0)   "ipc_srv.wasm")
  (data (i32.const 16)  "add")
  (data (i32.const 20)  "sub")
  (data (i32.const 24)  "mul")
  (data (i32.const 28)  "fib")
  (data (i32.const 64)  "no_such_task.wasm")
  (data (i32.const 96)  "ipc_cli.wasm")
  (data (i32.const 128) "IPC_CLI add = \00")
  (data (i32.const 160) "IPC_CLI sub = \00")
  (data (i32.const 192) "IPC_CLI mul = \00")
  (data (i32.const 224) "IPC_CLI fib(10) = \00")
  (data (i32.const 256) "IPC_CLI fib(20) = \00")
  (data (i32.const 288) "IPC_CLI OK\00")
  (data (i32.const 320) "IPC_CLI unknown = \00")
  (data (i32.const 352) "IPC_CLI self = \00")
  (data (i32.const 384) "IPC_CLI argc = \00")
  (data (i32.const 416) "IPC_CLI badptr = \00")
  (data (i32.const 448) "IPC_CLI ERRORS OK\00")
  (data (i32.const 480) "IPC_CLI timeout = \00")
  (data (i32.const 512) "IPC_CLI status = \00")
  (data (i32.const 544) "IPC_CLI TIMEOUT OK\00")
  (data (i32.const 576) "IPC_CLI retry = \00")
  (data (i32.const 608) "IPC_CLI RETRY OK\00")
  ;; Mode 4 (cycle guard, E7 item 7.7) — kept clear of the mode 2/3 labels above.
  (data (i32.const 704) "ipc_cycle.wasm")
  (data (i32.const 736) "ping")
  (data (i32.const 768) "IPC_CLI cycle = \00")
  (data (i32.const 800) "IPC_CLI CYCLE OK\00")

  ;; ── Output helpers ─────────────────────────────────────────────────────────

  ;; Print the NUL-terminated string at $p.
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

  ;; Print "label" then the i64 result as a decimal (print_int appends \n).
  (func $report (param $label i32) (param $result i64)
    (call $puts (local.get $label))
    (call $print_int (i32.wrap_i64 (local.get $result))))

  ;; ── Call helpers ───────────────────────────────────────────────────────────

  ;; Call service $fn_ptr (3-byte name) on ipc_srv.wasm with args (a, b)
  ;; written to slots 0/1; $argc selects how many the kernel copies;
  ;; $timeout_ms is the ipc.call deadline (≤ 0 = block forever).
  (func $call_fn (param $fn_ptr i32) (param $argc i32)
                 (param $a i32) (param $b i32) (param $timeout i32) (result i64)
    (i32.store (i32.const 32) (local.get $a))
    (i32.store (i32.const 36) (local.get $b))
    (call $ipc_call
      (i32.const 0)   (i32.const 12)       ;; callee: "ipc_srv.wasm"
      (local.get $fn_ptr) (i32.const 3)    ;; function name
      (i32.const 32)  (local.get $argc)    ;; args
      (local.get $timeout)))

  ;; ── Demo modes ─────────────────────────────────────────────────────────────

  ;; Happy path: five round trips through the live service.
  (func $demo_happy
    (call $report (i32.const 128) (call $call_fn (i32.const 16) (i32.const 2) (i32.const 3)  (i32.const 4)  (i32.const 1000)))
    (call $report (i32.const 160) (call $call_fn (i32.const 20) (i32.const 2) (i32.const 9)  (i32.const 4)  (i32.const 1000)))
    (call $report (i32.const 192) (call $call_fn (i32.const 24) (i32.const 2) (i32.const 6)  (i32.const 7)  (i32.const 1000)))
    (call $report (i32.const 224) (call $call_fn (i32.const 28) (i32.const 1) (i32.const 10) (i32.const 0)  (i32.const 1000)))
    (call $report (i32.const 256) (call $call_fn (i32.const 28) (i32.const 1) (i32.const 20) (i32.const 0)  (i32.const 1000)))
    (call $puts (i32.const 288)))

  ;; Error paths that need no cooperation from a server:
  ;; unknown callee (-1), self-call (-2), argc > 8 (-7), callee ptr < 0 (-6).
  (func $demo_errors
    (call $report (i32.const 320)
      (call $ipc_call (i32.const 64)  (i32.const 17) (i32.const 16) (i32.const 3)
                      (i32.const 32)  (i32.const 2)  (i32.const 100)))
    (call $report (i32.const 352)
      (call $ipc_call (i32.const 96)  (i32.const 12) (i32.const 16) (i32.const 3)
                      (i32.const 32)  (i32.const 2)  (i32.const 100)))
    (call $report (i32.const 384)
      (call $ipc_call (i32.const 0)   (i32.const 12) (i32.const 16) (i32.const 3)
                      (i32.const 32)  (i32.const 9)  (i32.const 100)))
    (call $report (i32.const 416)
      (call $ipc_call (i32.const -1)  (i32.const 3)  (i32.const 16) (i32.const 3)
                      (i32.const 32)  (i32.const 2)  (i32.const 100)))
    (call $puts (i32.const 448)))

  ;; Timeout path: needs `ipc_srv 2` (hang mode — never responds).
  ;; The 5 s deadline expires → -3; ipc.status() mirrors it.  (Killing the
  ;; hang server mid-call instead demonstrates the death path: -4.)
  ;; NOTE: the stale request stays in the hang-mode mailbox until it dies
  ;; (documented Sprint 0 behavior), so a repeat demo hits -5 busy.
  (func $demo_timeout
    (call $report (i32.const 480)
      (call $call_fn (i32.const 16) (i32.const 2) (i32.const 3) (i32.const 4) (i32.const 5000)))
    (call $report (i32.const 512)
      (i64.extend_i32_s (call $ipc_status)))
    (call $puts (i32.const 544)))

  ;; Cancellation path: needs `ipc_srv 2` (hang mode).  Call #1 times out (-3)
  ;; and — since E7 Sprint 2 — its request is **withdrawn** from the callee's
  ;; queue, so `ipc dump` during the 2 s sleep shows the mailbox *idle* rather
  ;; than a stale request.  The resubmit is then accepted (pre-queue it was
  ;; rejected -5 busy) and times out along with the server.
  (func $demo_retry
    (call $report (i32.const 480)
      (call $call_fn (i32.const 16) (i32.const 2) (i32.const 3) (i32.const 4) (i32.const 5000)))
    (call $sleep_ms (i32.const 2000))
    (call $report (i32.const 576)
      (call $call_fn (i32.const 16) (i32.const 2) (i32.const 3) (i32.const 4) (i32.const 1000)))
    (call $report (i32.const 512)
      (i64.extend_i32_s (call $ipc_status)))
    (call $puts (i32.const 608)))

  ;; Cycle-guard path (E7 item 7.7): call `ipc_cycle.wasm`, which calls **us**
  ;; back while this task is blocked waiting on it.  The kernel rejects that at
  ;; block time with -9 rather than deadlocking both sides, and `ipc_cycle` then
  ;; responds so this task unblocks and both exit cleanly.  Needs `ipc_cycle`.
  ;; The deadline is generous because the guard fires synchronously — it exists
  ;; only so a regression hangs nothing forever.
  (func $demo_cycle
    (local $r i64)
    (local $tries i32)
    ;; `ipc_cycle` may not be running yet: the two halves of this demo are
    ;; started by separate shell commands, so neither their order nor the gap
    ;; between them is ours to control (an earlier version raced and lost — the
    ;; callee's poll window expired before the caller even started).  Retry
    ;; while the kernel says "no such task" (-1); ~60 × 500 ms = 30 s of grace.
    ;; Any *other* status means the callee exists, so stop and report it.
    (block $done
      (loop $retry
        (local.set $r
          (call $ipc_call
            (i32.const 704) (i32.const 14)    ;; callee: "ipc_cycle.wasm"
            (i32.const 736) (i32.const 4)     ;; function: "ping"
            (i32.const 32)  (i32.const 0)     ;; no arguments
            (i32.const 5000)))
        (if (i32.ne (call $ipc_status) (i32.const -1))
          (then (br $done)))
        (local.set $tries (i32.add (local.get $tries) (i32.const 1)))
        (if (i32.gt_s (local.get $tries) (i32.const 60))
          (then (br $done)))
        (call $sleep_ms (i32.const 500))
        (br $retry)))
    (call $report (i32.const 768) (local.get $r))
    (call $puts (i32.const 800)))

  ;; ── Entry ──────────────────────────────────────────────────────────────────
  (func (export "main") (param $mode i32)
    (if (i32.eq (local.get $mode) (i32.const 1))
      (then
        (call $demo_errors)
        (return)))
    (if (i32.eq (local.get $mode) (i32.const 2))
      (then
        (call $demo_timeout)
        (return)))
    (if (i32.eq (local.get $mode) (i32.const 3))
      (then
        (call $demo_retry)
        (return)))
    (if (i32.eq (local.get $mode) (i32.const 4))
      (then
        (call $demo_cycle)
        (return)))
    (call $demo_happy))
)