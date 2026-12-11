(module
  ;; kbdtest — DE epic input probe: keyboard (Sprint 2) + mouse (Sprint 4).
  ;;
  ;; Launched from the WM desktop (task_spawn with console capture on), the WM
  ;; focuses it (input_focus), so decoded keyboard events land in this task's
  ;; input queue; the WM also pushes mouse events there (env.input_push, in the
  ;; window's content-local pixels).  The loop polls input_next() and echoes
  ;; every event kind, so one app proves the whole routed-input path:
  ;;
  ;;   kind 1 (key)     printable → the character itself; Enter → "<enter>";
  ;;                    anything else mapped (arrows, modifiers) → "<other>"
  ;;   kind 2 (move)    "mouse <x> <y>"
  ;;   kind 3 (button)  "<down> <mask>" / "<up> <mask>"   (bit0 L, bit1 R, bit2 M)
  ;;
  ;; It runs until the WM closes its window (kill).  Event packing is the
  ;; kernel's: (kind << 32) | (a << 16) | b.
  (import "env" "print"      (func $print      (param i32 i32)))
  (import "env" "print_char" (func $print_char (param i32)))
  (import "env" "print_int"  (func $print_int  (param i32)))
  (import "env" "input_next" (func $input_next (result i64)))
  (import "env" "yield"      (func $yield))

  (memory 1)

  (data (i32.const 0)   "kbdtest: echo mode (type keys)\n")
  (data (i32.const 48)  "<enter>\n")
  (data (i32.const 64)  "<other>\n")
  ;; Sprint 4 mouse labels, each printed by explicit length (no NULs needed).
  (data (i32.const 96)  "mouse ")
  (data (i32.const 112) "\n")
  (data (i32.const 128) "<down> ")
  (data (i32.const 144) "<up> ")
  (data (i32.const 160) " ")

  (func (export "main")
    (local $ev i64)     ;; the packed event
    (local $kind i32)   ;; ev bits 32..47
    (local $a i32)      ;; ev bits 16..31 — keycode / x / button mask
    (local $b i32)      ;; ev bits  0..15 — modifiers / y / pressed flag
    (call $print (i32.const 0) (i32.const 31))
    (loop $loop
      (call $yield)
      ;; 0 = queue empty → keep polling.
      (local.set $ev (call $input_next))
      (br_if $loop (i64.eqz (local.get $ev)))
      (local.set $kind
        (i32.and
          (i32.wrap_i64 (i64.shr_u (local.get $ev) (i64.const 32)))
          (i32.const 0xFFFF)))
      (local.set $a
        (i32.and
          (i32.wrap_i64 (i64.shr_u (local.get $ev) (i64.const 16)))
          (i32.const 0xFFFF)))
      (local.set $b
        (i32.and (i32.wrap_i64 (local.get $ev)) (i32.const 0xFFFF)))

      ;; ── kind 1: keyboard ────────────────────────────────────────────────────
      (if (i32.eq (local.get $kind) (i32.const 1))
        (then
          (if (i32.and
                (i32.ge_u (local.get $a) (i32.const 32))
                (i32.le_u (local.get $a) (i32.const 126)))
            (then
              ;; Printable ASCII: echo the character.
              (call $print_char (local.get $a)))
            (else
              ;; 13 = KEY_ENTER; everything else mapped is "<other>".
              (if (i32.eq (local.get $a) (i32.const 13))
                (then (call $print (i32.const 48) (i32.const 8)))
                (else (call $print (i32.const 64) (i32.const 8))))))))

      ;; ── kind 2: mouse move — "mouse <x> <y>" ────────────────────────────────
      (if (i32.eq (local.get $kind) (i32.const 2))
        (then
          (call $print (i32.const 96) (i32.const 6))    ;; "mouse "
          (call $print_int (local.get $a))              ;; x, content-local
          (call $print (i32.const 160) (i32.const 1))   ;; " "
          (call $print_int (local.get $b))              ;; y, content-local
          (call $print (i32.const 112) (i32.const 1)))) ;; "\n"

      ;; ── kind 3: mouse button — "<down|up> <mask>" ───────────────────────────
      (if (i32.eq (local.get $kind) (i32.const 3))
        (then
          (if (i32.eqz (local.get $b))
            (then (call $print (i32.const 144) (i32.const 5)))  ;; "<up> "
            (else (call $print (i32.const 128) (i32.const 7)))) ;; "<down> "
          (call $print_int (local.get $a))                       ;; button mask
          (call $print (i32.const 112) (i32.const 1))))          ;; "\n"
      (br $loop)))
)