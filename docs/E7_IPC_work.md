# E7 — IPC & Mailbox Enhancements · work log

Plan: [E7_IPC_Enhancements_Agile_plan.md](E7_IPC_Enhancements_Agile_plan.md).
Companion epic: [E4 — Window Server & Client SDK](E4_Window_Server_SDK_Agile_plan.md)
(a multi-app window server wants exactly the substrate this epic adds).

---

## Sprint 1 — Request queues (2026-12-14)

**Done.** Item 7.1. A callee mailbox is now a FIFO queue instead of a single
slot, so several callers can have a request in flight to one service.

### What changed

`kernel/src/wasm/ipc.rs` — the pure state machine:

- `IpcMailbox` (one request + a dead `result`/`status` pair) → **`IpcRequest`**
  (the request alone) inside a new **`IpcQueue`** (`reqs: [IpcRequest;
  MAX_IPC_QUEUE]`, `len`).  `MAX_IPC_QUEUE = 4`.
- `submit` pushes at the tail; `ERR_BUSY` (-5) now means *queue full*, not "one
  request outstanding".
- `recv_pending` / `argc` / `arg` / `copy_func_name` read the **head**;
  `respond` answers the head and pops it, so the next request is the next one to
  serve.  **The host-fn ABI is unchanged** — no userland edit was needed for the
  happy path.
- `cancel_waiters` sweeps a dead caller's request from *every* queue
  (`IpcQueue::remove_caller`), not just the head, and still clears the dead
  slot's own queue.
- `SlotDump` gains `queued`; `ipc dump` prints `mailbox: N queued, head from
  slot …`.

Two deletions came with it: `IpcMailbox.result` and `.status` were **write-only**
(`respond` copies the payload straight into the caller's blocked record; the
`ipc dump` "mailbox status" its doc comment claimed was never read).  They went
with the struct rather than being carried into the queue entry.

### Why 4

A blocked caller is not running, so it can never queue a second request — the
queue fills only with *distinct* callers.  4 is a service's realistic
concurrency (a window server answering a few apps at once); the 5th gets -5
rather than unbounded BSS.  Marked `shortcut:` in the source — raise it if a
real service ever reports -5 under load.

### Cycle guard

Unchanged, and still correct.  A queued request adds no hop: its caller is
blocked on the callee, which is exactly the edge `would_cycle` already follows.
A service holding queued requests from A and B that calls A back is caught
(`blocked_on(A)` is the service) — covered by `queue_does_not_defeat_the_cycle_guard`.

### Callers updated

- `userland/ipc_cli/ipc_cli.wat` — mode 3 was the **-5 busy demo** ("timeout,
  then resubmit is rejected").  That premise is gone: the resubmit is now
  *accepted* and queues behind the stale request.  Renamed `$demo_busy` →
  `$demo_queue`, labels `IPC_CLI busy =` / `IPC_CLI BUSY OK` → `IPC_CLI queued =`
  / `IPC_CLI QUEUE OK`.  Against a hang server it now prints `queued = -3`
  (accepted, then times out with the server).
- `kernel/src/shell/commands/ipc.rs` — prints the queue depth.
- `wasm-test/tests/qemu.rs::qemu_test_ipc` — phases 3 and 5 re-asserted for the
  new dump format and the new mode-3 output; **phase 6 added**: two callers
  block on one hang server, `ipc dump` must read `mailbox: 2 queued` with both
  waiters on the same slot, and killing the server releases both with -4.

### Verification

- **Host:** `wasm-test/tests/ipc.rs` 23 → **28 tests, all pass**.  New:
  `second_caller_queues_behind_the_first` (FIFO, each answer to the caller that
  asked), `queue_full_rejects_with_busy`, `dead_caller_is_swept_from_mid_queue`,
  `queue_does_not_defeat_the_cycle_guard`, and
  `timed_out_request_no_longer_blocks_a_resubmit` (replaces the old
  `busy_rejects_resubmit_while_request_outstanding`, which encoded the
  one-request-per-callee rule).  Whole host suite green.
- **Guest (MCP QEMU, KVM):** happy path unchanged (`add = 7 … IPC_CLI OK`);
  two `ipc_cli 2` against `ipc_srv 2` → `mailbox: 2 queued`, both
  `blocked: waiting on slot 0`; killing the server released **both** with
  `IPC_CLI timeout = -4`; mode 3 prints `queued = -3` / `QUEUE OK` with the
  stale request visible at depth 1 during its sleep.
- **Not run:** `wasm-test/tests/qemu.rs` end-to-end.  It spawns QEMU from a
  shell, which this sandbox blocks (`Eof` at spawn) and AGENTS.md forbids —
  the suite has to be run outside the sandbox.  The *scenario* was replayed by
  hand over the MCP serial console instead; the Rust assertions themselves are
  unexercised.

### Left for Sprint 2

A timed-out request still **occupies a queue slot** until served or the caller
dies — withdrawal (7.2) is the next sprint, and the queue makes it more visible
than before (a stale request now costs depth, not just a busy flag).  `ipc dump`
shows it; `ipc_cli` mode 3 demonstrates it.

---

## Sprint 2 — Cancellation & timeout withdrawal (2026-12-14)

**Done.** Item 7.2.  A timeout now *cancels*: `expire` withdraws the request
from the callee's queue instead of leaving it to linger.

### The hazard this sprint had to solve first

Withdrawal is not safe on its own, and the plan's "decide and document the
late-response behavior" is where it hides.  A callee peeks the head, dispatches,
and *then* calls `ipc.respond` — and `respond` answered **whatever is at the
head**.  If the caller's deadline expires while the callee is mid-dispatch (the
preemption watchdog can suspend it there), withdrawal moves the head, and the
callee's late `respond` would pop the **next** caller's request and hand it the
wrong result — silently, which is the one thing this codebase refuses to do.

