(module
  ;; ── E1 Sprint 1 regression: integer divide by zero must TRAP ──────────────
  ;; The JIT's zero-divisor guard used to emit `mov rsp, r12; xor rax, rax; ret`
  ;; — a silent 0, indistinguishable from a quotient that is legitimately 0.
  ;; It now calls `engine::jit_trap(JIT_TRAP_DIV_BY_ZERO)`, so this module must
  ;; print `error: integer divide by zero` and end the task, exactly as the
  ;; interpreter does.
  ;;
  ;;   run trap_div.wasm

  (func (export "main")
    (drop (i32.div_s (i32.const 1) (i32.const 0)))
  )
)