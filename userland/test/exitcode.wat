(module
  ;; ── DE-epic exit-code probe (docs/DE_Agile_plan.md) ────────────────────────
  ;; The smallest possible task that ends through `env.exit`: it exits with a
  ;; non-zero status and prints nothing.  `de_probe` spawns it, waits for it to
  ;; drop out of `task_list`, and asserts `env.task_exit_code(handle) == 3` —
  ;; which is only true if the kernel records the code `env.exit` was handed
  ;; (it used to consume the argument and discard it).
  ;;
  ;; Build/pack is automatic (wasm-pack.sh compiles every userland/*.wat).

  (import "env" "exit" (func $exit (param i32)))

  (func (export "main")
    (call $exit (i32.const 3))
  )
)