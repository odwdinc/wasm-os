# Epic: IPC — WASM apps calling functions in other WASM apps

> **Status (2026-12-10).** **Epic complete — Sprints 0–2.**  Sprint 0:
> kernel IPC core (`wasm/ipc.rs` mailbox + 7 `ipc.*` host fns, registry
> 47 → 54/64, blocked task state, deadline pump, death cleanup).  Sprint 1:
> first live cross-task RPC (`userland/ipc_srv` + `userland/ipc_cli` under
> QEMU: happy path, error matrix, timeout, death) — and two kernel bugs the
> one-module-at-a-time era hid, fixed (entry-arg underflow; **JIT
> multi-module context contamination** — per-slot JIT ctx snapshots +
> per-task host-call state).  Sprint 2: the full error matrix as a QEMU E2E
> test (`qemu_test_ipc`), cycle detection (`-9` blocked-chain walk at block
> time), the `ipc dump` shell command, and docs.  Details in the work log
> [`ipc_work.md`](ipc_work.md), following the
> [`WM_Agile_plan.md`](WM_Agile_plan.md) / [`jit_work.md`](jit_work.md)
> convention.
>
> The ask: a task running module A must be able to call an exported function
> of module B and get a return value, even though every task owns a private
> linear memory (`SLOT_MEM`), a private 256 KiB fiber stack, and a private
> `Interpreter` (`engine.rs:1528`). The chosen model is a **kernel-mediated
> blocking RPC over a single-slot mailbox**: the caller writes a request into
> the callee's kernel mailbox and yields (blocked); the callee polls for
> requests in its own loop, dispatches via a *normal internal wasm call*, and
> responds; the kernel unblocks the caller with the result. The kernel only
> moves messages — it never re-enters another task's interpreter — so the
> cooperative fiber scheduler, the JIT, and the preemption watchdog are all
> untouched.

## Milestone 1 (the ask)

- [x] `ipc.call` — caller blocks, callee responds, result returned (Sprint 0/1)
- [x] Callee-side poll API (`recv`/`arg`/`respond`) (Sprint 0)
- [x] Error paths: unknown callee, self-call, timeout, callee death, busy (Sprint 0/2)
- [x] Userland service + client example apps (Sprint 1)
- [x] QEMU E2E suite + `ipc dump` debug command + docs (Sprint 2)

| Milestone item | Sprint |
|---|---|
| Mailbox state machine, host fns, blocked-task state, scheduler pump | 0 |
| `ipc_srv` + `ipc_cli` userland apps, manual demo | 1 |
| E2E tests, cycle detection, `ipc dump`, architecture/AGENTS docs | 2 |

---

## Architecture at a glance

| Component | Location | Role |
|---|---|---|
| Mailbox state machine (pure core) | `kernel/src/wasm/ipc.rs` (new) | Per-slot request/response mailboxes + per-slot blocked records; pure transitions, host-side unit-testable (the `mouse.rs` `#[path]` trick) |
| Host functions | `kernel/src/wasm/engine.rs` | New `"ipc"` namespace (follows the `"net"` precedent): `call`, `status`, `recv`, `argc`, `arg`, `func_name`, `respond` — 7 fns, registry 47 → 54 of 64 |
| Blocked-task state | `kernel/src/wasm/task.rs` | `is_task_runnable` returns false while the task's slot is IPC-blocked; new `find_by_name` / `instance_of` helpers |
| Timeout pump | `kernel/src/scheduler.rs` | `ipc::pump()` each loop iteration (follows `mouse::pump()`): unblocks callers past their deadline with status Timeout |
| Death cleanup | `kernel/src/wasm/engine.rs::destroy` | `ipc::cancel_waiters_for(slot)` next to the GUI auto-release (`engine.rs:1653`) — every task-exit path funnels through `destroy`, so a killed callee can never strand a blocked caller |
| Name resolution | `kernel/src/shell/commands/tasks.rs` path | Apps are addressed by the task name they were spawned with (`task-run <name>`), matching `tasks`/`ps` output |
| Example apps | `userland/ipc_srv/`, `userland/ipc_cli/` (new) | WAT (follows `hello`/`fib`), built by `tools/wasm-pack.sh` |
| Tests | `wasm-test/tests/ipc.rs` (new), `wasm-test/tests/qemu.rs` | Host-side unit tests of the pure core; QEMU E2E for the full path |

### Message flow

