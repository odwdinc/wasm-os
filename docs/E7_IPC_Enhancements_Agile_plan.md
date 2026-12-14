# Epic E7 — IPC & Mailbox Enhancements

> **Status:** In progress — **Sprints 1 (request queues), 2 (cancellation &
> timeout withdrawal) and 3 (caller identity) complete 2026-12-14**; Sprint 4
> (module caching) **closed by measurement — no code**; work log:
> [E7_IPC_work.md](E7_IPC_work.md).
> (Derived from a deferred-work audit, 2026-12-11.)
> **Priority:** **P3 — RPC depth.**
> **Consolidates deferred work from:** the IPC epic's "Future work (out of scope)"
> list and its epic close-out. Source index:
> [Deferred_Work_Index.md](Deferred_Work_Index.md).

---

## Summary

The IPC epic (inter-task RPC: a task calls an exported function of another task by
name, blocking in a kernel mailbox) shipped its core and closed with an explicit
**"Future work (out of scope)"** list, which the work log repeated at epic close:

> *"**Epic status:** complete (Sprints 0–2). Future work per the plan: request
> queues, caller identity, more slots."* — `ipc_work.md:248`

Today the mailbox is a **single-slot, anonymous, re-parsing** mechanism: one
outstanding request per callee, no record of *who* called, and the callee module
re-parsed from raw bytes on every call. A timed-out request is **not withdrawn** —
it lingers in the callee mailbox until served or the caller dies ("Timeout ≠
cancellation"). These limits were fine for the two-CLI demos; they become real
constraints as IPC gets used for anything serious (notably the E4 window server).

This epic deepens the RPC substrate: request queues, caller identity, module
caching, cancellation, and an async API. It is P3 on its own but is a **strong
companion to E4** — a multi-app window server wants exactly these features.

---

## Why P3

- The current IPC **works** for its shipped demos; this is depth, not a gap.
- Its value **compounds with E4** (window server) and any multi-app service — so
  it is worth doing, but not before the things that depend on a *working* IPC.
- The items are well-scoped and the core is already pure/unit-tested
  (`ipc.rs`), which makes extension tractable.

---

## Deferred items (the backlog)

| # | Item | Source | What's missing | Why it was deferred |
|---|------|--------|----------------|---------------------|
| 7.1 | ~~Request queues / multiple outstanding calls per callee~~ **done, E7 Sprint 1** | `IPC_Agile_plan.md:356`, `ipc_work.md:46`, `:248` | ~~One request per callee forever; a second caller gets `-5 busy`~~ | "With `MAX_INSTANCES = 2` the window is tiny; a request queue is a documented future sprint" |
| 7.2 | ~~Timeout ≠ cancellation (no withdrawal)~~ **done, E7 Sprint 2** | `ipc_work.md:42` | ~~A timed-out request stays in the callee mailbox until served or the caller dies~~ | Deferred to "future work" |
| 7.3 | ~~Caller identity in the mailbox~~ **done, E7 Sprint 3** | `IPC_Agile_plan.md:357`, `ipc_work.md:248` | ~~Mailboxes don't record who called~~ (`ipc.caller`) | "Future work" |
| 7.4 | ~~Parsed-`Module` caching in `Instance`~~ **dropped, E7 Sprint 4** | `IPC_Agile_plan.md:358`, `:188` | ~~The callee module is re-parsed from raw bytes on every `ipc.call`~~ **Measured: ~1 µs, zero allocation — see § Sprint 4 below. Not worth caching.** | "Later optimization" — consciously left undone; **measurement says leave it undone** |
| 7.5 | IPC over the `net` stack (host↔guest tooling) | `IPC_Agile_plan.md:359` | No network-carried IPC | Deferred to an unnamed "separate epic" |
| 7.6 | Dedicated async send/recv API | `IPC_Agile_plan.md:91` | Async is only an accident of `timeout_ms ≤ 0` + poll; no first-class async API | Async messaging was rejected as the primary model; "stays available by simply never blocking" |
| 7.7 | ~~Cycle detection (`-9`) E2E-unexercised~~ **done, E7 Sprint 5** | `ipc_work.md:225` | ~~The A→B→A cycle guard has never been exercised end-to-end — unit tests only~~ Now asserted E2E by `qemu_test_ipc` via `userland/ipc_cycle` + `ipc_cli 4` | "Not reachable E2E with the current userland (only `ipc_cli` calls, and its callee name is fixed)" — reachable once a fixture calls *back* |
| 7.8 | Hard limits not configurable | `IPC_Agile_plan.md:144` | `MAX_IPC_ARGS = 8`, `MAX_IPC_NAME = 32` are fixed; not extensible without kernel edits | Fixed-size design |
| 7.9 | Foreground `run` modules excluded from IPC | `IPC_Agile_plan.md:201` | `run`-launched modules can never be IPC callees or callers (error `-10`) | Only registered tasks can block safely; a foreground `ipc.call` would freeze the shell |

**Note — already resolved:** the IPC epic's close-out listed "more slots" as
future work, but **DE Sprint 0 already raised `MAX_INSTANCES` from 2 to 8**, so
that specific item is done. The single-slot-mailbox limit (7.1) is the remaining
constraint, not the slot count.

---

## Proposed scope

### Sprint 1 — Request queues (the headline)
- Extend the mailbox from one slot to a **queue** so multiple callers can have
  outstanding requests to the same callee, served in order (or by priority).
- Keep the `-5 busy` path only for a genuinely full queue.
- Update the cycle guard (`would_cycle`) to account for queued requests (the
  `IPC_SLOTS` hop bound is already "belt-and-braces for a future request queue"
  per `ipc_work.md:225`).
- Regression: the `ipc_srv`/`ipc_cli` demos plus a new multi-caller test.

### Sprint 2 — Cancellation & timeout semantics
- Make a **timeout withdraw the request** from the callee mailbox (so a timed-out
  caller doesn't poison the callee), and define what happens to a request whose
  caller dies mid-queue (`destroy` already sweeps the caller's own record — extend
  it to queued requests).
- Decide and document the late-response behavior.

### Sprint 3 — Caller identity
- Record the **caller's pool handle** (and optionally a caller-supplied token) in
  each queued request, so a callee can implement per-caller state / auth-style
  services and reply to a specific caller.
- Expose it to the callee (e.g. an `ipc.caller` host fn).

### Sprint 4 — Module caching ✅ **closed by measurement, no code**
- ~~Cache the **parsed `Module`** in `Instance` so `ipc.call` doesn't re-parse the
  callee's bytes on every request (item 7.4). This is a pure win — measure the
  per-call cost before/after.~~
- **Measured, and it is not a win.** See [E7_IPC_work.md](E7_IPC_work.md)
  § Sprint 4. The premise fails twice: `Module` is **zero-allocation** (every
  field is a borrowed `Option<&'a [u8]>`), so there is no per-call heap leak to
  fix; and `load()` + `find_export()` costs **~1 µs** and is *flat in module
  size* (935 KB → 1.09 µs, 51 KB → 0.71 µs, debug build), i.e. O(sections), not
  O(module). That is 0.006% of one 16 ms frame, on a path that runs once per
  *blocking RPC*. Caching it would also need a self-referential struct
  (`Module<'a>` borrowing `Instance<'a>::bytes`), which Rust forbids without
  unsafe gymnastics. **Dropped.**

### Sprint 5 — Async API & limits (optional)
- Add a first-class **async** send/recv pair (non-blocking submit + poll for
  response) so apps don't have to abuse `timeout_ms ≤ 0` (item 7.6).
- Make `MAX_IPC_ARGS` / `MAX_IPC_NAME` configurable or raise them with a clear
  error (item 7.8).
- ~~Exercise the **cycle guard E2E** with a userland that can construct A→B→A
  (item 7.7) — e.g. a three-app demo.~~ **Done.** `userland/ipc_cycle` plus a new
  `ipc_cli 4` mode construct the shape with two apps, not three: the callee polls
  for the caller's request and then calls *back* into it. Asserted by
  `qemu_test_ipc`. The plan's "callee name is fixed" obstacle dissolved — a fixed
  name is exactly what makes the callback possible. See
  [E7_IPC_work.md](E7_IPC_work.md) § Sprint 5.

### Sprint 6 — IPC over net (optional, larger)
- Scope carrying IPC over the `net` stack for host↔guest tooling (item 7.5). This
  was deferred to an unnamed "separate epic"; decide whether it belongs here or
  in its own epic.

---

## Success criteria

1. Multiple callers can have outstanding requests to one callee (queued, not
   `-5 busy`).
2. A timed-out request is withdrawn; it does not block the callee.
3. A callee can identify its caller and reply to a specific caller.
4. ~~`ipc.call` no longer re-parses the callee module per call (measured).~~
   **Closed by measurement — the re-parse costs ~1 µs and allocates nothing, so
   there is nothing to win.** See § Sprint 4.
5. The cycle guard is exercised end-to-end by a real userland scenario.
6. Regression sweep green (`qemu_test_ipc`, the error matrix, `ipc dump`).

---

## Dependencies & risks

- **Companion to:** E4 (window server) — a multi-app window server wants request
  queues and caller identity. Sequencing E7 alongside or just before E4 is the
  natural order.
- **Depends on:** nothing blocking. The IPC core is pure and unit-tested
  (`ipc.rs`), so extension is low-risk.
- **Risk — scheduler interaction.** Queued requests and cancellation touch the
  blocked-task scheduler state (`ipc::pump`, deadline expiry); re-verify the
  watchdog and `destroy` funnel still unblock waiters correctly.
- **Risk — scope.** Items 7.5 (IPC over net) and 7.6 (async API) are larger; keep
  them optional and focus on 7.1–7.4, which are the ones E4 actually needs.

---

## Out of scope (for this epic)

- The window-server protocol itself (E4) — this epic provides the substrate.
- Foreground-`run` IPC (7.9) — deliberately excluded by design; revisit only if a
  real need appears.