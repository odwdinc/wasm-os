(module
  ;; ── IPC service demo (IPC epic, Sprint 1) ─────────────────────────────────
  ;; A "math service" task: exports add/sub/mul/fib; the main loop polls the
  ;; kernel IPC mailbox (ipc.recv), copies the requested function name into
  ;; scratch, dispatches via a normal wasm call, and completes the request
  ;; with ipc.respond — unblocking the caller.
  ;;
  ;;   task-run ipc_srv      → serve forever (kill with `kill <id>`)
  ;;   task-run ipc_srv 1    → in-module selftest (golden dispatch vectors)
  ;;   task-run ipc_srv 2    → hang mode: polls nothing, responds to nothing
  ;;                           (timeout demo for ipc_cli; see plan § Sprint 2)
  ;;
  ;; Plan: docs/IPC_Agile_plan.md

  (import "env" "print"     (func $print (param i32 i32)))
  (import "env" "print_int" (func $print_int (param i32)))
  (import "env" "yield"     (func $yield))
  (import "ipc" "recv"      (func $ipc_recv      (result i32)))
  (import "ipc" "argc"      (func $ipc_argc      (result i32)))
  (import "ipc" "arg"       (func $ipc_arg       (param i32) (result i32)))
  (import "ipc" "func_name" (func $ipc_func_name (param i32 i32) (result i32)))
  (import "ipc" "respond"   (func $ipc_respond   (param i64) (result i32)))
  (import "ipc" "caller"    (func $ipc_caller    (result i32)))

  (memory 1)

  ;; Memory layout:
  ;;   0..31  scratch — zero-padded copy of the requested function name
  ;;   64..   NUL-terminated output strings
  (data (i32.const 64)  "IPC_SRV selftest PASS\00")
  (data (i32.const 96)  "IPC_SRV selftest FAIL\00")
  (data (i32.const 128) "IPC_SRV serving slot \00")

  ;; ── Output helper: print the NUL-terminated string at $p ──────────────────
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

  ;; ── Service functions ──────────────────────────────────────────────────────
  ;; Exported because the kernel validates ipc.call names against the
  ;; callee's export table before delivering a request.

  (func $add (export "add") (param $a i32) (param $b i32) (result i32)
    (local.get $a)
    (local.get $b)
    i32.add)

  (func $sub (export "sub") (param $a i32) (param $b i32) (result i32)
    (local.get $a)
    (local.get $b)
    i32.sub)

  (func $mul (export "mul") (param $a i32) (param $b i32) (result i32)
    (local.get $a)
    (local.get $b)
    i32.mul)

  (func $fib (export "fib") (param $n i32) (result i32)
    (local $a i32)
    (local $b i32)
    (if (i32.lt_s (local.get $n) (i32.const 2))
      (then (return (local.get $n))))
    (local.set $a (call $fib (i32.sub (local.get $n) (i32.const 1))))
    (local.set $b (call $fib (i32.sub (local.get $n) (i32.const 2))))
    (local.get $a)
    (local.get $b)
    i32.add)

  ;; ── Name dispatch ──────────────────────────────────────────────────────────
  ;; The requested name sits in scratch (offset 0, zero-padded by
  ;; $zero_scratch before $ipc_func_name copies into it).  Compare the first
  ;; four bytes as a little-endian i32 — identity is the NAME, not an export
  ;; index, so this can't break when the module layout changes.
  ;;   "add\0" = 0x00646461   "sub\0" = 0x00627573
  ;;   "mul\0" = 0x006C756D   "fib\0" = 0x00626966
  ;; Returns the computed result sign-extended to i64, or -1 if unknown.
  ;; Args come from the mailbox: arg(0), arg(1) (0 when absent).
  (func $dispatch (result i64)
    (if (i32.eq (i32.load (i32.const 0)) (i32.const 0x00646461)) ;; "add"
      (then (return (i64.extend_i32_s
                      (call $add (call $ipc_arg (i32.const 0))
                                 (call $ipc_arg (i32.const 1)))))))
    (if (i32.eq (i32.load (i32.const 0)) (i32.const 0x00627573)) ;; "sub"
      (then (return (i64.extend_i32_s
                      (call $sub (call $ipc_arg (i32.const 0))
                                 (call $ipc_arg (i32.const 1)))))))
    (if (i32.eq (i32.load (i32.const 0)) (i32.const 0x006C756D)) ;; "mul"
      (then (return (i64.extend_i32_s
                      (call $mul (call $ipc_arg (i32.const 0))
                                 (call $ipc_arg (i32.const 1)))))))
    (if (i32.eq (i32.load (i32.const 0)) (i32.const 0x00626966)) ;; "fib"
      (then (return (i64.extend_i32_s
                      (call $fib (call $ipc_arg (i32.const 0)))))))
    ;; Unknown name (defensive — the kernel already rejected non-exports):
    ;; answer -1 so the caller is never left blocked on this request.
    (i64.const -1))

  ;; ── Request handling ───────────────────────────────────────────────────────

  ;; Zero the 32-byte scratch so a shorter name can't inherit bytes from a
  ;; previous, longer one.
  (func $zero_scratch
    (local $i i32)
    (block $done
      (loop $z
        (br_if $done (i32.ge_s (local.get $i) (i32.const 32)))
        (i32.store8 (local.get $i) (i32.const 0))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $z))))

  ;; Serve exactly one pending request: copy the name, dispatch, respond.
  ;; `ipc.caller` (E7 Sprint 3) is how a service tells *who* asked — the
  ;; window server's `win.create` needs exactly that — so the demo service
  ;; announces the caller slot rather than leaving the host fn unexercised.
  (func $serve_request
    (call $zero_scratch)
    (drop (call $ipc_func_name (i32.const 0) (i32.const 32)))
    (call $puts (i32.const 128))
    (call $print_int (call $ipc_caller))
    (drop (call $ipc_respond (call $dispatch))))

  ;; ── Selftest (golden vectors, repo convention) ─────────────────────────────
  (func $fail
    (call $puts (i32.const 96)))

  (func $selftest
    ;; Service vectors.
    (if (i32.ne (call $add (i32.const 3) (i32.const 4)) (i32.const 7))
      (then (call $fail) (return)))
    (if (i32.ne (call $sub (i32.const 9) (i32.const 4)) (i32.const 5))
      (then (call $fail) (return)))
    (if (i32.ne (call $mul (i32.const 6) (i32.const 7)) (i32.const 42))
      (then (call $fail) (return)))
    (if (i32.ne (call $fib (i32.const 0)) (i32.const 0))
      (then (call $fail) (return)))
    (if (i32.ne (call $fib (i32.const 1)) (i32.const 1))
      (then (call $fail) (return)))
    (if (i32.ne (call $fib (i32.const 10)) (i32.const 55))
      (then (call $fail) (return)))
    (if (i32.ne (call $fib (i32.const 20)) (i32.const 6765))
      (then (call $fail) (return)))
    ;; Dispatch recognition: "add" in scratch must be recognized (returns
    ;; add(0,0) = 0 from the empty mailbox, NOT -1 = unknown), and an empty
    ;; scratch must fall through to -1.
    (i32.store8 (i32.const 0) (i32.const 97))   ;; 'a'
    (i32.store8 (i32.const 1) (i32.const 100))  ;; 'd'
    (i32.store8 (i32.const 2) (i32.const 100))  ;; 'd'
    (if (i64.ne (call $dispatch) (i64.const 0))
      (then (call $fail) (return)))
    (call $zero_scratch)
    (if (i64.ne (call $dispatch) (i64.const -1))
      (then (call $fail) (return)))
    (call $puts (i32.const 64)))

  ;; ── Entry ──────────────────────────────────────────────────────────────────
  (func (export "main") (param $mode i32)
    (if (i32.eq (local.get $mode) (i32.const 1))
      (then
        (call $selftest)
        (return)))
    (if (i32.eq (local.get $mode) (i32.const 2))
      (then
        ;; Hang mode (timeout demo): never poll, never respond.
        (loop $hang
          (call $yield)
          (br $hang))))
    ;; Serve mode: poll → dispatch → respond, yielding between polls.
    (loop $serve
      (if (call $ipc_recv)
        (then (call $serve_request)))
      (call $yield)
      (br $serve)))
)