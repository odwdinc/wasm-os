# ipc_srv — IPC math service

The callee half of the first live cross-task RPC demo (IPC epic, Sprint 1): a
"math service" task that exports `add`/`sub`/`mul`/`fib`, polls the kernel IPC
mailbox, and answers requests.

```
task-run ipc_srv      # serve forever (kill with `kill <id>`)
task-run ipc_srv 1    # in-module selftest (golden dispatch vectors)
task-run ipc_srv 2    # hang mode: polls nothing, responds to nothing
                      # (timeout demo for ipc_cli)
```

Loop: `ipc.recv` (peek) → copy the requested function name with
`ipc.func_name` → dispatch via a normal wasm call → `ipc.respond` (unblocks
the caller).  The kernel only moves messages — it never re-enters another
task's interpreter.

Since E7 Sprint 3 it also prints `IPC_SRV serving slot N` per request, via
`ipc.caller` — the pool slot of whoever asked.  That is the host fn's only
exercise, and it is also what a window server needs: `win.create` has to be
attributed to the app that sent it.

Plan: [`docs/IPC_Agile_plan.md`](../../docs/IPC_Agile_plan.md), work log:
[`docs/ipc_work.md`](../../docs/ipc_work.md).