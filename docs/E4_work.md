# E4 — Window Server & Client SDK · work log

Plan: [E4_Window_Server_SDK_Agile_plan.md](E4_Window_Server_SDK_Agile_plan.md).
Protocol spec: [E4_Window_server_protocol.md](E4_Window_server_protocol.md).
Substrate: E7 Sprints 1–3 (IPC queues, withdrawal, caller identity), DE epic
Sprint 3's surface pool and Sprint 4's input routing.

---

## Sprint 1 — Protocol spec (2026-12-14)

**Done.** The spec is
[E4_Window_server_protocol.md](E4_Window_server_protocol.md). Commit `f84959d`.
No code changed.

The headline is a correction to the plan: *"reuse the IPC mailbox for control
**and events**"* is half wrong. IPC is a *blocking request/response* channel,
which fits neither 60 Hz app→WM frames (already a ~48×-cheaper redirected
memcpy) nor unidirectional, lossy-tolerant WM→app events — the callee would have
to poll for events and the WM would have to block waiting to be called.

So the protocol is **three planes over three existing mechanisms**, and the core
needs **zero new IPC**:

| Plane | Transport | Status at Sprint 1 |
|---|---|---|
| Declare | host fns | new |
| Frames | surface pool | exists, unchanged |
| Events | per-task input queues | exists; 3 new kind codes |
| *Requests* | IPC mailbox | specified, deferred |

Keeping the request plane off the critical path means **no blocking call ever
enters an app's frame loop**, which is the easiest way to deadlock this kernel.

Two traps recorded from mapping the machinery, so nobody designs against them:

- **F1** — `win_attach` did not validate liveness (range-check only, unlike
  `input_focus`/`input_push`).
- **F2** — the `surface.rs` module doc claiming version is "bumped on detach so a
  WM can read final pixels" is **false**; `detach_idx` zeroes it and there are no
  pixels after detach. The WM correctly tracks death with its own `exited` flag.

---

## Sprint 2 — The declare plane (2026-12-14)

**Done.** Registry 78 → **81**/96.

### What changed

**`kernel/src/wasm/engine.rs`** — three host fns:

- **`win_present() → i32`** — `1` if some task holds GUI mode. This is what makes
  an app's *self*-attach safe: attaching with no desktop would redirect
  `fb_blit` into a surface nobody composites, so `task-run nes.wasm` would render
  **nothing at all**. Reads the same `GUI_TASK_SLOT` the GUI-stomp guard uses.
- **`win_open(w, h) → i32`** — self-attach (self from `CURRENT_TASK_SLOT`, like
  `task_self`). `≥ 0` surface index · `-1` no window server or bad dims ·
  `-2` pool full · `-3` not a task slot. The `-3` is the F1 guard applied to
  foreground `run` context.
- **`win_list(dst, cap) → i32`** — 16-byte records
  `handle u32 | surf u32 | native_w u16 | native_h u16`, mirroring `task_list` /
  `fs_list`. Only live tasks appear: a dying task's surface is detached in the
  `destroy` funnel, so it drops out by itself. This is the discovery source that
  retires `GUI_APPS` (Sprint 4).

**`host_win_attach` now validates liveness** (`is_task_slot`), closing **F1**
rather than leaving it recorded. It used to range-check only, so a dead or
never-spawned slot could claim a surface that is never composited *and* never
detached — lost for the boot.

**`kernel/src/wasm/input.rs`** — `EV_FOCUS` 5, `EV_RESIZE` 6, `EV_CLOSE` 7, plus
`is_lifecycle()`. **These cost three constants in the kernel**: `host_input_push`
forwards any `kind` unmodified and `InputState::push` has no whitelist, so the
new kinds needed no ABI work at all.

### The queue-full guarantee (the sprint's real question)

`EV_CLOSE` **could** be silently dropped. The old rule evicted the oldest mouse
*move* and otherwise dropped the incoming event, so a queue saturated with keys
and buttons would lose a close.

