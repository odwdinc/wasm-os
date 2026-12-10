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

---

## 2026-12-10 — Sprint 1: userland service + client (+ two kernel fixes)

**Delivered:** the first live cross-task RPC. `userland/ipc_srv` (math
service: add/sub/mul/fib, name dispatch, in-module selftest, hang mode) and
`userland/ipc_cli` (happy path + error demo + timeout demo), all demonstrated
under QEMU. The sprint also surfaced — and fixed — **two kernel bugs that the
one-module-at-a-time era had been hiding**: entry-arg underflow and JIT
multi-module context contamination.

| Piece | Where |
|---|---|
| Math service (poll → name dispatch → respond loop; `1` = selftest, `2` = hang mode) | `userland/ipc_srv/ipc_srv.wat` (new) |
| Client (5 happy-path calls; error demo `-1/-2/-7/-6`; timeout/death demo) | `userland/ipc_cli/ipc_cli.wat` (new) |
| Entry-arg zero-padding (`task-run mod` with a `(param i32)` main) | `interp.rs::param_count` + `engine.rs::start_task` |
| **JIT per-slot module context** (snapshot at spawn, re-publish on every fiber switch-in) | `engine.rs`: `JitCtx` + `JIT_CTX` + `snapshot/restore_jit_ctx`; `interp.rs`: zero-fill tables at publish |
| **JIT per-task host-call state** (`JIT_HOST_VSP`/`JIT_HOST_STATUS` frozen across switches) | `jit/compile.rs`: `JIT_TASK_VSP`/`JIT_TASK_STATUS`; saves in `host_yield`/`host_sleep_ms`/`host_ipc_call`/`note_pit_tick`, restores in `start_task`/`resume_task` |
| `memory.grow` write-through to the running slot's ctx | `jit_memory_grow` → `engine::note_jit_mem_grow` |

### Demo transcript (MCP QEMU, KVM)

```
> ipc_srv 1        → IPC_SRV selftest PASS, [task 0] done
> ipc_srv          → serving (task 0)
> ipc_cli          → IPC_CLI add = 7 / sub = 5 / mul = 42 /
                     fib(10) = 55 / fib(20) = 6765 / IPC_CLI OK
> ipc_cli 1        → IPC_CLI unknown = -1 / self = -2 / argc = -7 /
                     badptr = -6 / IPC_CLI ERRORS OK
> task-kill 0; ipc_srv 2; ipc_cli 2   → IPC_CLI timeout = -3, status = -3
> task-kill 0 (mid-call)              → IPC_CLI timeout = -4, status = -4
```

Full regression green: 98 tests (ipc 20, userland 9, qemu E2E 9, mouse 6,
keyboard 7, i32_ops 10, wm_core 37).

### Deviation 1: entry-arg zero-padding

The plan's demo UX is `task-run ipc_srv` (no args → serve mode), but both
demo mains declare `(param i32)` for the mode. With zero args, `start_task`
pushed nothing and the entry hard-failed — `call_jit` checks
`vsp < n_params` → "value stack underflow" (the interpreter's `push_frame`
`v_pop` path fails the same way). Both execution paths assume the caller
supplies the entry's params, but the shell doesn't. Fix: `start_task` now
zero-pads missing args up to the export's param count (new
`Interpreter::param_count` accessor). `task-run fib` with no args now
computes `fib(0)` instead of erroring — strictly friendlier, no test
depended on the old failure.

### Deviation 2 (the big one): JIT multi-module context isolation

**Symptom.** First live run: the client's happy path printed stray bare
numbers (`-1 -1 -7 -6 …`) and `add/sub/mul` returned 0 — while
`fib(10)=55`/`fib(20)=6765` were *correct*.

**Root cause.** Two independent contaminations, both from JIT state living in
global statics that are re-published per module instantiation — harmless
while only one JIT module was ever live, fatal once IPC runs two concurrently:

1. **Dispatch tables.** `JIT_FN_TABLE`/`JIT_HOST_FN_TABLE` are global; JIT
   code loads callee pointers from them at runtime. Spawning the cli
   re-published them over the server's — at *overlapping absolute indices*
   (server defs start at abs 7, cli defs at abs 4). A suspended server woke
   up dispatching through the cli's code: its `add` (abs 8) executed the
   cli's `demo_errors`, its `yield` (host abs 1) executed `print_int` —
   the stray bare numbers. `fib` (abs 11) survived only because the cli's
   smaller table never reached that far, leaving the server's stale (still
   valid) entry in place. Pure index-luck garbage.
2. **Host-call marshalling state.** `JIT_HOST_VSP`/`JIT_HOST_STATUS` are
   global. The emitted `emit_host_call_check` epilogue reads them back after
   *every* host call — so when the cli's blocking `ipc.call` resumed after
   the server ran, the epilogue saw the server's clobbered VSP (result read
   as 0) and a trap status left by a failing server-side host call (result
   discarded entirely).

**Fix** (all in kernel, no emitted-code changes):

- `JitCtx` — the full published set (fn/host tables, mem len/pages, wasm +
  signature tables) snapshotted per pool slot at spawn; re-published on
  every fiber switch-in (`start_task`/`resume_task`), so the globals always
  belong to the running task. `compile_jit` now zero-fills both tables
  before publishing, so each snapshot contains exactly its own module's
  entries. `memory.grow` writes through to the running slot's ctx.
- `JIT_TASK_VSP`/`JIT_TASK_STATUS` — the transient host-call state saved at
  every switch-out point (`host_yield`, `host_sleep_ms`, `host_ipc_call`,
  and the watchdog branch of `note_pit_tick` — all Rust, no ISR asm changes)
  and restored at switch-in.
- `destroy` drops the slot's ctx; ~12 KB per slot, ~1 µs per resume at
  NES frame rates — noise.

**Why it wasn't caught before:** every existing epic runs one JIT module at
a time (single task, or foreground `run` to completion). Two concurrently
live JIT modules is new with IPC — the first real multi-task WASM workload
this kernel has had.

### Behaviours worth remembering

- **Identity is the name, not an index.** The server dispatches on the
  requested function *name* (copied via `ipc.func_name`), compared as
  zero-padded 4-byte words — robust against module layout shifts (export
  indices move when source changes; the selftest asserts the name
  constants recognize + the empty-name fallback).
- **Timeout ≠ cancellation** (Sprint 0 note, now demonstrated): the stale
  request stays in a hang-mode mailbox; killing that server sweeps it.
- **Callee name = task name = filename** (`ipc_srv.wasm`) — the shell
  spawns modules under their full filename, and `ipc.call` resolves via
  `task::find_by_name`.

**Next:** Sprint 2 — QEMU E2E suite for the IPC matrix, cycle detection
(`-9`), `ipc dump` shell command, architecture/AGENTS docs.