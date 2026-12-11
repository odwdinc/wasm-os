(module
  ;; ── DE-epic Sprint 0 probe (docs/DE_Agile_plan.md) ─────────────────────────
  ;; Exercises every new host function from a live task and self-checks the
  ;; results, printing `DE_PROBE PASS` / `DE_PROBE FAIL` on serial:
  ;;
  ;;   de_probe   (shell command → task-run de_probe.wasm)
  ;;
  ;;   1. fs_list        — enumerate the disk, count *.wasm entries
  ;;   2. task_self      — the probe's own pool handle
  ;;   3. task_spawn     — error matrix (-1 not found, -4 bad argc)
  ;;   4. task_spawn     — two hellos (one with console capture), handles
  ;;   5. task_list      — 3 live tasks, then kill one → 2
  ;;   6. console_read   — drain the captured "Hello from WASM!\n" (17 bytes)
  ;;   7. task death     — list drops to 1; input_push to the dead handle → -1
  ;;   8. input_*        — focus self, push a mouse event, pop it back packed
  ;;   9. task_exit_code — the code `env.exit` handed the kernel (exitcode.wasm
  ;;                        exits 3), and -1 for a handle that never ran
  ;;
  ;; Every check bumps a failure counter; the final line is the verdict.

  (import "env" "print"        (func $print       (param i32 i32)))
  (import "env" "print_int"    (func $print_int   (param i32)))
  (import "env" "sleep_ms"     (func $sleep_ms    (param i32)))
  (import "env" "fs_list"      (func $fs_list     (param i32 i32) (result i32)))
  (import "env" "task_spawn"   (func $task_spawn  (param i32 i32 i32 i32 i32) (result i32)))
  (import "env" "task_kill"    (func $task_kill   (param i32) (result i32)))
  (import "env" "task_list"    (func $task_list   (param i32 i32) (result i32)))
  (import "env" "task_self"    (func $task_self   (result i32)))
  (import "env" "task_exit_code" (func $task_exit_code (param i32) (result i32)))
  (import "env" "console_read" (func $console_read (param i32 i32 i32 i32) (result i32)))
  (import "env" "input_next"   (func $input_next  (result i64)))
  (import "env" "input_focus"  (func $input_focus (param i32) (result i32)))
  (import "env" "input_push"   (func $input_push  (param i32 i32 i32 i32) (result i32)))

  (memory 1)

  (global $fails (mut i32) (i32.const 0))

  ;; ── Memory layout ───────────────────────────────────────────────────────────
  ;;    0..5120   fs_list scratch   (128 entries × 40 bytes)
  ;;  5120..5376  console_read scratch (256 bytes)
  ;;  5376..6144  task_list scratch (16 entries × 48 bytes)
  ;;  6144        "hello.wasm"       (NUL-terminated)
  ;;  6160        "nope.wasm"        (NUL-terminated)
  ;;  6176..6208  argc scratch       (8 × i32)
  ;;  6224        "exitcode.wasm"    (NUL-terminated)
  ;;  6400+       NUL-terminated output labels

  (data (i32.const 6144) "hello.wasm\00")
  (data (i32.const 6160) "nope.wasm\00")
  (data (i32.const 6224) "exitcode.wasm\00")

  (data (i32.const 6400) "DE_PROBE fs_list = \00")       ;; 19
  (data (i32.const 6432) "DE_PROBE wasm_apps = \00")     ;; 23
  (data (i32.const 6464) "DE_PROBE self = \00")          ;; 17
  (data (i32.const 6496) "DE_PROBE notfound = \00")      ;; 23
  (data (i32.const 6528) "DE_PROBE badargc = \00")       ;; 22
  (data (i32.const 6560) "DE_PROBE h1 = \00")            ;; 15
  (data (i32.const 6592) "DE_PROBE h2 = \00")            ;; 15
  (data (i32.const 6624) "DE_PROBE list3 = \00")         ;; 18
  (data (i32.const 6656) "DE_PROBE kill = \00")          ;; 17
  (data (i32.const 6688) "DE_PROBE list2 = \00")         ;; 18
  (data (i32.const 6720) "DE_PROBE captured = \00")      ;; 21
  (data (i32.const 6752) "DE_PROBE list1 = \00")         ;; 18
  (data (i32.const 6784) "DE_PROBE pushdead = \00")      ;; 23
  (data (i32.const 6816) "DE_PROBE focus = \00")         ;; 18
  (data (i32.const 6848) "DE_PROBE push = \00")          ;; 17
  (data (i32.const 6880) "DE_PROBE ev_lo = \00")         ;; 18
  (data (i32.const 6912) "DE_PROBE ev_hi = \00")         ;; 18
  (data (i32.const 6944) "DE_PROBE exitcode = \00")      ;; 21
  (data (i32.const 6976) "DE_PROBE exit_unknown = \00")  ;; 27
  (data (i32.const 7008) "DE_PROBE PASS\00")             ;; 13
  (data (i32.const 7040) "DE_PROBE FAIL\00")             ;; 13
  (data (i32.const 7072) "DE_PROBE fails = \00")         ;; 19

  ;; ── Helpers ─────────────────────────────────────────────────────────────────

  ;; Length of the NUL-terminated string at $p.
  (func $zlen (param $p i32) (result i32) (local $n i32)
    (block $done
      (loop $l
        (if (i32.eqz (i32.load8_u (i32.add (local.get $p) (local.get $n))))
          (then (br $done)))
        (local.set $n (i32.add (local.get $n) (i32.const 1)))
        (br $l)))
    (local.get $n))

  ;; Print the NUL-terminated label, then $val as decimal + newline.
  (func $emit (param $label i32) (param $val i32)
    (call $print (local.get $label) (call $zlen (local.get $label)))
    (call $print_int (local.get $val)))

  ;; Bump the failure counter (every check calls this on mismatch).
  (func $bump
    (global.set $fails (i32.add (global.get $fails) (i32.const 1))))

  (func $check (param $got i32) (param $want i32)
    (if (i32.ne (local.get $got) (local.get $want)) (then (call $bump))))

  (func $check_ge (param $got i32) (param $min i32)
    (if (i32.lt_s (local.get $got) (local.get $min)) (then (call $bump))))

  ;; ── Main ────────────────────────────────────────────────────────────────────

  (func (export "main")
    (local $n i32)        ;; fs_list entry count
    (local $i i32)        ;; loop index
    (local $wasm i32)     ;; *.wasm entry count
    (local $self i32)     ;; own handle
    (local $e i32)        ;; error-path results
    (local $h1 i32)       ;; spawned handles
    (local $h2 i32)
    (local $m i32)        ;; task_list counts
    (local $c i32)        ;; captured bytes
    (local $f i32)        ;; input_focus result
    (local $p i32)        ;; input_push result
    (local $ev i64)       ;; packed input event
    (local $tries i32)

    ;; ── 1. fs_list: enumerate the disk ────────────────────────────────────────
    (local.set $n (call $fs_list (i32.const 0) (i32.const 128)))
    (call $emit (i32.const 6400) (local.get $n))
    (call $check_ge (local.get $n) (i32.const 5))
    ;; Count entries with the is_wasm flag (bit 1 of the flags word at +36).
    (local.set $wasm (i32.const 0))
    (block $done_w
      (loop $lw
        (br_if $done_w (i32.ge_u (local.get $i) (local.get $n)))
        (if (i32.ne
              (i32.and
                (i32.load (i32.add (i32.mul (local.get $i) (i32.const 40)) (i32.const 36)))
                (i32.const 2))
              (i32.const 0))
          (then (local.set $wasm (i32.add (local.get $wasm) (i32.const 1)))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $lw)))
    (call $emit (i32.const 6432) (local.get $wasm))
    ;; hello/fib/greet/arith/primes/wm alone guarantee ≥ 5 apps.
    (call $check_ge (local.get $wasm) (i32.const 5))

    ;; ── 2. task_self ──────────────────────────────────────────────────────────
    (local.set $self (call $task_self))
    (call $emit (i32.const 6464) (local.get $self))
    (call $check_ge (local.get $self) (i32.const 0))

    ;; ── 3. task_spawn error matrix ────────────────────────────────────────────
    ;; Unknown file → -1.
    (local.set $e (call $task_spawn (i32.const 6160) (i32.const 9)
                                    (i32.const 0) (i32.const 0) (i32.const 0)))
    (call $emit (i32.const 6496) (local.get $e))
    (call $check (local.get $e) (i32.const -1))
    ;; argc = 9 (> 8) → -4.
    (local.set $e (call $task_spawn (i32.const 6144) (i32.const 10)
                                    (i32.const 6176) (i32.const 9) (i32.const 0)))
    (call $emit (i32.const 6528) (local.get $e))
    (call $check (local.get $e) (i32.const -4))

    ;; ── 4. spawn two hellos (h1 with console capture) ─────────────────────────
    (local.set $h1 (call $task_spawn (i32.const 6144) (i32.const 10)
                                     (i32.const 0) (i32.const 0) (i32.const 1)))
    (call $emit (i32.const 6560) (local.get $h1))
    (call $check_ge (local.get $h1) (i32.const 0))
    (local.set $h2 (call $task_spawn (i32.const 6144) (i32.const 10)
                                     (i32.const 0) (i32.const 0) (i32.const 0)))
    (call $emit (i32.const 6592) (local.get $h2))
    (call $check_ge (local.get $h2) (i32.const 0))

    ;; ── 5. task_list: self + h1 + h2 = 3; kill h2 → 2 ─────────────────────────
    ;; No yield happened yet, so all three are queued (deterministic).
    (local.set $m (call $task_list (i32.const 5376) (i32.const 16)))
    (call $emit (i32.const 6624) (local.get $m))
    (call $check (local.get $m) (i32.const 3))
    (local.set $e (call $task_kill (local.get $h2)))
    (call $emit (i32.const 6656) (local.get $e))
    (call $check (local.get $e) (i32.const 0))
    (local.set $m (call $task_list (i32.const 5376) (i32.const 16)))
    (call $emit (i32.const 6688) (local.get $m))
    (call $check (local.get $m) (i32.const 2))

    ;; ── 6. console_read: drain h1's captured "Hello from WASM!\n" ─────────────
    ;; Yield until the capture ring holds something (hello prints 17 bytes).
    (local.set $c (i32.const 0))
    (local.set $tries (i32.const 0))
    (block $got_c
      (loop $lc
        (br_if $got_c (i32.gt_s (local.get $c) (i32.const 0)))
        (local.set $c (call $console_read (local.get $h1) (i32.const 5120)
                                          (i32.const 256) (i32.const 1)))
        (br_if $got_c (i32.gt_s (local.get $c) (i32.const 0)))
        (call $sleep_ms (i32.const 10))
        (local.set $tries (i32.add (local.get $tries) (i32.const 1)))
        (br_if $lc (i32.lt_s (local.get $tries) (i32.const 50)))))
    ;; If we exhausted the tries with nothing captured, $c stays 0 → check fails.
    (call $emit (i32.const 6720) (local.get $c))
    (call $check_ge (local.get $c) (i32.const 17))
    ;; Echo the captured bytes verbatim (the transcript shows "Hello from WASM!").
    (call $print (i32.const 5120) (local.get $c))

    ;; ── 7. h1 finishes: list drops to 1 (self only); push to dead → -1 ────────
    ;; Give the scheduler plenty of rounds for hello to complete and be
    ;; destroyed (it prints once and returns).
    (local.set $tries (i32.const 0))
    (block $one
      (loop $lw2
        (br_if $one (i32.eq (local.get $m) (i32.const 1)))
        (local.set $m (call $task_list (i32.const 5376) (i32.const 16)))
        (call $sleep_ms (i32.const 10))
        (local.set $tries (i32.add (local.get $tries) (i32.const 1)))
        (br_if $lw2 (i32.lt_s (local.get $tries) (i32.const 50)))))
    (call $emit (i32.const 6752) (local.get $m))
    (call $check (local.get $m) (i32.const 1))
    ;; h1 is dead: input_push must refuse it (-1), never enqueue into the void.
    (local.set $p (call $input_push (local.get $h1) (i32.const 2)
                                    (i32.const 1) (i32.const 1)))
    (call $emit (i32.const 6784) (local.get $p))
    (call $check (local.get $p) (i32.const -1))

    ;; ── 8. input: focus self, push a mouse event, pop it back ─────────────────
    (local.set $f (call $input_focus (local.get $self)))
    (call $emit (i32.const 6816) (local.get $f))
    (call $check (local.get $f) (i32.const 0))
    (local.set $p (call $input_push (local.get $self) (i32.const 2)
                                    (i32.const 300) (i32.const 400)))
    (call $emit (i32.const 6848) (local.get $p))
    (call $check (local.get $p) (i32.const 0))
    (local.set $ev (call $input_next))
    ;; Expected packing: (kind << 32) | (a << 16) | b = (2<<32)|(300<<16)|400.
    (if (i64.ne (local.get $ev)
                (i64.or (i64.shl (i64.const 2) (i64.const 32))
                        (i64.or (i64.shl (i64.const 300) (i64.const 16))
                                (i64.const 400))))
      (then (call $bump)))
    (call $emit (i32.const 6880) (i32.wrap_i64 (local.get $ev)))
    (call $emit (i32.const 6912) (i32.wrap_i64 (i64.shr_u (local.get $ev) (i64.const 32))))

    ;; ── 9. exit codes: env.exit(3) is recorded, unknown handles are -1 ────────
    ;; `exitcode.wasm` exits through `env.exit(3)` and prints nothing, so once
    ;; it drops out of the list its recorded code must still be readable — the
    ;; record survives task death exactly like the console ring.
    (local.set $h2 (call $task_spawn (i32.const 6224) (i32.const 13)
                                     (i32.const 0) (i32.const 0) (i32.const 0)))
    (call $emit (i32.const 6592) (local.get $h2))
    (call $check_ge (local.get $h2) (i32.const 0))
    ;; Wait for it to finish (it exits immediately) — list back down to self.
    ;; Refresh *before* testing: `$m` still holds step 7's count (1), so a
    ;; test-first loop would break instantly and read the code too early.
    (local.set $tries (i32.const 0))
    (block $two
      (loop $lw3
        (local.set $m (call $task_list (i32.const 5376) (i32.const 16)))
        (br_if $two (i32.eq (local.get $m) (i32.const 1)))
        (call $sleep_ms (i32.const 10))
        (local.set $tries (i32.add (local.get $tries) (i32.const 1)))
        (br_if $lw3 (i32.lt_s (local.get $tries) (i32.const 50)))))
    (local.set $p (call $task_exit_code (local.get $h2)))
    (call $emit (i32.const 6944) (local.get $p))
    (call $check (local.get $p) (i32.const 3))
    ;; A handle that never ran a task reports "no code", not a stale 0.
    (local.set $p (call $task_exit_code (i32.const 7)))
    (call $emit (i32.const 6976) (local.get $p))
    (call $check (local.get $p) (i32.const -1))

    ;; ── Verdict ───────────────────────────────────────────────────────────────
    (if (i32.eqz (global.get $fails))
      (then (call $print (i32.const 7008) (i32.const 13)))
      (else
        (call $print (i32.const 7040) (i32.const 13))
        (call $emit (i32.const 7072) (global.get $fails))))))
