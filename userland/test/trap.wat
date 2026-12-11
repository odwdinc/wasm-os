;; Deliberate-trap variant of the integration-test modules: `main` executes
;; `unreachable`, so the kernel must end the task with
;; "error: unreachable executed" instead of letting JIT'd code return 0 and
;; carry on.  Guards the OP_UNREACHABLE trap stub (jit/compile.rs calling
;; engine::jit_trap_unreachable) — before it, a userland panic() returned from
;; its own handler instead of killing the task.
(module
  (func (export "main")
    unreachable
  )
)