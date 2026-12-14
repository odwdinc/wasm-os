# Epic E4 — Window Server & Client SDK (App↔WM Protocol)

> **Status:** In progress — **Sprint 1 (protocol spec) and Sprint 2 (the declare
> plane) complete 2026-12-14**; spec:
> [E4_Window_server_protocol.md](E4_Window_server_protocol.md), work log:
> [E4_work.md](E4_work.md). Sprint 4's WM-side discovery — what actually retires
> `GUI_APPS` — is still ahead.
> (Derived from a deferred-work audit, 2026-12-11.)
> **Priority:** **P2 — architectural unification.**
> **Consolidates deferred work from:** the WM and DE "out of scope (later epics)"
> lists — both name this as *"the big follow-on epic"* / *"the natural next epic."*
> Source index: [Deferred_Work_Index.md](Deferred_Work_Index.md).

---

## Summary

Both the WM and DE plans point at the **same** next step, in the same words:

> *"**App ↔ WM IPC** — real GUIs route window content and events to client apps;
> milestone-1 windows are WM-drawn placeholders. This is the big follow-on epic
> (window server, event channels, client SDK host fns)."* — `WM_Agile_plan.md:593`

> *"**Real app↔WM window protocol** — this epic's windows are kernel-mediated
> (surfaces, capture rings, input queues). A client-SDK window server over IPC
> (content push, event channels, input methods as exported functions) is the
> natural *next* epic and builds directly on this one's plumbing."* —
> `DE_Agile_plan.md:565`

Today the desktop is **kernel-mediated**: the WM owns the screen, apps render
into kernel **surfaces** (`env.win_attach`/`win_blit`/`win_version`), console
output flows through **capture rings** (`env.console_read`), and input arrives via
**queues** (`env.input_push`/`input_next`). There is no *window server* an app can
talk to, no *event channel* protocol, and no *client SDK*. GUI apps are attached
through a **manual `GUI_APPS` table** — adding a framebuffer app is still a WM
source edit (`de_work.md:749`, `architecture.md:345`).

This epic replaces the ad-hoc kernel-mediated wiring with a **real window-server
protocol and a client SDK**, built on the IPC plumbing (E7) and the surface/input
machinery that already exist. It is the architectural keystone that makes the
desktop a platform rather than a demo.

---

## Why P2

- It is the **architectural keystone** both WM and DE plans designate as the next
  epic.
- It **builds directly on existing plumbing** (surfaces, capture rings, input
  queues, IPC mailboxes) — the hard primitives are already proven.
- It is **P2, not P1**, because it is structural rather than user-visible on its
  own; its value compounds as E2/E3/E6 land on top of it.

---

## Deferred items (the backlog)

| # | Item | Source | What's missing | Why it was deferred |
|---|------|--------|----------------|---------------------|
| 4.1 | Real app↔WM window protocol / client SDK | `WM_Agile_plan.md:593`, `DE_Agile_plan.md:565` | No window server, event channels, or client SDK host fns; windows are WM-drawn placeholders | "The big follow-on epic" / "the natural next epic" |
| 4.2 | `GUI_APPS` is a manual table | `de_work.md:749`, `architecture.md:345`, `DE_Agile_plan.md:553` | Adding a framebuffer app requires a WM source edit; no discovery or auto-attach | Sprint 5 shipped a loud-rejection guard, not discovery |
| 4.3 | Surface-pool budget for large apps | `AGENTS.md:97` | Pool is 4 × 640×400×4; "re-check if a bigger app appears" | Bump arena can't reclaim on death; DOOM needs 640×400 |
| 4.4 | Per-task blocking keyboard input | `DE_Agile_plan.md:555`, `:569` | `read_char`/`read_line` in a task still block on the *shell's* queues; no per-task blocking input | Needs the fiber-switch machinery re-applied to keyboard waits — "a documented future sprint" |
| 4.5 | Window content rendered by the app | `WM_Agile_plan.md:593` | Windows are WM-drawn; apps don't own/paint their window content | Kernel-mediated model, milestone-1 scope |
| 4.6 | Event channels / input methods as exported functions | `DE_Agile_plan.md:565` | Input is push-into-a-queue, not an event-channel protocol the app subscribes to | Not previously scoped |
| 4.7 | Content push from app to window | `DE_Agile_plan.md:565` | Apps blit into surfaces; there is no "push this frame as window content" protocol with versioning the WM composites | Surfaces are the mechanism; no higher-level protocol |
| 4.8 | Nested VMs as desktop citizens | `DE_Agile_plan.md:576` | The NES golden path stays a standalone `task-run` demo; windowing it was integration, not a re-architecture | Out of scope per the plan |

