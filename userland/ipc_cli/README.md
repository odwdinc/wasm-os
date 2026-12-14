# ipc_cli — IPC client demo

The caller half of the first live cross-task RPC demo (IPC epic, Sprint 1):
calls exported functions of `ipc_srv.wasm` through blocking `ipc.call` and
prints the results.

```
task-run ipc_cli      # happy path: add(3,4)=7 sub(9,4)=5 mul(6,7)=42
                      #           fib(10)=55 fib(20)=6765  (needs ipc_srv running)
task-run ipc_cli 1    # error paths: unknown callee (-1), self-call (-2),
                      #           argc overflow (-7), bad pointer (-6)
task-run ipc_cli 2    # timeout demo (-3): needs `ipc_srv 2` (hang mode)
task-run ipc_cli 3    # cancellation demo: timeout, then resubmit.  Since E7
                      #           Sprint 2 a timeout **withdraws** the request,
                      #           so `ipc dump` during the sleep shows the
                      #           mailbox *idle* and the resubmit is accepted
                      #           instead of rejected -5 busy.  Needs `ipc_srv 2`.
task-run ipc_cli 4    # cycle guard (-9): calls `ipc_cycle.wasm`, which calls
                      #           back into *this* task while it is blocked.
                      #           Needs `ipc_cycle` (start it whenever — this
                      #           retries while the callee is absent).
```

The caller blocks in a kernel mailbox and resumes with the callee's result;
`ipc.status` disambiguates a legitimately-negative result.

Mode 4's counterpart is [`userland/ipc_cycle`](../ipc_cycle/ipc_cycle.wat) —
the callee that calls back, exercising the A→B→A deadlock guard end to end
(E7 item 7.7).  Note it calls this task's `main`: `ipc.call` validates the
callee's export *before* the cycle guard runs, so a name this module does not
export would fail `-8` and never reach `-9`.

Plan: [`docs/IPC_Agile_plan.md`](../../docs/IPC_Agile_plan.md), work log:
[`docs/ipc_work.md`](../../docs/ipc_work.md).