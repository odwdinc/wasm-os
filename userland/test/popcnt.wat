;; E1 finding #1 repro: the JIT emits `popcnt` (F3 0F B8 /r, SSE4.2) for
;; i32.popcnt and the guest faults with #UD (vec 6).  The interpreter
;; supports it, so this is a JIT/interpreter divergence.  main prints the
;; count so a working build shows 3 on serial.
(module
  (import "env" "print_int" (func $print_int (param i32)))
  (func (export "main")
    (i32.const 7)
    i32.popcnt
    call $print_int))