---

## Proposed scope

### Sprint 1 — Window-server protocol design ✅ **done 2026-12-14**
→ **[E4_Window_server_protocol.md](E4_Window_server_protocol.md)** is the spec.

- Define the **app↔WM protocol**: how an app declares a window (size, title,
  content type), how it pushes frames (surface write + version bump), how it
  receives events (keyboard, mouse, focus, resize, close), and how it signals
  lifecycle (ready, exited).
- ~~Decide the transport: reuse the **IPC mailbox** (E7) for control/events, and
  the **surface pool** for frame data~~. **Decided: three planes, and the core
  needs no IPC.** The plan's premise was half wrong — IPC is *blocking
  request/response*, which fits neither 60 Hz app→WM frames (already a ~48×
  -cheaper redirected memcpy) nor unidirectional lossy-tolerant WM→app events.
  Frames ride the **surface pool**, events ride the **existing input queues**
  (three new kind codes cost *nothing* in the kernel — `input_push` has no kind
  whitelist), and declaration is three new host fns. The IPC **request** plane is
  specified but deferred, so no blocking call ever enters an app's frame loop.
- Write the protocol down (this doc becomes the spec) and a **client SDK** shape:
  a small userland crate (`userland/wm_sdk` or similar) that apps link, wrapping
  the host fns into ergonomic calls (`win.create`, `win.push_frame`,
  `win.next_event`, `win.close`). — Shape specified in §8; the crate is
  Sprint 3's.

### Sprint 2 — Kernel window-server host fns ✅ **done 2026-12-14**
- ~~Add/reshape host fns so an app can: create/destroy a window, attach a content
  surface, push a frame, poll events, and query focus/resize — replacing the
  current `win_attach`/`win_blit`/`win_version` + `input_push`/`input_next` +
  `console_read` grab-bag with a coherent API.~~
  **Shipped as three *additive* fns, not a replacement** — `win_present`,
  `win_open` (self-attach) and `win_list` — because the spec's three-plane
  design reuses the existing surface pool and input queues rather than
  superseding them. Registry 78 → **81**/96. `win_attach` also gained the
  liveness guard the spec recorded as trap F1. Events arrived as three new kind
  codes on the existing queues (`EV_FOCUS`/`EV_RESIZE`/`EV_CLOSE`), which cost
  **three constants** — `host_input_push` forwards any kind unmodified.
- ~~Keep the existing paths working during migration (the NES/DOOM/GB golden paths
  must not regress).~~ **Verified:** NES golden frame-12 exact
  (`nz=32272 cks=17e70da5`, 157/157, `ops/frame=0`, 16–17 ms/frame), plus
  `SELFTEST PASS`, `DE_SELFTEST PASS`, `DE_PROBE PASS` and a new
  **`WIN_PROBE PASS`** (14 checks).

### Sprint 3 — Client SDK + migrate one app ◐ **measured 2026-12-14, deferred**
- Build the SDK crate; migrate **one** app (suggest `kbdtest` or a new `wmtest`
  probe) to the new protocol end-to-end as the reference implementation.
- Verify events route correctly (focus, resize, close) and frames composite.

**Measured, and the crate is not worth building as specified.** What an app
actually shares today is one function, `declare_window()`, duplicated verbatim
between `nes-wasm` and `gb-wasm` — 13 lines differing only in two size constants
and a log tag. An SDK reduces each to a single call, saving ~12 lines per Rust
app, and **cannot help `doom` at all** (C, reached through its own `extern`
decls in `i_wasm.c`). The plan's wider SDK vision — content push, event channels,
input methods as exported functions — describes a protocol whose request plane is
already deferred and whose event plane has **no producer** (see
[E4_Window_server_protocol.md](E4_Window_server_protocol.md) § Implementation
status): nothing sends `EV_FOCUS`/`EV_RESIZE`/`EV_CLOSE`, so "verify events route
correctly" has nothing to verify.

