# E4 — The app↔WM window protocol

> **Status:** Sprint 1 spec written, **Sprint 2 (the declare plane) implemented.**
> Work log: [E4_work.md](E4_work.md). Sprint 4's WM-side discovery — the sprint
> that actually retires `GUI_APPS` — is still ahead.
> Plan: [E4_Window_Server_SDK_Agile_plan.md](E4_Window_Server_SDK_Agile_plan.md).
> Substrate: [E7](E7_IPC_work.md) (Sprints 1–3 landed), DE epic Sprint 3's surface
> pool and Sprint 4's input routing.

---

## 0. The headline, and where it disagrees with the plan

The E4 plan says: *"reuse the **IPC mailbox** (E7) for control/events, and the
**surface pool** for frame data."*

**Half of that is wrong, and it is worth saying before any code is written.**
IPC is a *blocking request/response* channel: the caller blocks in a kernel
mailbox until the callee polls, dispatches and responds. That is the right shape
for "app asks the desktop a question and wants an answer." It is the wrong shape
for two of the three things a window protocol actually needs to do:

- **Frames** flow app→WM at 60 Hz and are already ~48× cheaper as a redirected
  `fb_blit` memcpy than any message path could be. IPC would add a host call, a
  queue slot and a wakeup per frame to move *more slowly*.
- **Events** flow WM→app, unidirectional, and are lossy-tolerant (a dropped mouse
  move is harmless; the cursor position is a latest-wins sample). IPC has no
  direction for that: the callee would have to *poll* for events and the WM would
  have to *block* waiting to be called.

So the protocol is **three planes over three existing mechanisms**, and the core
protocol needs **zero new IPC**:

| Plane | Direction | Transport | Status |
|---|---|---|---|
| **Declare** | app → desktop | host fns (`win_open`, `win_list`) | new, ~3 host fns |
| **Frames** | app → WM | surface pool (`fb_blit` redirect + `win_version`) | **exists, unchanged** |
| **Events** | WM → app | per-task input queues (`input_push` / `input_next`) | **exists**; 3 new kind codes |
| *Requests* | app → WM | IPC mailbox | **deferred** — see §6 |

The IPC mailbox is not wasted: §6 specifies the request plane exactly, and E7's
queue/withdrawal/caller-identity work is what makes it safe. It just is not on
the critical path for E4's success criteria, and keeping it off means **no
blocking call ever appears in an app's frame loop** — which is the single easiest
way to deadlock this kernel.

---

## 1. Why this is mostly a naming exercise

Everything below already exists and is proven. The protocol's contribution is
*rules over existing primitives*, not new machinery:

- **Frames.** `env.win_attach` claims a surface slot; the app's existing
  `env.fb_blit` is silently redirected into it
  (`kernel/src/wasm/engine.rs::host_fb_blit` consults
  `surface::surface_of_task(CURRENT_TASK_SLOT)`); `env.win_version` is the only
  sync primitive. Measured: a 256×240 redirected blit is **19 µs** vs ~910 µs for
  the global path (KVM) — it is a memcpy into BSS.
- **Events.** `env.input_push(handle, kind, a, b)` → a 32-event ring per task;
  `env.input_next()` pops the caller's own, returning
  `(kind << 32) | (a << 16) | b`, and **0 unambiguously means empty** (every kind
  is ≥ 1). Already consumed by `kbdtest`, DOOM's `I_PollInput` and `rgy`.
- **Focus.** `env.input_focus(handle)`; the kernel clears it automatically when
  the focused task dies.
- **Discovery.** `surface::SurfaceState::by_task` is a `[usize; 8]` one-way map.
  It has never been *enumerated* — that is the one genuinely missing primitive.

### The consequence that matters most

**`host_input_push` passes `kind` straight through to `input::push`** — there is
no kind whitelist. So the three new event kinds in §4 cost **nothing in the
kernel**. Only the constants and the SDK need to know about them.

---

## 2. Lifecycle

```
        app                          kernel                       WM
         │                             │                          │
  sdk::open(w,h)                      │                          │
         ├─ win_present()? ──────────►│  1 if GUI mode is owned   │
         │◄──────────── 0 ────────────┤  (no desktop: go global)  │
         │      [no desktop → §5 fallback, done]                  │
         ├─ win_open(w,h) ───────────►│  self-attach surface,     │
         │◄──── surf ≥ 0 ─────────────┤  mark task windowed       │
         │                             │◄───── win_list() ─────────┤  (per frame)
         │                             │──── (handle,surf,w,h) ───►│  creates window
         │                             │                          │
   loop: │                             │                          │
     fb_blit(frame) ─────────────────►│  redirect into surface,   │
         │                             │  version += 1            │
         │                             │◄──── win_version(surf) ───┤  damages on change
         │                             │◄──── win_blit(surf,dst) ───┤  composites
     input_next() ───────────────────►│◄── input_push(h,kind,a,b) │
         │◄──── event ─────────────────┤                          │
```

