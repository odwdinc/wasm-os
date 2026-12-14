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