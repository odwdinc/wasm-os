(module
  ;; ── E1 Sprint 1 regression: calling a JIT-REJECTED function must TRAP ─────
  ;; A function the JIT cannot compile leaves an empty `JIT_FN_TABLE` slot.
  ;; `emit_jit_call` used to call straight through that hole and return 0 —
  ;; indistinguishable from a callee that legitimately returns 0.  That is the
  ;; defect behind gb-wasm diverging (four rejected functions) and DOOM at -O0
  ;; returning 212 bogus results out of 617.
  ;;
  ;; `$rejected` uses `table.size` (0xFC sub 0x10).  The JIT's `0xFC` handler
  ;; decodes only sub 0–7 (trunc_sat), 9 (data.drop), 10 (memory.copy) and 11
  ;; (memory.fill); every other sub-opcode hits the reject arm.  Unlike the
  ;; float opcodes, table ops are not on any roadmap, so this rejection is
  ;; stable — the test cannot silently stop testing the hole.
  ;;
  ;; `main` is compiled normally and calls `$rejected`, so the empty-slot path
  ;; fires.  Expected serial output:
  ;;
  ;;   [jit] fn abs=0 REJECTED at ip=0 op=0xFC (body_len=4)
  ;;   [jit] compiled 1/2 functions (..), table_size=0
  ;;   [jit] trap: call to uncompiled fn abs=0 (rejected at load)
  ;;   error: call to a function the JIT rejected (uncompiled slot)
  ;;
  ;;   run trap_uncompiled.wasm

  (table 1 funcref)

  (func $rejected (result i32)
    (table.size 0)
  )

  (func (export "main")
    (drop (call $rejected))
  )
)