**Ready** = `win_open` returned a surface index. There is no separate "ready"
handshake: the app is windowed the instant it has a surface, and the WM discovers
it on its next `win_list` poll.

**Exited** = the task is absent from `task_list`. The WM already derives this and
keeps an `exited` flag; **do not use the surface version to detect death** (§7).

---

## 3. The declare plane (new ABI)

Three host fns. Registry 78 → **81** of `MAX_HOST_FUNCS = 96`.

### `env.win_present() → i32`
`1` if GUI mode is currently owned (a window server is present), else `0`.
Reads the same `GUI_TASK_SLOT` / `vga::gui_active()` state the stomp guard uses.

This is what makes self-attaching **safe**: an app that attaches when no desktop
exists would have its `fb_blit` redirected into a surface nobody composites, and
`task-run nes.wasm` would render *nothing*. The SDK probes first.

### `env.win_open(w, h) → i32`
Attach a surface of logical size `w × h` to the **calling** task (self resolved
from `CURRENT_TASK_SLOT`, as `ipc.caller` and `task_self` already do) and mark
the task windowed.

| Returns | Meaning |
|---|---|
| `≥ 0` | surface index; `fb_blit` is now redirected into it |
| `-1` | no GUI mode owned, or bad/oversized dims |
| `-2` | surface pool full (4 slots) |
| `-3` | not a task slot (called from foreground `run` context) |

Fails **loudly** rather than returning a fabricated index — the E1 rule. The
`-3` is the liveness guard that §7/F1 records `win_attach` was missing until
Sprint 2 added it there too.