So requests became **nameable** before they became withdrawable:

- `IpcRequest` carries an `id` (monotonic from `IpcState::next_id`, never 0).
- Each peek — `recv` / `argc` / `arg` / `func_name` — records the head's id in
  `IpcState::peeked[task_slot]`.  Those four accessors went `&self` → `&mut self`
  for it.
- `respond` answers the request the caller **peeked**, by id, wherever it now
  sits; a request that is already gone returns `-1` and touches nothing else.
  `IpcQueue::pop` is gone — `remove_id` replaced it.

**No host-fn signature changed** (`ipc.respond` is still `(param i64) → i32`),
so no userland edit and no registry growth (still 77/96).  The peek is implicit,
keyed on `CURRENT_TASK_SLOT` like the rest of the engine's host state.

One behavioural edge worth knowing: `respond` with **no preceding peek** now
returns `-1` where it used to answer the head.  No userland does that (`ipc_srv`
peeks via `ipc.recv` in its serve loop), and failing loud is the point.

### What changed

- `expire(now)` — two passes (Rust won't lend `&mut blocked` and `&mut mailboxes`
  across one loop): unblock the expired callers, collect `(caller, callee)`, then
  withdraw each request.
- `cancel_waiters` also clears the dead slot's `peeked`.
- `ipc_cli` mode 3: `$demo_queue` → `$demo_retry`, labels
  `IPC_CLI queued =` / `QUEUE OK` → `IPC_CLI retry =` / `RETRY OK`.  Sprint 1's
  version documented "the stale request stays queued"; it is withdrawn now, so
  the demo shows the mailbox *empty* during the client's sleep and the resubmit
  accepted rather than `-5`.
- `qemu_test_ipc` phase 5 re-asserted: the dump during the sleep must read
  `mailbox: idle`, and the retry must be accepted.

### Verification

- **Host:** `tests/ipc.rs` 28 → **30 tests, all pass**.  New:
  `timed_out_request_is_withdrawn`, `withdrawal_frees_a_queue_slot` (four
  timed-out callers do not lock the service), and
  `late_respond_does_not_eat_the_next_callers_request` — the hazard above, as a
  regression.  Existing tests that responded without peeking were updated to a
  `respond_peeked` helper, because skipping the peek is a path no userland takes.
- **Guest (MCP QEMU, KVM):** happy path unchanged; mode 3 prints
  `retry = -3` / `RETRY OK`; during call #2 the mailbox reads **depth 1**, not 2
  — a stale request cannot be swept while its caller lives, so that single
  reading is the withdrawal proof.
