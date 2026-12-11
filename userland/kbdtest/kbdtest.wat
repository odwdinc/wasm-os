(module
  ;; kbdtest — DE epic Sprint 2 typed-input probe.
  ;;
  ;; Launched from the WM desktop (task_spawn with console capture on), the WM
  ;; focuses it (input_focus), so decoded keyboard events land in this task's
  ;; input queue.  The loop polls input_next() and echoes printable keys via
  ;; print_char (serial + capture ring); Enter prints "<enter>", anything else
  ;; mapped prints "<other>".  It runs until the WM closes its window (kill).
  (import "env" "print"      (func $print      (param i32 i32)))
  (import "env" "print_char" (func $print_char (param i32)))
  (import "env" "input_next" (func $input_next (result i64)))
  (import "env" "yield"      (func $yield))

  (memory 1)

  (data (i32.const 0)  "kbdtest: echo mode (type keys)\n")
  (data (i32.const 48) "<enter>\n")
  (data (i32.const 64) "<other>\n")

  (func (export "main") (local $ev i64) (local $kind i32) (local $code i32)
    (call $print (i32.const 0) (i32.const 31))
    (loop $loop
      (call $yield)
      ;; 0 = queue empty → keep polling.
      (local.set $ev (call $input_next))
      (br_if $loop (i64.eqz (local.get $ev)))
      ;; kind = (ev >> 32) & 0xFFFF   (1 = key event)
      (local.set $kind
        (i32.and
          (i32.wrap_i64 (i64.shr_u (local.get $ev) (i64.const 32)))
          (i32.const 0xFFFF)))
      ;; code = (ev >> 16) & 0xFFFF   (ASCII for printable, KEY_* specials)
      (local.set $code
        (i32.and
          (i32.wrap_i64 (i64.shr_u (local.get $ev) (i64.const 16)))
          (i32.const 0xFFFF)))
      (if (i32.eq (local.get $kind) (i32.const 1))
        (then
          (if (i32.and
                (i32.ge_u (local.get $code) (i32.const 32))
                (i32.le_u (local.get $code) (i32.const 126)))
            (then
              ;; Printable ASCII: echo the character.
              (call $print_char (local.get $code)))
            (else
              ;; 13 = KEY_ENTER; everything else mapped is "<other>".
              (if (i32.eq (local.get $code) (i32.const 13))
                (then (call $print (i32.const 48) (i32.const 8)))
                (else (call $print (i32.const 64) (i32.const 8))))))))
      (br $loop)))
)