```
 task A (caller)                          kernel                          task B (callee, server loop)
 ───────────────                          ──────                          ───────────────────────────
 ipc.call("B","add",&args,2,timeout)
   copy names+args from A's mem  ──────►  MAILBOX[B].req_valid = true
   BLOCKED[A] = {callee:B, deadline}      BLOCKED[A].blocked = true
   task_context_switch (as yield)  ─►     task A leaves the run queue
                                          (is_task_runnable(A) == false)
                                         ┌─ scheduler keeps stepping B ──►  B's main loop:
                                         │                                  ipc.recv() → 1
                                         │                                  ipc.arg(0/1), ipc.func_name
                                         │                                  call $add  (plain wasm call)
                                         │                                  ipc.respond(result)
                                         └◄  MAILBOX[B] cleared
                                             BLOCKED[A] = {status:Ok, result}
                                             A runnable again
 ipc.call resumes on A's fiber ◄────────  next task_step(A)
   returns result i64, sets last status
```

The fiber switch inside `ipc.call` is **the same mechanism as `host_yield`**
(`engine.rs:464`): the task's native stack — interpreter frames, JIT frames,
everything — freezes and resumes transparently inside the host fn. No new
execution model is introduced; a blocked task is simply "not runnable until
the kernel says so", exactly like `Sleeping`.

### Why not the alternatives

