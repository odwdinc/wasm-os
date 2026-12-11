(module
  ;; ── E1 Sprint 1 regression: an out-of-bounds STORE must TRAP ──────────────
  ;; The store twin of trap_oob.wat, kept separate because loads and stores are
  ;; different emit sites in `jit/compile.rs` and only the load path was
  ;; previously exercised by the bounds-check code path.
  ;;
  ;; Before the fix this store was silently dropped and `main` returned 0; now
  ;; it must print `error: memory access out of bounds`.
  ;;
  ;;   run trap_oob_store.wasm

  (memory 1)

  (func (export "main")
    (i32.store (i32.const 0x20000) (i32.const 42))
  )
)