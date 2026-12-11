(module
  ;; ── E1 Sprint 1 regression: an out-of-bounds LOAD must TRAP ───────────────
  ;; The JIT's bounds check used to emit `mov rsp, r12; xor rax, rax; ret`, so
  ;; an out-of-range load silently handed the caller a fabricated 0 and an
  ;; out-of-range store was dropped without a word.  It now calls
  ;; `engine::jit_trap(JIT_TRAP_MEM_OOB)`, which also prints the failing
  ;; effective address.
  ;;
  ;; `(memory 1)` is 64 KiB; 0x20000 is 128 KiB, so this is two pages past the
  ;; end.  Must print `error: memory access out of bounds`.
  ;;
  ;;   run trap_oob.wasm

  (memory 1)

  (func (export "main")
    (drop (i32.load (i32.const 0x20000)))
  )
)