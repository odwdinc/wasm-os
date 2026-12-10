# IPC work log

Running log of the IPC epic (WASM apps calling functions in other WASM apps —
plan in [`IPC_Agile_plan.md`](IPC_Agile_plan.md)).  Kept here so a future
session can pick up without re-deriving.

---

## 2026-12-10 — Sprint 0: kernel IPC core

**Delivered:** the mailbox state machine, the 7 `ipc.*` host functions, and
all scheduler/task/engine integration — a task can now block in `ipc.call`
and be unblocked by a callee's `ipc.respond`, a deadline, or the callee's
death.  No userland apps yet (Sprint 1), so nothing exercises the blocking
path in E2E yet; the pure core is unit-tested host-side and every existing
suite is green.

| Piece | Where |
|---|---|
| Mailbox + blocked state machine (pure, `now`-parameterised, zero kernel deps) | `kernel/src/wasm/ipc.rs` (new) |
| 7 host fns: `ipc.call` / `status` / `recv` / `argc` / `arg` / `func_name` / `respond` | `wasm/engine.rs` — registry 47 → 54/64 |
| Blocking caller: request copied out of caller memory, export validated, then the exact `host_yield` fiber switch; resumes inside the host fn with result / error code | `engine.rs::host_ipc_call` |
| Blocked-aware run queue + name→slot resolution | `task.rs`: `is_task_runnable` gates on `ipc::is_blocked`; new `find_by_name` / `instance_of` / `is_task_slot` |
| Deadline expiry every scheduler iteration | `scheduler.rs`: `ipc::pump(pit::ticks())` next to `mouse::pump()` |
| Death cleanup: waiters on a dead slot get `-4`; the dead slot's own records and any requests it sent are swept (slot reuse can't inherit them) | `engine.rs::destroy` → `ipc::cancel_waiters_for`, beside the GUI auto-release |
| Unit tests (20) | `wasm-test/tests/ipc.rs` (`#[path]`-include of the pure core, the `mouse.rs` trick) |

### Deviation from the plan: `ERR_FOREGROUND` (-10)

The plan's error table ended at `-9` (cycle detection, Sprint 2).  While
wiring `host_ipc_call` it turned out a **foreground** `run`-command module
could call `ipc.call`: `engine::run` executes on a task fiber too, but the
scheduler isn't running (the shell is inside `poll_once`), so the callee
would never be stepped and the caller would hang — freezing the shell
entirely when `timeout_ms ≤ 0`.  `host_ipc_call` now rejects any caller
that isn't a registered task (`task::is_task_slot`) with `-10`, before it
touches the mailbox.  Registered-task callees are unaffected (`find_by_name`
only resolves task-queue entries anyway).

### Behaviours worth remembering

- **Timeout ≠ cancellation.**  When a caller times out (`-3`), its request
  stays in the callee's mailbox until the callee responds to it (late
  responses are dropped — `respond` only touches the caller's record while
  it is actually blocked on that callee).  A re-submit in the meantime hits
  `-5` busy.  A request queue is future work (plan).
- **Status vs result.**  `ipc.call` returns the callee's `i64` on success;
  negative return values are error codes, and `ipc.status()` disambiguates a
  legitimately-negative result (the `net.status` precedent).
- **One request per callee** (single-slot mailbox).  With `MAX_INSTANCES = 2`
  the busy window is tiny; covered by a unit test including the
  timeout-then-resubmit case.
- **`ipc.rs` stays pure.**  PIT ticks, task lookup, export resolution, and
  the fiber switch all live in the engine/task/scheduler wrappers, so the
  host-side tests drive `IpcState` directly with no kernel stubs.

### Verification

- `cargo build --package kernel`: clean (13 warnings, all the pre-existing
  `static_mut_refs` lint pattern `engine.rs` already carries).
- `wasm-test`: 20/20 `ipc` + 69/69 host-side (userland, mouse, keyboard,
  i32_ops, wm_core) green.
- QEMU E2E: 9/9 green (boot, shell, task lifecycle — which now funnels
  through `cancel_waiters_for` in `destroy` — httpd, mouse inject).
- Disk image rebuilt via `tools/build-image.sh debug`.

**Next:** Sprint 1 — `userland/ipc_srv` (math service with in-module
selftest) + `userland/ipc_cli`, first cross-task round trip under QEMU.