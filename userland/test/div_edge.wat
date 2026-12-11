(module
  ;; ── E1 Sprint 1 regression: `MIN / -1` must WRAP, not fault ───────────────
  ;; x86 `idiv` raises #DE when the quotient does not fit the destination, and
  ;; that is exactly `i32::MIN / -1` and `i64::MIN / -1`.  The JIT's divide
  ;; guards only tested for a zero divisor, so those two divisions reached a
  ;; bare `idiv` and crashed the guest — a hard fault, not a trap.
  ;;
  ;; WASM defines them as wrapping instead: `x / -1 == -x` (which for x ==
  ;; INT_MIN is INT_MIN again) and `x % -1 == 0`.  `emit_div_rem` now computes
  ;; those directly, and the interpreter's stray `i64.div_s` trap was removed
  ;; so the two agree.
  ;;
  ;; This module must print all eight lines below and return to the prompt.
  ;; Before the fix it died on the first `idiv`.
  ;;
  ;;   run div_edge.wasm
  ;;
  ;; Expected:
  ;;   -2147483648            i32.div_s(MIN, -1)
  ;;   0                      i32.rem_s(MIN, -1)
  ;;   3                      i32.div_s(7, 2)
  ;;   -1                     i32.rem_s(-7, 2)
  ;;   1073741824             i32.div_u(0x8000_0000, 2)
  ;;   -9223372036854775808   i64.div_s(MIN, -1)
  ;;   0                      i64.rem_s(MIN, -1)
  ;;   142857142857           i64.div_u(1_000_000_000_000, 7)

  (import "env" "print_int" (func $print_int (param i32)))
  (import "env" "print_i64" (func $print_i64 (param i64)))

  (func (export "main")
    ;; ── the two that used to fault ──────────────────────────────────────────
    (call $print_int (i32.div_s (i32.const -2147483648) (i32.const -1)))
    (call $print_int (i32.rem_s (i32.const -2147483648) (i32.const -1)))
    (call $print_i64 (i64.div_s (i64.const -9223372036854775808) (i64.const -1)))
    (call $print_i64 (i64.rem_s (i64.const -9223372036854775808) (i64.const -1)))

    ;; ── happy paths, so the guard did not break the ordinary case ───────────
    (call $print_int (i32.div_s (i32.const 7) (i32.const 2)))
    (call $print_int (i32.rem_s (i32.const -7) (i32.const 2)))
    (call $print_int (i32.div_u (i32.const -2147483648) (i32.const 2)))
    (call $print_i64 (i64.div_u (i64.const 1000000000000) (i64.const 7)))
  )
)