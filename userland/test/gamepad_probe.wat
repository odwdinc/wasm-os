(module
  ;; ── E2-epic Sprint 0 probe: the gamepad host API ───────────────────────────
  ;; Exercises every new host function from a live task and self-checks the
  ;; results, printing `GAMEPAD_PROBE PASS` / `GAMEPAD_PROBE FAIL` on serial:
  ;;
  ;;   gamepad_probe  (shell command → task-run gamepad_probe.wasm)
  ;;
  ;;   1. gamepad_present — the connected mask (keyboard source: all 8)
  ;;   2. gamepad_state   — 0 with no input (the golden no-input path)
  ;;   3. input_focus     — focus self (the ABI's liveness target)
  ;;   4. EV_GAMEPAD inject — press A: state/held reflect it; B stays 0
  ;;   5. EV_GAMEPAD inject — release A: state back to 0
  ;;   6. inject all 8 buttons — state == 0xFF, held == 1 each; release all → 0
  ;;   7. gamepad_held    — invalid args (0, multi-bit, out of range) → -1
  ;;   8. input_push kind 4 — invalid button bit → -3
  ;;   9. input_push kind 4 — dead handle (spawn + kill) → -1
  ;;  10. input_next      — gamepad injection is state, never queued (0)
  ;;  11. input_push kind 2 — the normal queue path still works (regression)
  ;;
  ;; Every check bumps a failure counter; the final line is the verdict.
  ;; The probe leaves the global gamepad state at 0 (step 6 releases all),
  ;; so a later no-input golden check is unaffected.

  (import "env" "print"           (func $print           (param i32 i32)))
  (import "env" "print_int"       (func $print_int       (param i32)))
  (import "env" "task_spawn"      (func $task_spawn      (param i32 i32 i32 i32 i32) (result i32)))
  (import "env" "task_kill"       (func $task_kill       (param i32) (result i32)))
  (import "env" "task_self"       (func $task_self       (result i32)))
  (import "env" "input_focus"     (func $input_focus     (param i32) (result i32)))
  (import "env" "input_push"      (func $input_push      (param i32 i32 i32 i32) (result i32)))
  (import "env" "input_next"      (func $input_next      (result i64)))
  (import "env" "gamepad_state"   (func $gamepad_state   (result i32)))
  (import "env" "gamepad_held"    (func $gamepad_held    (param i32) (result i32)))
  (import "env" "gamepad_present" (func $gamepad_present (result i32)))

  (memory 1)

  (global $fails (mut i32) (i32.const 0))

  ;; ── Memory layout ───────────────────────────────────────────────────────────
  ;;    0          "hello.wasm"       (NUL-terminated)
  ;; 6400+        NUL-terminated output labels (32-byte spacing)

  (data (i32.const 0) "hello.wasm\00")

  (data (i32.const 6400) "GAMEPAD_PROBE present = \00")     ;; 24
  (data (i32.const 6432) "GAMEPAD_PROBE state0 = \00")      ;; 23
  (data (i32.const 6464) "GAMEPAD_PROBE focus = \00")       ;; 22
  (data (i32.const 6496) "GAMEPAD_PROBE pressA = \00")      ;; 23
  (data (i32.const 6528) "GAMEPAD_PROBE stateA = \00")      ;; 23
  (data (i32.const 6560) "GAMEPAD_PROBE heldA = \00")       ;; 22
  (data (i32.const 6592) "GAMEPAD_PROBE heldB = \00")       ;; 22
  (data (i32.const 6624) "GAMEPAD_PROBE relA = \00")        ;; 21
  (data (i32.const 6656) "GAMEPAD_PROBE all8 = \00")        ;; 21
  (data (i32.const 6688) "GAMEPAD_PROBE state8 = \00")      ;; 23
  (data (i32.const 6720) "GAMEPAD_PROBE relAll = \00")      ;; 23
  (data (i32.const 6752) "GAMEPAD_PROBE held_inv0 = \00")   ;; 26
  (data (i32.const 6784) "GAMEPAD_PROBE held_inv3 = \00")   ;; 26
  (data (i32.const 6816) "GAMEPAD_PROBE held_inv256 = \00") ;; 28
  (data (i32.const 6848) "GAMEPAD_PROBE push_inv = \00")    ;; 25
  (data (i32.const 6880) "GAMEPAD_PROBE push_dead = \00")   ;; 26
  (data (i32.const 6912) "GAMEPAD_PROBE ev = \00")          ;; 19
  (data (i32.const 6944) "GAMEPAD_PROBE queue = \00")       ;; 22
  (data (i32.const 6976) "GAMEPAD_PROBE PASS\00")           ;; 18
  (data (i32.const 7008) "GAMEPAD_PROBE FAIL\00")           ;; 18
  (data (i32.const 7040) "GAMEPAD_PROBE fails = \00")       ;; 23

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
    (local $self i32)     ;; own pool handle
    (local $r i32)        ;; a host-fn result
    (local $h i32)        ;; spawned handle
    (local $ev i64)       ;; packed input event
    (local $bits i32)     ;; button-bit loop cursor (1, 2, 4, … 128)
    (local $held i32)     ;; how many of the 8 buttons read as held

    ;; ── 1. gamepad_present: the keyboard source maps all 8 buttons ───────────
    (local.set $r (call $gamepad_present))
    (call $emit (i32.const 6400) (local.get $r))
    (call $check (local.get $r) (i32.const 255))

    ;; ── 2. gamepad_state: 0 with no input (the golden no-input path) ─────────
    (local.set $r (call $gamepad_state))
    (call $emit (i32.const 6432) (local.get $r))
    (call $check (local.get $r) (i32.const 0))

    ;; ── 3. input_focus: focus self (the injection target must be live) ───────
    (local.set $self (call $task_self))
    (local.set $r (call $input_focus (local.get $self)))
    (call $emit (i32.const 6464) (local.get $r))
    (call $check (local.get $r) (i32.const 0))

    ;; ── 4. EV_GAMEPAD (kind 4): press A → state/held reflect it ──────────────
    (local.set $r (call $input_push (local.get $self) (i32.const 4)
                                    (i32.const 1) (i32.const 1)))
    (call $emit (i32.const 6496) (local.get $r))
    (call $check (local.get $r) (i32.const 0))
    (local.set $r (call $gamepad_state))
    (call $emit (i32.const 6528) (local.get $r))
    (call $check (local.get $r) (i32.const 1))          ;; BTN_A
    (local.set $r (call $gamepad_held (i32.const 1)))
    (call $emit (i32.const 6560) (local.get $r))
    (call $check (local.get $r) (i32.const 1))
    (local.set $r (call $gamepad_held (i32.const 2)))
    (call $emit (i32.const 6592) (local.get $r))
    (call $check (local.get $r) (i32.const 0))          ;; B not held

    ;; ── 5. release A → state back to 0 ───────────────────────────────────────
    (local.set $r (call $input_push (local.get $self) (i32.const 4)
                                    (i32.const 1) (i32.const 0)))
    (call $check (local.get $r) (i32.const 0))
    (local.set $r (call $gamepad_state))
    (call $emit (i32.const 6624) (local.get $r))
    (call $check (local.get $r) (i32.const 0))

    ;; ── 6. inject all 8 buttons: state == 0xFF, held == 1 each; release all ──
    (local.set $held (i32.const 0))
    (local.set $bits (i32.const 1))
    (block $done_press
      (loop $lp
        (br_if $done_press (i32.gt_u (local.get $bits) (i32.const 128)))
        (call $input_push (local.get $self) (i32.const 4)
                          (local.get $bits) (i32.const 1))
        (local.set $held
          (i32.add (local.get $held) (call $gamepad_held (local.get $bits))))
        (local.set $bits (i32.shl (local.get $bits) (i32.const 1)))
        (br $lp)))
    (call $emit (i32.const 6656) (local.get $held))
    (call $check (local.get $held) (i32.const 8))
    (local.set $r (call $gamepad_state))
    (call $emit (i32.const 6688) (local.get $r))
    (call $check (local.get $r) (i32.const 255))
    (local.set $bits (i32.const 1))
    (block $done_release
      (loop $lr
        (br_if $done_release (i32.gt_u (local.get $bits) (i32.const 128)))
        (call $input_push (local.get $self) (i32.const 4)
                          (local.get $bits) (i32.const 0))
        (local.set $bits (i32.shl (local.get $bits) (i32.const 1)))
        (br $lr)))
    (local.set $r (call $gamepad_state))
    (call $emit (i32.const 6720) (local.get $r))
    (call $check (local.get $r) (i32.const 0))

    ;; ── 7. gamepad_held: invalid args fail loud (-1), never a silent 0 ───────
    (local.set $r (call $gamepad_held (i32.const 0)))
    (call $emit (i32.const 6752) (local.get $r))
    (call $check (local.get $r) (i32.const -1))
    (local.set $r (call $gamepad_held (i32.const 3)))     ;; two bits set
    (call $emit (i32.const 6784) (local.get $r))
    (call $check (local.get $r) (i32.const -1))
    (local.set $r (call $gamepad_held (i32.const 256)))   ;; out of range
    (call $emit (i32.const 6816) (local.get $r))
    (call $check (local.get $r) (i32.const -1))

    ;; ── 8. input_push kind 4: an invalid button bit is -3 ────────────────────
    (local.set $r (call $input_push (local.get $self) (i32.const 4)
                                    (i32.const 0) (i32.const 1)))
    (call $emit (i32.const 6848) (local.get $r))
    (call $check (local.get $r) (i32.const -3))
    (call $check (call $input_push (local.get $self) (i32.const 4)
                                   (i32.const 3) (i32.const 1)) (i32.const -3))
    (call $check (call $input_push (local.get $self) (i32.const 4)
                                   (i32.const 256) (i32.const 1)) (i32.const -3))

    ;; ── 9. input_push kind 4: a dead handle is -1 (spawn + kill) ─────────────
    (local.set $h (call $task_spawn (i32.const 0) (i32.const 10)
                                    (i32.const 0) (i32.const 0) (i32.const 0)))
    (call $check_ge (local.get $h) (i32.const 0))
    (call $check (call $task_kill (local.get $h)) (i32.const 0))
    (local.set $r (call $input_push (local.get $h) (i32.const 4)
                                    (i32.const 1) (i32.const 1)))
    (call $emit (i32.const 6880) (local.get $r))
    (call $check (local.get $r) (i32.const -1))

    ;; ── 10. gamepad injection is state, never queued ─────────────────────────
    (local.set $ev (call $input_next))
    (call $emit (i32.const 6912) (i32.wrap_i64 (local.get $ev)))
    (call $check (i32.wrap_i64 (local.get $ev)) (i32.const 0))

    ;; ── 11. the normal queue path still works (kind-4 branch regression) ─────
    (call $check (call $input_push (local.get $self) (i32.const 2)
                                   (i32.const 300) (i32.const 400)) (i32.const 0))
    (local.set $ev (call $input_next))
    ;; Expected packing: (kind << 32) | (a << 16) | b = (2<<32)|(300<<16)|400.
    (if (i64.ne (local.get $ev)
                (i64.or (i64.shl (i64.const 2) (i64.const 32))
                        (i64.or (i64.shl (i64.const 300) (i64.const 16))
                                (i64.const 400))))
      (then (call $bump)))
    (call $emit (i32.const 6944) (i32.wrap_i64 (local.get $ev)))
    (call $check (i32.wrap_i64 (local.get $ev))
                 (i32.or (i32.shl (i32.const 300) (i32.const 16))
                         (i32.const 400)))

    ;; ── Verdict ───────────────────────────────────────────────────────────────
    (if (i32.eqz (global.get $fails))
      (then (call $print (i32.const 6976) (call $zlen (i32.const 6976))))
      (else
        (call $print (i32.const 7008) (call $zlen (i32.const 7008)))
        (call $emit (i32.const 7040) (global.get $fails))))))