`EventQueue::first_evictable` now evicts in priority order: the oldest move
first (its loss is harmless — the cursor position is a latest-wins sample), then
**for a lifecycle event only** the oldest ordinary event. The rule is
one-directional: an ordinary event never sacrifices a lifecycle one, so a key
still cannot evict a pending close. A queue of nothing but lifecycle events still
drops — documented, and unreachable in practice (32 pending focus/resize/close is
not a real state).

Two layers behind `EV_CLOSE`, then: the queue will not drop it, and the WM kills
the task on window close regardless, so an app that ignores the event behaves
exactly as before. The WM's existing `task_list` liveness scan is the third.

### Design choices worth recording

- **Resize is WM-driven.** The WM owns window geometry, computes the new content
  size, updates its own `native_w/h` in the same step, and pushes `EV_RESIZE`;
  the app re-attaches (`SurfaceState::attach` already re-attaches in place and
  returns the same index). No kernel state, no ownership question, no round trip.
  *Content*-driven resize (the app asking for a size) is a **request** and belongs
  on the deferred IPC plane.
- **Close is advisory, not a new responsibility** — see above.
- **No custom title, no content type.** The WM shows the task name today and that
  is adequate; a title needs a string in kernel memory, so it is an additive
  `env.win_title(ptr, len)` later. There is exactly one content type (RGB32).

### Verification

- **Host:** `wasm-test/tests/input.rs` 17 → **22 tests, all pass** (the eviction
  rule is one-directional; a move still wins over lifecycle eviction; the
  all-lifecycle drop is documented). Whole host suite green.
- **Guest (MCP QEMU, KVM):**
  - **`WIN_PROBE PASS`** — 14 checks in the new `userland/test/win_probe.wat`:
    `win_present = 0` with no desktop, **`win_open = -1`** (the guard that keeps
    `task-run nes.wasm` rendering), bad dims refused, live self-attach succeeds,
    out-of-range refused, the `win_list` record names the right task/surface/size
    (`0 / 0 / 64 / 48`), **`win_attach` against a dead handle = -1** (F1 closed),
    and the list is unchanged after the kill.
  - **NES golden frame-12 exact**: `nz=32272 cks=17e70da5`, 157/157 functions,
    `ops/frame=0`, `blit=24–26 µs/f`, 16–17 ms/frame against a 16 ms target.
  - `SELFTEST PASS` (WM, 88/88) and `DE_SELFTEST PASS` — the queue-eviction
    change touches the path the WM's mouse delivery uses.
  - `DE_PROBE PASS` — every DE host fn including the input push/pop path.
- **Not run:** `wasm-test/tests/qemu.rs` end-to-end. It spawns QEMU from a shell,
  which this sandbox blocks (`Eof` at spawn) and AGENTS.md forbids. The
  *scenarios* were replayed by hand over the MCP serial console; the Rust
  assertions themselves are unexercised.

### Scope correction

The spec's §9 listed "the WM side: replace the `GUI_APPS` lookup with a
`win_list` poll" under *Sprint 2*. That conflated Sprint 2 with **Sprint 4**
(auto-discovery), which is where the plan puts it. `GUI_APPS` is **still alive**;
it dies in Sprint 4, when the WM actually consumes `win_list`. Sprint 2
delivers the kernel plane and a probe that proves it.

### Left for Sprint 3 / 4

- **Sprint 3** — the SDK crate (`userland/wm_sdk`, an rlib path-dependency;
  `tools/wasm-pack.sh` builds only `cdylib` subdirs, so it is correctly skipped
  by that loop) and one migrated reference app. `kbdtest` is the suggested
  reference — it already consumes the routed input path.
- **Sprint 4** — the WM consumes `win_list` and `GUI_APPS` (`userland/wm/src/core.rs:873`)
  is retired; the surface-pool budget question (4 × 640×400×4) is settled or
  raised with a clear error.