### `env.win_list(cap) → i32`
Copy up to `cap` records of windowed tasks into caller memory; return the count.
Mirrors `task_list` / `fs_list` exactly (same record-copy shape, same "read-only
snapshot, no mailbox contention" property).

```
record (16 B):  handle: u32 | surf: u32 | native_w: u16 | native_h: u16
```

This is the WM's discovery source and **what retires `GUI_APPS`**.

### Deliberately *not* added
- **A custom title.** The WM shows the task name (≤ 16 chars) today and that is
  adequate. A title needs a string in kernel memory, so it is an additive
  `env.win_title(ptr, len)` later if anyone asks.
- **Content type.** There is exactly one content type (RGB32 pixels). A second
  one is E6's problem.

---

## 4. The event plane (three new kind codes)

Existing: `1` key, `2` mouse move, `3` mouse button, `4` gamepad (global state,
never queued). New:

| Kind | Name | `a` | `b` | Notes |
|---|---|---|---|---|
| `5` | `EV_FOCUS` | 1 gained / 0 lost | 0 | Pushed alongside `input_focus`. Lets an app pause animation or show a caret. |
| `6` | `EV_RESIZE` | content w | content h | WM-driven — see below. |
| `7` | `EV_CLOSE` | 0 | 0 | `a` reserved for a reason code. |

**Coordinates stay content-local** `(0,0)` = top-left of the content area, under
the title bar — the DE Sprint 4 rule, unchanged. An app that renders a kernel
surface maps content-local → native pixels itself; the WM keeps the letterbox
rect for compositing only.

### Resize is WM-driven, and that is a deliberate choice

The WM owns window geometry, so **the WM computes the new content size and pushes
`EV_RESIZE`; it updates its own `native_w/h` in the same step.** The app
re-attaches (`win_open` with the new size — `SurfaceState::attach` already
re-attaches in place and returns the same index). No kernel state, no ownership
question, no round trip.

*Content-driven* resize (the app requests a size, X11 `WM_HINTS` style) is a
**request** and belongs in §6, not here.

### Close is cooperative, with the old path as fallback

On window close the WM pushes `EV_CLOSE` **and still kills the task** on the
existing path. Backwards compatible by construction — this is a notification, not
a new responsibility.

**This is notification-only as written, and an earlier draft here claimed
otherwise.** That draft said "a task that honours `EV_CLOSE` exits cleanly; one
that ignores it is killed exactly as today" — which cannot both be true. If the
WM pushes and kills in the same step the task is destroyed before it is ever
scheduled to drain its queue, so *no* task can honour the event. Honouring it
would need the WM to mark the window closing and defer the kill by at least one
frame, which is machinery the protocol does not specify and no app needs (see the
status note below). Until such a grace period exists, treat `EV_CLOSE` as "the
window is going away".

### One thing to fix when these land

`InputState::push` evicts the oldest **mouse move** when the queue is full (a
move's loss is harmless) and *drops the incoming event* otherwise. That is right
for moves and wrong for `EV_CLOSE`: a dropped close means the window never closes
gracefully. Lifecycle kinds (5/6/7) are rare and must not be lost — make a full
queue evict an *older same-class* event instead. Refinement, not a blocker; noted
so it is not forgotten.

**Done in E4 Sprint 2** (`kernel/src/wasm/input.rs::first_evictable`) — with one
deviation: a lifecycle arrival evicts the oldest *ordinary* event, not an older
same-class one, because a queue of nothing but lifecycle events would otherwise
drop the newcomer. The rule is one-directional (an ordinary event never sacrifices
a lifecycle one). Host tests: `wasm-test/tests/input.rs`, 22/22.

### Implementation status: the event plane has no producer yet

As of E4 Sprint 4 the three lifecycle kinds are **kernel plumbing only**. The
kernel defines them, the queue protects them, and tests pin that — but **nothing
in the system sends one**. `userland/wm/src/lib.rs` pushes exactly two kinds,
`EV_MOUSE_MOVE` (2) and `EV_MOUSE_BUTTON` (3); `EV_FOCUS`/`EV_RESIZE`/`EV_CLOSE`
have no call site anywhere, and no app reads them. So Sprint 2's no-drop rule is
currently guaranteeing delivery of events that are never produced.

Measured before deciding to wire it, and the answer is that **no consumer needs
it today**:

- **`EV_RESIZE`** — resizing a window bound to `nes`/`gb`/`doom` needs nothing
  from the app. The WM owns geometry, the app keeps blitting its fixed native
  size into its surface, and `blit_scaled_nearest` letterboxes the result. A
  consumer would only matter for a *resizeable* app, and none exists.
- **`EV_FOCUS`** — its stated use is pausing animation or showing a caret. None
  of the three emulators pauses when unfocused, and there is no text input.
- **`EV_CLOSE`** — see the contradiction above; as specified it is
  notification-only, and none of the three apps has anything to flush.

Wiring the WM side would be implementing a spec section with no reader. That is
the third epic-plan premise to fail contact with the code (after E4's "IPC for
events" and E7's module caching), so it is recorded here rather than built. The
kernel half stays: it is cheap, tested, and the moment a resizeable or
focus-sensitive app appears the events are waiting.

---

## 5. The no-desktop fallback (what keeps the golden paths alive)

`sdk::open(w, h)` returns:

```rust
pub struct Window { pub attached: bool, pub surf: i32, pub w: i32, pub h: i32 }
```

- `attached == true` → `push_frame` calls `fb_blit`, which the kernel redirects.
- `attached == false` → `push_frame` calls `fb_blit`, which takes the **global**
  path — byte-for-byte today's behaviour.

So `task-run nes.wasm` with no WM running is **unchanged**, which is E4's biggest
stated risk ("don't break the proven paths"). The SDK makes the choice once at
startup instead of every app re-deriving it.

**Known race:** an app launched from a shell while the WM is still acquiring GUI
mode probes `win_present() == 0` and takes the global path, then gets dropped by
the stomp guard. Not fixed here — a WM-spawned app inherits the WM's GUI
ownership before it starts, and the only exposure is a hand-launched app racing
the WM's boot. If it bites, the fix is a re-probe, not a protocol change.

---

## 6. The request plane (specified, deferred)

App→WM calls that want an answer ride the **IPC mailbox**. Specified now so the
protocol is complete; built later, only if an app actually needs one.

- The WM task exports `win_request(func_name_ptr, len, args_ptr, argc) → i64`.
- An app calls `ipc.call("wm", "win_request", …)`.
- **`ipc.caller` attributes the request** — this is exactly what E7 Sprint 3
  landed for, and it is the only way a service can learn who is asking.

Candidate requests, in the order they would earn their place: `win_resize_to`
(content-driven sizing), `win_set_title`, `win_move`, `win_close_request`
(ask politely before `EV_CLOSE`).

**Why deferred, not dropped:** every one of these is a *blocking* call from an
app. The core protocol has none, and keeping it that way is the point.

---

## 7. Invariants and known traps

These are properties of the machinery the protocol is built on. A future sprint
that violates one will produce a silent bug, not a crash.

- **F1 — ~~`win_attach` does not validate liveness.~~ FIXED in Sprint 2.** It
  used to check `task < TASK_SLOTS` only, unlike `input_focus` and `input_push`,
  which both check `is_task_slot` — so a surface could be attached to a dead or
  never-spawned slot, one that is never composited *and* never detached (lost for
  the boot). Harmless in practice because only the WM called it, with live
  handles. `host_win_attach` now validates liveness, and `win_open`'s `-3` is the
  same guard for foreground `run` context. Covered by `win_probe` check 7.
- **F2 — `win_version` is zeroed on detach and reads 0 out of range.** The
  module doc claiming version is "bumped on detach so a WM can read final pixels"
  is **wrong** (`detach_idx` resets it; there are no pixels after detach). The WM
  correctly tracks death with its own `exited` flag. **Do not design against the
  doc comment.** (Worth fixing the comment when the code is next touched.)
- **F3 — Surface buffers use a fixed stride** of `SURF_MAX_W * 4 = 2560` B
  regardless of logical width; `win_blit` hardcodes it. Any change to surface
  geometry must move writer and reader together.
- **F4 — Exactly one mouse producer at a time.** `route_mouse` is inert while GUI
  mode is owned, because absolute-screen and window-local coordinates must never
  mix in one queue. A protocol change that lets two things push mouse events
  breaks this silently.
- **F5 — Capacity cliffs.** 4 surface slots · 8 task slots · 32 events/queue ·
  4 KiB console ring, all compile-time asserted `== MAX_INSTANCES = 8`
  (`engine.rs:1920`). Raising any of these must keep the assert chain honest.
- **F6 — Errors are mostly silent.** An out-of-bounds `fb_blit` pointer returns
  `Ok` doing nothing; `input_push` to a dead handle is `-1`; queue overflow drops.
  The SDK's job is to turn these into something a caller can act on.
- **F7 — Single-core cooperative assumption.** Every `static mut` here is sound
  only because there is one core and no preemption inside a host fn. The version
  counter is the *only* sync; there are no locks across tasks.

---

## 8. SDK shape (Sprint 3's deliverable, specified here)

`userland/wm_sdk` — an **rlib**, zero dependencies, path-dependency of an app's
cdylib. (`tools/wasm-pack.sh` builds only `cdylib` subdirs, so the SDK is
correctly skipped by that loop and pulled in by the app that needs it.)

```rust
// The four calls an app needs. Everything else is the app's business.
pub fn open(w: i32, h: i32) -> Window;   // win_present? → win_open, else global
pub fn push_frame(ptr: i32, w: i32, h: i32);  // fb_blit (redirected or global)
pub fn next_event() -> Event;            // input_next, 0 = none
pub fn close();                          // env.exit
```

`Event` is a `#[repr(C)]` decode of the packed i64, with the kind constants
mirrored from `kernel/src/wasm/input.rs`. **The mirror must be test-guarded** —
that is the established pattern (`wasm-test/tests/wm_core.rs` `#[path]`-includes
`input.rs` and asserts the `EV_MOUSE_*` constants agree; `keyboard_routing.rs`
does the same for key codes). A protocol rename that misses one side is exactly
the silent-failure class this codebase refuses.

Reference app: **`kbdtest`** (it already consumes the routed input path, so it
proves the event plane end-to-end) rather than a new probe.

---

## 9. What Sprint 2 actually has to build

Small, and worth stating plainly so the sprint is not over-scoped:

1. `win_present()` — reads existing GUI-ownership state.
2. `win_open(w, h)` — self-attach **with** the liveness guard F1 demands.
3. `win_list(cap)` — enumerate `surface::by_task`, record-copy shape of
   `task_list`.
4. `EV_FOCUS` / `EV_RESIZE` / `EV_CLOSE` constants in `input.rs` (kernel cost:
   three constants; the push path already accepts any kind).
5. The WM side: replace the `GUI_APPS` lookup with a `win_list` poll; push the
   three new events. **This is where `GUI_APPS` dies** (E4 criterion 4).

No new transport, no new queue, no blocking call, and the NES/DOOM/GB golden
paths are untouched by construction — they never call `win_open`.