| Alternative | Why not |
|---|---|
| **Synchronous nested execution** — run B's `Interpreter` directly on A's stack from inside a host fn | Mechanically tempting (B's state lives in its pool slot, and a yield mid-nested-call freezes the whole chain), but it **corrupts B if B is a live task suspended inside its own main loop**: B's saved fiber frames would later resume into an interpreter A reset and reused. Only safe for cold/stateless callees, which rules out the server pattern this epic is for. Also needs cycle/depth guards on every hop. |
| **Async messages only** (`ipc_send`/`ipc_recv`, no blocking) | Zero scheduler change, but pushes request/response correlation onto every app and makes "call a function and use the result" awkward. The blocking RPC below is built on the same mailbox; async stays available by simply never blocking (timeout ≤ 0 semantics + `recv`). |
| **Shared memory / exported code-pointer trampoline** (caller JIT-calls callee's compiled export directly) | Crosses the isolation boundary this kernel is built on: callee code is compiled/interpreted against *its own* `mem` and JIT context; a direct call would execute callee code against caller memory. Far more invasive, no payoff at `MAX_INSTANCES = 2`. |

---

## New kernel API

### Host functions (new `"ipc"` namespace, registered in `init_host_fns`)

ABI follows the existing convention (`interp.rs:174`): args are popped from
the caller's `vstack` as `i64`, results pushed as `i64`; strings/arrays are
passed as `(ptr, len)` into the **caller's** linear memory and bounds-checked
against `mem.len()` before the kernel copies anything.

#### Caller side

| Name | Signature | Behaviour |
|---|---|---|
| `"ipc"` `"call"` | `(param i32 i32 i32 i32 i32 i32 i32) → i64` | `(callee_name_ptr, callee_name_len, func_name_ptr, func_name_len, args_ptr, argc, timeout_ms)`. Blocking RPC. Returns the callee's response as `i64`; returns a negative error code on failure (see below) and records it for `status`. `timeout_ms ≤ 0` blocks forever; `> 0` sets a PIT deadline (`ticks + ms + 1`, the `sleep_ms` slack convention, `engine.rs:473`). |
| `"ipc"` `"status"` | `() → i32` | Last `call`'s status for this slot: `0` = ok, negative = error code. Disambiguates a legitimately-negative result. |

**Error codes** (returned by `call`, mirrored by `status`):

| Code | Meaning |
|---|---|
| `-1` | no task with that name |
| `-2` | self-call (callee name resolves to the caller) |
| `-3` | timeout (deadline elapsed before a response) |
| `-4` | callee task died during the call |
| `-5` | callee mailbox busy (one outstanding request per callee) |
| `-6` | bad pointer/length (name or args out of caller memory bounds) |
| `-7` | `argc > MAX_IPC_ARGS` (8) |
| `-8` | function not exported by the callee module |
| `-9` | call cycle detected (Sprint 2: blocked-chain walk rejects A→B→A before it can wedge both tasks) |
| `-10` | `ipc.call` from a foreground `run` context (added in Sprint 0 — only registered tasks can block; see work log § "Deviation") |

#### Callee side (non-blocking, poll in the main loop — the `net.recv` pattern)

| Name | Signature | Behaviour |
|---|---|---|
| `"ipc"` `"recv"` | `() → i32` | `1` if a request is pending for this task, `0` if none. Peek; does not consume. |
| `"ipc"` `"argc"` | `() → i32` | Arg count of the pending request (`0` if none). |
| `"ipc"` `"arg"` | `(param i32) → i32` | Arg `i` of the pending request (`0` if out of range). Reads this task's own mailbox only. |
| `"ipc"` `"func_name"` | `(param i32 i32) → i32` | Copy the pending request's function name into callee memory `(dst, cap)`; returns bytes copied, `-1` if none. Identity for dispatch is the **name**, not a numeric id — robust against module edits (export indices shift when source changes). |
| `"ipc"` `"respond"` | `(param i64) → i32` | Complete the pending request with `result`; clears the mailbox, unblocks the caller (`BLOCKED[caller].blocked = false`, status `Ok`). `0` on success, `-1` if no request is pending. |

All seven read/write **only the current task's slot** (`CURRENT_TASK_SLOT`)
or the explicitly-targeted callee mailbox — ownership is implicit, matching
how `gui_acquire`/`mouse_state` are scoped (`engine.rs:1018`).

### Kernel-internal structures (`wasm/ipc.rs`)

```rust
pub const MAX_IPC_ARGS: usize = 8;   // mirrors task.rs MAX_TASK_ARGS
pub const MAX_IPC_NAME: usize = 32;  // mirrors task.rs MAX_NAME

pub struct IpcMailbox {              // one per pool slot, keyed by instance handle
    req_valid:   bool,               // callee sees a pending request
    caller_slot: usize,              // pool slot of the blocked caller
    func_name:   [u8; MAX_IPC_NAME], func_len:   usize,
    args:        [i32; MAX_IPC_ARGS], argc:      usize,
    // response, read by the caller when it resumes:
    result:      i64,
    status:      i32,                // 0 ok, negative error code
}

pub struct IpcBlocked {              // one per pool slot, keyed by CURRENT_TASK_SLOT
    blocked:     bool,               // task is out of the run queue
    callee_slot: usize,
    deadline:    u64,                // u64::MAX = block forever
    status:      i32,                // filled on unblock; also the last `status()` value
    result:      i64,
}
```

The pure core (all transitions: `submit`, `respond`, `expire(now)`,
`cancel_waiters(slot)`, arg/name accessors) takes `now: u64` and returns
status changes instead of touching PIT or the task queue — that coupling
lives in thin wrappers in `engine.rs` / `scheduler.rs` / `task.rs`, so the
core is host-side unit-testable with zero kernel stubs (the pattern
`wasm-test/tests/mouse.rs` uses for `drivers/mouse.rs`).

### Integration points (existing code touched)

| Where | Change |
|---|---|
| `engine.rs::init_host_fns` (`engine.rs:1313`) | register the 7 `ipc.*` fns (registry 47 → 54; `MAX_HOST_FUNCS = 64` headroom kept) |
| `engine.rs::destroy` (`engine.rs:1653`) | `ipc::cancel_waiters_for(handle)` beside the GUI auto-release: unblock callers blocked on the dead slot with `-4`, clear the dead slot's own `BLOCKED` record and stale mailbox |
| `engine.rs` host fns | `ipc_call` does the request copy + fast-path error checks, then the `host_yield`-style switch (`FIBER_DONE = false; task_context_switch(TASK_RSP[CURRENT_TASK_SLOT], ENGINE_RSP)`); on resume, drains `BLOCKED[slot]` and pushes the result |
| `task.rs` | `is_task_runnable` (`task.rs:235`) also requires the slot not IPC-blocked; new `find_by_name(&str) -> Option<usize>` + `instance_of(id) -> Option<usize>` over `TASK_QUEUE` (`task.rs:82`) |
| `scheduler.rs::run` | `crate::wasm::ipc::pump()` next to `mouse::pump()` — deadline expiry → unblock with `-3` |
| `shell/commands/` (Sprint 2) | `ipc` / `ipc dump` — mailboxes + blocked table (follows `tasks.rs` / `ps`) |

**Function-name validation:** at request time the kernel resolves
`func_name` against the callee module's exports (`loader::find_export` on
`load(POOL[callee].bytes)` — the same re-parse `start_task` already does at
`engine.rs:1722`); unknown → `-8` *before* blocking, so the callee never sees
a request it can't dispatch. (Later optimization: cache the parsed `Module`
in `Instance` instead of re-parsing per call.)

### What is deliberately NOT touched

