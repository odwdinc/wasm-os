;; E1 finding #1 follow-up probes.  The bare `(drop (i32.popcnt ...))` main
;; reproduced a #UD when the finding was recorded, but a printing i32.popcnt
;; fixture works — so check whether the trigger is contextual: the exact drop
;; shape as a called function, i32.popcnt surrounded by other code and locals,
;; and i64.popcnt.  main prints 1 / 11 / 8 on success.
(module
  (import "env" "print_int" (func $print_int (param i32)))
  (import "env" "print_i64" (func $print_i64 (param i64)))

  ;; the finding's exact repro shape, as a called function
  (func $dropform (drop (i32.popcnt (i32.const 7))))

  ;; i32.popcnt amid locals, an add and a call
  (func $mixed (result i32)
    (local $i i32)
    (local.set $i (i32.popcnt (i32.const 7)))
    (local.set $i (i32.add (local.get $i) (i32.popcnt (i32.const 255))))
    (local.get $i))

  ;; i64.popcnt (REX.W form: F3 48 0F B8 /r)
  (func $pc64 (result i64) (i64.popcnt (i64.const 255)))

  (func (export "main")
    (call $dropform)
    (i32.const 1) (call $print_int)
    (call $mixed)  (call $print_int)
    (call $pc64)   (call $print_i64)))