That leaves a crate wrapping two host calls to save two dozen lines. Revisit when
a *third* consumer appears, or when an app needs the event plane for real — a
resizeable window or a focus-sensitive app. Success criterion 2 ("a client SDK
crate exists and at least one app uses it end-to-end") is **not met** by this
measurement and should be re-scoped rather than satisfied with a wrapper.

### Sprint 4 — Auto-discovery (retire the manual table) ✅ **done 2026-12-14**
- ~~Replace the hardcoded `GUI_APPS` table with **discovery**: the WM attaches a
  surface to any task that declares a window via the new protocol (item 4.2).
  This removes the "adding a framebuffer app is a WM edit" wart.~~
  **Done.** `discover_gui()` polls `win_list` each frame and promotes a task's
  window to GUI when it appears with a surface, so GUI-ness is declared by the
  *app* rather than looked up by name.  All three framebuffer apps migrated
  (`nes` Rust, `gb` Rust, `doom` C) and **`GUI_APPS` + `gui_native_size` are
  deleted** — criterion 4 met: a new GUI app is windowed with no WM source edit.
  Live-verified under KVM by injected PS/2 icon-click: `gb` composites inside a
  window titled `gb` (Nintendo logo → animated POKEMON RED title), `doom` inside
  one titled `doom`, both with the table gone.  WM compiles 87/87 (one fewer
  function — the deleted lookup).
- **Consequence for `qemu_test_de`:** its GUI-stomp check used `nes.wasm` as the
  "unwindowed app" subject, which stopped being true the day nes migrated.  The
  subject is now `userland/test/stomp.wasm`, a fixture that is unwindowed *by
  construction* (it calls `fb_blit` and never declares) rather than by some app's
  current policy.  No shipping module is unwindowed any more, so the guard needs
  a dedicated subject to keep testing anything.
- **Known gap, not this sprint's:** the WM only ever windows tasks *it* spawns
  (`scan_tasks` detects death and syncs the manager; it never opens a window).
  So `task-run nes.wasm` while the WM runs still shows no window — as it always
  did — but the failure mode changed: nes now attaches a surface nobody
  composites (invisible, desktop intact) where the stomp guard used to reject its
  blit loudly.  Closing it means the WM opening a window for an external task,
  which is a design decision for the SDK sprint.
- Resolve the surface-pool budget question (item 4.3): either grow the pool, make
  it on-demand, or define a max content size with a clear error.  **Still open.**

### Sprint 5 — Blocking input (optional, bigger)
- Re-apply the fiber-switch machinery to keyboard waits so a task can
  `read_line`-style **block** on its own input queue instead of polling
  (item 4.4). This is the DE plan's "documented future sprint."

---

## Success criteria

1. ✅ A written app↔WM window protocol spec exists.
2. ✗ **Not met — re-scope rather than satisfy.** A client SDK crate would wrap two
   host calls to save ~12 lines in each of two Rust apps and cannot help the C
   app; measured in Sprint 3 above. The wart it was meant to remove (item 4.2,
   "adding a framebuffer app is a WM edit") is gone by a better route — the app
   declares its own window.
3. ◐ **Half met.** An app can create a window, push frames, and receive
   keyboard/mouse events. `focus`/`resize`/`close` exist in the kernel and are
   queue-protected, but **nothing produces them** — see
   [E4_Window_server_protocol.md](E4_Window_server_protocol.md) § Implementation
   status. No app consumes them either.
4. ✅ `GUI_APPS` is retired — a new GUI app is windowed with **no WM source edit**.
5. ✅ NES/DOOM/GB golden paths green; `qemu_test_de` green (its GUI-stomp subject
   moved to `userland/test/stomp.wasm` when `nes` began declaring its own window).

---

## Dependencies & risks

- **Depends on:** E7 (IPC depth) is a natural companion — the window server's
  control/events ride the mailbox, and E7's request queues / caller identity make
  a multi-app window server tractable. E4 can start with the existing single-slot
  mailbox, but E7's work strengthens it.
- **Depends on (soft):** E1 (correctness) — the SDK and apps are LLVM-compiled, so
  the silent-0 class matters.
- **Risk — don't break the proven paths.** The surface/capture/input machinery is
  tested and fast (the redirected blit is ~48× cheaper than the global path).
  Migrate incrementally; keep `task-run nes.wasm` etc. working throughout.
- **Risk — protocol scope creep.** A full window-server protocol (clipboards,
  drag-and-drop, themes) is E6's territory. Keep E4 to the *core* protocol:
  window lifecycle, frames, events.

---

## Out of scope (for this epic)

- Clipboard, drag-and-drop, file manager, minimize, layout persistence (E6).
- Cursor theming, animations, multiple pointers (E6).
- A real compositor for concurrent screen writers (E6) — this epic keeps the
  single-owner WM model.