- **JIT** — host fns are plain fn pointers called through the same path as
  `env.yield`; the yield-style fiber switch inside a host fn is already
  proven under JIT (the NES/WM epics). No JIT work.
- **Preemption watchdog** — a blocked task is never stepped, so
  `QUANTUM_TICKS` doesn't apply to it; the caller simply waits for
  respond/timeout/death. The callee (if it's a server) keeps yielding through
  its loop, and the shell always gets its turn — the system can't wedge.
- **`engine::run` / foreground instances** — the `run` shell command
  executes to completion synchronously and is not addressable by name; only
  `task-run` tasks are IPC peers.

---

## Userland API

WAT apps import directly (Rust userland crates — e.g. `userland/wm` — can use
the same imports via `extern "C"`):

```wat
(import "ipc" "call"     (func $ipc_call (param i32 i32 i32 i32 i32 i32 i32) (result i64)))
(import "ipc" "status"   (func $ipc_status (result i32)))
(import "ipc" "recv"     (func $ipc_recv (result i32)))
(import "ipc" "argc"     (func $ipc_argc (result i32)))
(import "ipc" "arg"      (func $ipc_arg (param i32) (result i32)))
(import "ipc" "func_name" (func $ipc_func_name (param i32 i32) (result i32)))
(import "ipc" "respond"  (func $ipc_respond (param i64) (result i32)))
```

### `userland/ipc_srv` — the callee (server pattern)

A "math service": fixed exports `add`, `sub`, `mul`, `fib`; main loop polls
and dispatches on the requested **name** (copied via `func_name` into a
scratch buffer, compared byte-wise), responds, yields:

```wat
(func (export "main")
  (loop $poll
    (if (call $ipc_recv)
      (then
        ;; copy requested name into scratch, compare against "add"/"sub"/"mul"/"fib"
        ;; on match: read args via $ipc_arg, run the internal call, respond
        (call $ipc_respond (call $dispatch))
      )
    )
    (call $env_yield)          ;; server sleeps nicely between polls
    (br $poll)))
```

In-module golden selftest (repo convention — nes frame-12 checksum, wm
selftest): `task-run ipc_srv 1` runs the dispatch table against known
vectors (`add(3,4)=7`, `fib(10)=55`, …) and prints PASS/FAIL, so the service
verifies itself without a caller.

### `userland/ipc_cli` — the caller

```wat
(func (export "main")
  ;; write "ipc_srv\0" and "add\0" + args [3, 4] into memory
  ;; r = ipc.call(srv_name, 7, add_name, 3, args_ptr, 2, 1000)
  ;; if r < 0: print "ipc error " + status ; else print r
)
```

`task-run ipc_cli` prints `7`; `task-run ipc_cli 1` runs the error-path demo
(unknown callee → `-1`, timeout → `-3` via a srv hang mode, …).

---

## Sprints

### Sprint 0 — Kernel IPC core ✅ (2026-12-10)

**Deliverables:**
- [x] `kernel/src/wasm/ipc.rs` — mailbox + blocked state, pure transitions
      (`submit`/`respond`/`expire`/`cancel_waiters`/accessors), `now`-parameterised
- [x] 7 host fns registered under `"ipc"`; `ipc.call` fast-path errors return
      without switching; slow path blocks via the `host_yield` fiber switch
- [x] `task.rs`: blocked-aware `is_task_runnable`, `find_by_name`, `instance_of`
      (+ `is_task_slot` for the `-10` foreground guard, added during Sprint 0)
- [x] `scheduler.rs`: `ipc::pump()` deadline expiry
- [x] `engine.rs::destroy`: `cancel_waiters_for` (death → `-4` unblocks)
- [x] `wasm-test/tests/ipc.rs` — unit tests of the pure core: submit/read/arg
      bounds, busy rejection, respond→unblock, deadline expiry, cancel_waiters
      (blocked-caller, dead-callee, self), name-buffer clamping

**Success:** `cd wasm-test && cargo test ipc` green (20/20); kernel boots and
full suites green (qemu 9/9, userland 9, mouse 6, keyboard 7, i32_ops 10,
wm_core 37); registry 54/64.

### Sprint 1 — Userland service + client ✅ (2026-12-10)

**Deliverables:**
- [x] `userland/ipc_srv/ipc_srv.wat` — math service (add/sub/mul/fib), poll
      loop, name dispatch, in-module selftest (`task-run ipc_srv 1`)
      (+ hang mode `2` for the timeout/death demos)
- [x] `userland/ipc_cli/ipc_cli.wat` — happy-path call + error demo mode
      (`1`) + timeout/death demo mode (`2`)
- [x] Built via `tools/wasm-pack.sh`; demo transcript in the work log
- [x] *Added during the sprint (kernel):* entry-arg zero-padding in
      `start_task`, and **JIT multi-module context isolation** (per-slot
      `JitCtx` snapshots + per-task `JIT_HOST_VSP`/`JIT_HOST_STATUS`) —
      two concurrently live JIT modules contaminated each other's dispatch
      tables and host-call state; see the work log § "Deviation 2"

**Success:** ✅ all demonstrated under QEMU — cli prints `7`/`5`/`42`/`55`/
`6765` against a live srv; srv selftest PASSes; killing srv while cli is
blocked unblocks cli with `-4`; shell stays responsive throughout; full
regression green (98 tests incl. 9 QEMU E2E).

### Sprint 2 — E2E, hardening, docs

**Deliverables:**
- [x] `wasm-test/tests/qemu.rs::qemu_test_ipc` — full path + error matrix:
      happy (`7`), unknown callee (`-1`), self-call (`-2`), timeout (`-3`,
      srv hang mode + short deadline), callee death (`-4`, `task-kill`
      mid-call), busy (`-5`).  *Deviation: the plan's "two cli's racing one
      srv" can't exist with the 2-slot pool, and a timed-out caller that
      exits has its request swept by its own `destroy` — so busy is
      demonstrated with a new `ipc_cli 3` mode: after the timeout the still
      **alive** caller resubmits and gets `-5` (the same kernel path), while
      a live `ipc dump` inside its sleep window shows the stale request.*
- [x] Cycle detection: blocked-chain walk at block time → `-9` (A→B→A can no
      longer wedge both tasks).  Implemented as `IpcState::would_cycle`,
      called from `submit` before arming the block; unit-tested at the core
      level (the engine fast path it rejects through is the one every other
      pre-block error already uses).
- [x] `ipc` shell command (`ipc dump`): per-slot mailbox + blocked table
      (`kernel/src/shell/commands/ipc.rs` + `engine::instance_name` +
      `IpcState::dump`)
- [x] Docs: `architecture.md` § "IPC (`wasm/ipc.rs`)" + Host Interface table;
      `AGENTS.md` ipc host-fn table + registry count + epic status;
      `docs/ipc_work.md` work log

**Success:** ✅ all E2E cases green (`qemu_test_ipc` drives the whole matrix
in one session, including a live `ipc dump` assertion twice); regression
sweep green — 103 tests (ipc 24, qemu E2E 10, userland 9, mouse 6, keyboard
7, i32_ops 10, wm_core 37); docs landed.

---

## Testing strategy

| Layer | Where | What |
|---|---|---|
| Unit (host) | `wasm-test/tests/ipc.rs` | Pure mailbox core via `#[path]` include — every transition + error code, no QEMU needed |
| Integration (host) | existing `userland.rs` | cli/srv .wasm still load & run standalone (imports resolve) |
| E2E (QEMU) | `qemu.rs` | The full cross-task path + error matrix, following the `httpd` test's spawn→assert→kill pattern |
| In-module | `ipc_srv` selftest | Golden dispatch vectors asserted inside the service (nes/wm convention) |

## Risks & mitigations

| Risk | Mitigation |
|---|---|
| Deadlock (A blocks on B while B blocks on A) | `timeout_ms` in every demo/test; Sprint 2 cycle walk (`-9`) makes the 2-slot case impossible to wedge |
| One outstanding request per callee | `-5` busy is explicit; with `MAX_INSTANCES = 2` the window is tiny; a request queue is a documented future sprint |
| Caller killed while blocked | `destroy` clears the slot's own `BLOCKED` record (same funnel as GUI auto-release) |
| Callee exits instead of serving | `destroy` → waiters get `-4`; cli error path prints it — no silent hang |
| String/arg copies out of bounds | every `(ptr, len)` checked against the caller's `mem.len()` before copy (`-6`) |
| Registry pressure | 54/64 after this epic; `MAX_HOST_FUNCS` bump deferred unless needed |
| Negative results vs error codes | `ipc.status()` disambiguates (the `net.status` precedent) |

## Future work (out of scope)

- Request queues / multiple outstanding calls per callee
- Caller identity in the mailbox (per-caller state, auth-style services)
- Parsed-`Module` caching in `Instance` (kills the per-call re-parse)
- IPC over the `net` stack for host↔guest tooling (separate epic)