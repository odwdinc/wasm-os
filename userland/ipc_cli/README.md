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
task-run ipc_cli 3    # busy demo (-5): timeout, then resubmit while this task
                      #           is still alive — its own stale request still
                      #           holds the callee mailbox (timeout ≠ cancellation)
```

The caller blocks in a kernel mailbox and resumes with the callee's result;
`ipc.status` disambiguates a legitimately-negative result.

Plan: [`docs/IPC_Agile_plan.md`](../../docs/IPC_Agile_plan.md), work log:
[`docs/ipc_work.md`](../../docs/ipc_work.md).