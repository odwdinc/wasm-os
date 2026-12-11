(module
  ;; ── E1 Sprint 1 regression: `call_indirect` into a JIT-REJECTED function
  ;;    must TRAP (item 1.4, the "quieter still" half of the silent-0 class) ──
  ;;
  ;; `jit_call_indirect_dispatch` resolved the table entry, passed the runtime
  ;; signature check, then found neither a JIT pointer nor a host pointer for
  ;; it — because `$rejected` was rejected at compile time and its
  ;; `JIT_FN_TABLE` slot is empty.  It used to set `JIT_YIELDED` and `return 0`.
  ;;
  ;; That was worse than silent: the yield flag made the engine *resume* the
  ;; task, which re-ran the identical failing call and yielded again — an
  ;; infinite loop with no error line and no log output at all.  It now traps
  ;; with `InterpError::UncompiledFunction`, naming the index.
  ;;
  ;; `$rejected` uses `table.size` (0xFC sub 0x10), which the JIT's `0xFC`
  ;; handler does not decode (only sub 0–7, 9, 10, 11).  The element segment
  ;; below is what makes `table_size` non-zero — a bare `(table 1 funcref)`
  ;; with no segment leaves it 0 and the dispatch traps as a null entry
  ;; instead, which would test the wrong path.
  ;;
  ;; Expected serial output:
  ;;   [jit] fn abs=0 REJECTED at ip=.. op=0xFC (body_len=..)
  ;;   [jit] compiled 1/2 functions (..), table_size=1
  ;;   [jit] indirect call: abs=0 not dispatchable (jit=0, host=0)
  ;;   error: call to a function the JIT rejected (uncompiled slot)
  ;;
  ;;   run trap_indirect.wasm

  (type $t (func (result i32)))

  (func $rejected (type $t)
    (table.size 0)
  )

  (table 1 funcref)
  (elem (i32.const 0) func $rejected)

  (func (export "main")
    (drop (call_indirect (type $t) (i32.const 0)))
  )
)