(module
  ;; ── E1 Sprint 1 regression: i64 divide by zero must TRAP ──────────────────
  ;; The i64 twin of trap_div.wat.  Kept separate because the i64 guards are a
  ;; distinct emit site (`emit_div_rem` with res64=true) and the 64-bit `test
  ;; rcx, rcx` differs from the i32 `test ecx, ecx` — a regression in one width
  ;; must not be masked by the other.
  ;;
  ;;   run trap_div_i64.wasm

  (func (export "main")
    (drop (i64.div_s (i64.const 1) (i64.const 0)))
  )
)