- **Not verified:** the `mailbox: idle` assertion in phase 5.  The window is the
  client's 2 s sleep and an agent-driven serial round trip is slower than that,
  so the rig could not land inside it; the *logic* is host-tested and the
  depth-1 reading corroborates it, but that one assertion is unexercised.  The
  `qemu.rs` suite itself still was not run (it spawns QEMU from a shell).

### Left for Sprint 3

Caller identity (7.3) — the request already records `caller_slot`, so exposing it
(`ipc.caller`) is nearly free; what is *not* free is per-caller state or
reply-to-a-specific-caller semantics, which need the request id work this sprint
landed.

---

## Sprint 3 — Caller identity (2026-12-14)

**Done.** Item 7.3.  A service can now tell *who* asked.

### What changed

Sprint 2 left the hard part already in place — every request records
`caller_slot`, and the peek records *which* request a task is looking at.  So
Sprint 3 is mostly exposure:

- `IpcState::peeked_caller(slot)` — the caller of the request this slot peeked,
  found **by id** (the peeked request is no longer necessarily the head), or
  `None` when nothing is peeked or that request has left the queue.  Returning
  `None` on a stale peek is the point: a service can never be handed an identity
  for a caller that is gone.
- `ipc.caller() → i32` — the peeked request's caller pool slot, `-1` if none.
  Registry **77 → 78** (`MAX_HOST_FUNCS = 96`).
- `ipc_srv` now prints `IPC_SRV serving slot N` per request, so the host fn is
  exercised by the demo rather than sitting unexercised — and a service
  announcing whom it serves is the natural place for it.

### Why E4 needs it

A window server's `win.create` has to be attributed to an app: the WM receives a
blocking request and must bind the new window to the task that asked.  There is
no other way to learn that today — `env.task_self` answers the *caller's* own
handle, and nothing reports "who is calling me".

### Verification

- **Host:** `tests/ipc.rs` 30 → **32 tests, all pass**.  New:
  `caller_identity_names_the_peeked_request` (queued-but-unpeeked reads `None`;
  the identity is consumed by `respond`; the next peek names the next caller)
  and `caller_identity_goes_stale_with_the_request` (a withdrawn request leaves
  no stale identity).
- **Guest (MCP QEMU, KVM):** `ipc_srv` + `ipc_cli` prints `IPC_SRV serving slot 1`
  before each of the five results — the host fn is wired and returns the right
  pool slot.
- **Not run:** the `qemu.rs` suite (it spawns QEMU from a shell).  Its
  `expect_literal` calls scan forward and the `ipc dump` regex is anchored, so
  `ipc_srv`'s new per-request line should not disturb it — reasoned, not observed.

### Left for Sprint 4

Module caching (7.4) — `ipc.call` re-parses the callee's module from raw bytes on
every call.  A pure win, and the first item in this epic that is *performance*
rather than semantics.

---

## Sprint 4 — Module caching: **closed by measurement, no code** (2026-12-14)

**Not done — deliberately.** Item 7.4 said to cache the parsed `Module` in
`Instance` and called it *"a pure win"*.  Measured first, as the plan instructed,
and **it is not a win.** The plan's premise fails twice.

### The measurement

`load()` + `find_export()` — exactly what `host_ipc_call` does at
`engine.rs:1783-1788` to validate the export before blocking — over 200 iterations
per module, host-side debug build (the kernel builds `opt-level = 2`, so these
numbers are the *pessimistic* case):

| Module | Size | µs per `load` + `find_export` |
|---|---|---|
| `test.wasm` | 935 413 B | **1.093** |
| `doom.wasm` | 347 757 B | **0.907** |
| `gb.wasm` | 122 156 B | **0.871** |
| `wm.wasm` | 50 929 B | **0.708** |

**The cost is flat in module size** — a 935 KB module parses in barely more time
than a 51 KB one.  That is the decisive number: `load()` scans *section headers*
and `find_export()` walks the *export section*, so both are O(sections + exports),
not O(module).  A cache could not make this meaningfully faster, because the work
being cached is already proportional to something tiny.

### Why there is nothing to cache anyway

`Module` is **zero-allocation**.  Every one of its ten fields is an
`Option<&'a [u8]>` borrowed straight out of the byte buffer, and `loader.rs` says
so at the top of the file: *"No heap allocation is performed."*  So the "re-parse
per call" does **not** leak — unlike the `compile_jit` scratch buffer DE Sprint 5
found walking the bump heap 512 KiB per spawn, there is no monotonic-heap growth
here to reclaim.  The item's implied memory win does not exist.

And a cache would cost more than it saves: `Module<'a>` borrows from
`Instance<'a>::bytes`, so storing one *inside* `Instance` is a self-referential
struct — forbidden by Rust without `unsafe` or an `ouroboros`-style wrapper, on a
path that runs **once per blocking RPC** and currently costs ~1 µs (0.006% of a
16 ms frame).

### What this says about the backlog

Second time an epic plan's stated premise did not survive contact with the code —
E4's *"reuse the IPC mailbox for control **and events**"* was the other
([E4_Window_server_protocol.md](E4_Window_server_protocol.md) §0).  Worth
measuring before building for the rest of the deferred items.

---

## Sprint 5 — the cycle guard, exercised end-to-end (item 7.7)

The A→B→A deadlock guard had host-side unit tests (`IpcState::would_cycle`) and
no end-to-end exercise. It is a guard against a *permanent* hang — two tasks
each blocked on the other, and with no deadline neither can time out — so it is
worth more than most coverage gaps.

### What was built

Two pieces, no kernel change:

- **`userland/ipc_cycle/ipc_cycle.wat`** — the callee that calls back. It polls
  for a request, and while the caller is still blocked on it, issues an
  `ipc.call` *back into the caller*. Then it responds, so the caller unwinds.
- **`ipc_cli` mode 4** — the blocked caller. Calls `ipc_cycle.wasm`'s `ping` and
  blocks.

`qemu_test_ipc` asserts `IPC_CYCLE callback = -9` → `IPC_CYCLE PASS` →
`IPC_CLI cycle = 0` → both tasks gone without a kill. The last part is the
"no deadlock" half: they unwind on their own.

### The obstacle dissolved

The plan said the shape was unreachable because "`ipc_cli` calls, and its callee
name is fixed." A **fixed name is exactly what makes the callback possible** —
the callee calls `"ipc_cli.wasm"` by name with no coordination. Two apps, not
the three the plan suggested.

### Two things worth recording

**The `-8` check runs before the guard.** `host_ipc_call` validates the callee's
export *before* calling `ipc::submit`, where the cycle guard lives
(`kernel/src/wasm/engine.rs`). So a callback to a name the callee does not
export fails `-8` and never reaches `-9` — the test would have silently asserted
the wrong thing while looking like it passed. The fixture therefore calls
`ipc_cli`'s `main`, its one real export; nothing is ever dispatched, since the
call is rejected at submit.

**A WAT control-flow bug cost three debug cycles.** The fixture's poll loop did
`(br $got_request)` out of an inner block with the NO_REQUEST print immediately
after it — but a `br` to that block *lands on the following instruction*, so the
success path fell straight into the failure branch and every run printed
NO_REQUEST. Two symptoms pointed away from it: the run looked like a timing
race, and the caller reported `-4` (callee died) because the fixture exited
instantly. Restructured to one block plus a tested flag, which cannot be got
wrong. Lesson: in WAT, prefer `block` + flag over nested `br` when the branches
converge.

Also worth noting the fixture now distinguishes **NO_REQUEST** from **FAIL** —
the original single FAIL label made "the caller never started" indistinguishable
from "the guard returned the wrong code", which is precisely the confusion the
first two runs produced.

### Verification (MCP QEMU, KVM)

`IPC_CYCLE callback = -9`, `IPC_CYCLE PASS`, `IPC_CLI cycle = 0`, `IPC_CLI CYCLE
OK`, and `tasks` → `(no tasks)` unprompted. Regression-checked the modes I
touched: `ipc_cli` happy path (add 7, sub 5, mul 42, fib(10) 55, fib(20) 6765)
and the error matrix (`-1 -2 -7 -6`, `ERRORS OK`) both unchanged. Host suite
118/118.

---

### What is left in this epic

- **7.5** IPC over the `net` stack (optional, larger — decide if it belongs here).
- **7.6** First-class async send/recv (optional).
- **7.8** `MAX_IPC_ARGS` / `MAX_IPC_NAME` not configurable.
- **7.9** Foreground `run` modules excluded from IPC — by design.

Sprints 1–3 are the ones E4 needed, and they are done. Sprint 5 closed 7.7.