# Deferred Work Index — Next Epics, Sorted by Priority

> **Generated 2026-12-11** by a full-documentation audit of every plan and work
> log in this repo (`AGENTS.md`, `README.md`, `CONTRIBUTING.md`, and all 12
> docs under `docs/`). It collects everything the completed epics **deferred,
> skipped, marked out-of-scope, left as an unmet stretch goal, or recorded as
> an open/unverified item** — and sorts that backlog into proposed new epics by
> priority.
>
> Each epic below has its own plan document (`E1_…` … `E8_…`). This index is the
> map; the epic docs are the territory. Item counts are approximate and each
> item carries a source reference (`file:line`) so it can be traced back to the
> sentence that deferred it.

---

## How this was built

Every doc was read in full and searched for the deferral vocabulary the project
actually uses — not just the obvious `TODO`/`FIXME` (which are rare here), but
the phrases this codebase really defers with: *"out of scope (later epics)"*,
*"future work"*, *"stretch"*, *"deliberately not done"*, *"left open"*,
*"still open (same bug class)"*, *"not wired"*, *"unexercised"*, *"unverified"*,
*"observed once, not reproduced"*, *"manual table"*, *"no-op"*, *"for now"*,
*"a later sprint"*, *"re-check if…"*.

Two caveats carried over from the source docs and honored here:

1. **The sprint plans are historical.** `MVP_Agile_plan.md`,
   `Post_MVP_Agile_plan.md`, and the epic plans record the plan *as written*;
   `README.md` and `architecture.md` describe current behaviour. Where a checked
   box turned out to be stale (e.g. `memory.grow` is no longer a `-1` stub), the
   audit re-checked the code before listing the item. Items already resolved in
   a later sprint are **not** listed as open.
2. **Some "gaps" are deliberate design, not debt.** The project is explicitly
   *"a research system, not a production OS"* (`CONTRIBUTING.md:11`) and
   *"Not trying to: replicate Linux / support POSIX / be production-ready"*
   (`CONTRIBUTING.md:273`). Those umbrella decisions are noted where relevant
   but are not treated as defects to fix.

---

## The backlog at a glance

| # | Epic | Priority | Theme | ~Items | Consolidates deferred work from |
|---|------|----------|-------|-------|--------------------------------|
| E1 | [JIT & Runtime Correctness Hardening](E1_JIT_Correctness_Agile_plan.md) | **P0** | correctness foundation | 15 | JIT epic, gb-wasm/doom bring-up, DE Sprint 0/5, MVP backlog |
| E2 | [Input & Playability](E2_Input_Playability_Agile_plan.md) | **P1** | make the apps usable | 9 | WM Sprint 4, DE Sprint 4, NES/GB/DOOM bring-up |

**E2 restructure (2026-12-11):** the plan now opens with **Sprint 0 — Gamepad host API** (a kernel-side controller-state layer + `env.gamepad_*` fns), and every later sprint consumes that API instead of raw keys (`read_char` scancodes, `input_next` key events) — raw keys stay the shell's and console apps' business. Item 2.9 (gamepad host API) is promoted from "inferred" to the sprint-0 deliverable. **Sprint 0 landed 2026-12-11** (`kernel/src/wasm/gamepad.rs` + `env.gamepad_state`/`gamepad_held`/`gamepad_present`, registry 67 → 70); Sprints 1–4 are the remaining work.
| E3 | [Audio](E3_Audio_Agile_plan.md) | **P1** | a missing sensory dimension | 6 | GB bring-up, WM/DE out-of-scope |
| E4 | [Window Server & Client SDK](E4_Window_Server_SDK_Agile_plan.md) | **P2** | architectural unification | 8 | WM + DE "the big follow-on epic" |
| E5 | [Robustness & Known Issues](E5_Robustness_Known_Issues_Agile_plan.md) | **P2** | fix the open anomalies | 10 | WM Sprint 0–3, DE Sprint 0/4, architecture |
| E6 | [Desktop Completeness](E6_Desktop_Completeness_Agile_plan.md) | **P3** | the feature list | 20 | WM + DE "out of scope (later epics)" |
| E7 | [IPC & Mailbox Enhancements](E7_IPC_Enhancements_Agile_plan.md) | **P3** | RPC depth | 9 | IPC epic "future work (out of scope)" |
| E8 | [WASM Spec & Runtime Completeness](E8_WASM_Runtime_Completeness_Agile_plan.md) | **P4** | the long tail | 12 | MVP backlog, Post-MVP, runtime host-fn stubs |

**Priority key:** P0 = correctness foundation, do first · P1 = high user-visible
value · P2 = architectural / robustness · P3 = features · P4 = long-tail
completeness.

---

## E1 — JIT & Runtime Correctness Hardening · P0

**The single most-repeated open defect in the whole repo.** The JIT's
"silent `return 0`" bug class was only half-fixed: `OP_UNREACHABLE` got a proper
trap, but the zero-divisor guard, the out-of-bounds guard, and `emit_jit_call`'s
NULL-slot path still return a bogus `0` instead of trapping or failing the
module. A module with *any* rejected function silently mis-executes. This is
flagged in five places and is the reason gb-wasm and DOOM diverged during
bring-up.

Headline items:
- Zero-divisor + out-of-bounds JIT guards still emit silent `return 0`
  (`AGENTS.md:135`, `jit_work.md:671`).
- `emit_jit_call` NULL-slot path returns 0; indirect calls into a hole are
  "quieter still" (no diagnostic at all) (`jit_work.md:621`).
- `test.wasm` still rejects 9/470 functions (sub-word `i64` load/store
  `0x8B/0x92/0x93/0xBC/0xBD`) and trips the NULL-slot path at fn idx=106
  (`jit_work.md:652`).
- f32/f64 JIT gap: `trunc_sat` is an empty no-op stub; float arithmetic is never
  JIT-compiled (load/store handled only as opaque bit patterns)
  (`jit_work.md:207`, `:215`, `JIT_Agile_plan.md:137`).
- Memory never reclaimed: bump-heap `dealloc` is a no-op; the 8 MiB JIT buffer is
  never rewound and already hit 84% in one session
  (`de_work.md:742`, `:692`, `architecture.md:392`).
- `sleep_ms(100)` returns after ~0–1 ms — pre-existing bug, only worked around by
  reordering the test suite (`jit_work.md:211`).
- Frame pacing inert under the synchronous `run` path (`AGENTS.md:137`,
  `jit_work.md:686`).
- JIT opcode coverage left as open contributor work; JIT regression tests open
  (`CONTRIBUTING.md:91`, `:94`, `:251`).

→ Full plan: [E1_JIT_Correctness_Agile_plan.md](E1_JIT_Correctness_Agile_plan.md)

---

## E2 — Input & Playability · P1

The flagship apps **render video but cannot be played**. The kernel already has
the plumbing (the WM routes keyboard + mouse to the focused task via
`env.input_push`/`input_next`), but no emulator or game consumes it:

- ~~**NES** runs on `NoInputPoller` — the controller-input mapping is commented
  out entirely (`userland/nes-wasm/src/lib.rs:195`). The "NES keyboard mode
  behind an arg" stretch was deferred and never picked up (`de_work.md:503`).~~
  **Closed by E2 Sprint 1 (2026-12-11):** `nes.wasm` polls the gamepad API
  (`GamepadPoller` → `gamepad_state()`) and `task-run nes.wasm keyboard` makes it
  focus itself for the focused-keyboard path; golden frame-12 exact, START
  advances the title→menu.
- **DOOM** has `// mod input;` commented out — no keyboard/mouse path, so it
  "cannot be played yet" (`AGENTS.md:6`, `userland/doom/src/lib.rs:18`). Demo
  playback (`G_DeferedPlayDemo`) is unverified — six screenshots over ~3 min only
  ever landed on the static pages (`AGENTS.md:147`).
- **Game Boy** joypad is "wired but unexercised" — never tested
  (`AGENTS.md:5`).
- Per-app cursor shapes (resize arrows, I-beam) are out of scope; the cursor is
  always WM-drawn (`de_work.md:518`).
- `input_push` drops on a full queue, so a mouse-move flood can starve keys in an
  app that never polls (`de_work.md:519`).

→ Full plan: [E2_Input_Playability_Agile_plan.md](E2_Input_Playability_Agile_plan.md)

---

## E3 — Audio · P1

The entire sensory dimension is missing, and it needs a kernel driver from
scratch — **no audio code exists anywhere in the kernel** (only a commented
"Optional: beep or ignore" in `kernel/src/shell/input.rs:101`).

- **Game Boy** audio is not implemented; `sound_play` is a no-op stub ("No audio
  device. `rgy` calls this exactly once, from `Apu::new`")
  (`AGENTS.md:5`, `userland/gb-wasm/src/lib.rs:329`).
- **NES** APU audio is absent (the port is video + input-less).
- **DOOM** sound is absent.
- **WM/DE** "sound" is explicitly out of scope
  (`WM_Agile_plan.md:598`, `DE_Agile_plan.md:572`).

→ Full plan: [E3_Audio_Agile_plan.md](E3_Audio_Agile_plan.md)

---

## E4 — Window Server & Client SDK · P2

Both the WM and DE plans name the *same* thing as "the big follow-on epic" /
"the natural *next* epic": a real **app↔WM window protocol** — a client-SDK
window server over IPC (content push, event channels, input methods as exported
functions). Today's windows are kernel-mediated (surfaces, capture rings, input
queues), and GUI apps were attached through a **manual `GUI_APPS` table** —
adding a framebuffer app was a WM source edit. *(That table is now **deleted**;
see the second bullet.)*

- ~~Real app↔WM window protocol / client SDK (`WM_Agile_plan.md:593`,
  `DE_Agile_plan.md:565`).~~ **Spec written, E4 Sprint 1** — see
  [E4_Window_server_protocol.md](E4_Window_server_protocol.md). The protocol is
  three planes (declare / frames / events) over *existing* primitives, and the
  plan's "IPC for control **and events**" is wrong for events: IPC is blocking
  request/response, events are unidirectional and lossy-tolerant. The core needs
  **zero new IPC**; the request plane is specified but deferred.
- ~~`GUI_APPS` is still the manual table; no discovery or auto-attach
  (`de_work.md:749`, `architecture.md:345`).~~ **Retired, E4 Sprint 4** —
  `GUI_APPS` and `gui_native_size` are **deleted**. Apps declare their own window
  (`win_present` + `win_open`) and the WM's `discover_gui` polls `win_list` each
  frame to promote it, so GUI-ness is a property the app declares rather than a
  name the WM looks up. `nes`, `gb` and `doom` all migrated; criterion 4 met.
  Remaining wrinkle: the WM only windows tasks **it spawns**, so an app started
  with `task-run` while the WM runs attaches a surface nobody composites
  (`E4_work.md` § Sprint 4 completion).
- Surface-pool budget question for any app larger than 640×400 (`AGENTS.md:97`).
- Per-task blocking keyboard input (`read_line` semantics inside a task) needs
  the fiber-switch machinery re-applied to keyboard waits
  (`DE_Agile_plan.md:555`, `:569`).

→ Full plan: [E4_Window_Server_SDK_Agile_plan.md](E4_Window_Server_SDK_Agile_plan.md)
→ Protocol spec (Sprint 1): [E4_Window_server_protocol.md](E4_Window_server_protocol.md)

---

## E5 — Robustness & Known Issues · P2

The open anomalies and unresolved bugs the work logs explicitly left on the
table — several marked "observed once, not reproduced" or "worth a look" and
never chased to a root cause:

- **GUI-mode strand after `task-kill`** — observed once, never reproduced, root
  cause unknown; a pre-existing kernel path (`GUI_TASK_SLOT`)
  (`AGENTS.md:105`, `de_work.md:507`).
- **`[mouse] not detected (no aux device / no ack)`** at every boot, while the
  device works — no clean root cause (`de_work.md:148`).
- **Residual i8042 demux race** (stale keyboard byte read as a packet start;
  mouse byte eaten as a scancode) — bounded and self-healing, not fixed
  (`WM_Agile_plan.md:579`, `wm_work.md:84`).
- **QMP `mouse_move repeat=5` mislanding** — not chased; the causal link to the
  reentrancy bug is unverified (`wm_work.md:378`, `:444`).
- **Dead code**: the scheduler's idle `hlt` branch is never reached, and the
  `Ramdisk` block device has no boot-path users (`architecture.md:438`, `:287`).
- **virtio-blk / virtio-net are synchronous** — no interrupt handlers installed
  (`architecture.md:288`).
- **Fiber-stack budget** must be re-checked if the `Interpreter` layout grows;
  critical statics sit below `TASK_STACKS[0]`, so an overflow corrupts
  `HOST_COUNT` first (`AGENTS.md:93`, `de_work.md:90`).

→ Full plan: [E5_Robustness_Known_Issues_Agile_plan.md](E5_Robustness_Known_Issues_Agile_plan.md)

---

## E6 — Desktop Completeness · P3

The WM and DE "out of scope (later epics)" lists, plus the task-manager and
launcher polish the work logs recorded as open. ~20 items, mostly features:

- Clipboard, drag-and-drop between windows, file-manager window, minimized /
  iconified windows, window-layout persistence (`WM_Agile_plan.md:597`,
  `DE_Agile_plan.md:570`).
- Cursor shape changes per app, animations, themes, multiple pointers, and a
  **real compositor** for concurrent screen writers (`DE_Agile_plan.md:572`).
- Fonts beyond the 8×8 kernel FONT; variable-resolution / HiDPI surfaces
  (`DE_Agile_plan.md:574`).
- Keyboard focus routing / text input inside windows; Enter/Esc on dialogs
  (`WM_Agile_plan.md:583`, `:596`).
- Task manager: no sort/filter, no fps readout, static kill-confirm text
  (`de_work.md:752`, `:754`, `:602`).
- **Launch args**: desktop-launched apps get `argc=0`, so `fib`/`arith` show
  `x(0)` from an icon click; the WM-passed-sentinel fix was "left open"
  (`DE_Agile_plan.md:358`, `de_work.md:281`).
- `View ▸ Refresh Icons` was deferred as a "Sprint-5 nicity" and never shipped —
  icons are discovered once at boot (`DE_Agile_plan.md:279`).
- Desktop perf: a full repaint (~16.2 ms) does not fit the 16 ms frame budget, so
  damage-only redraw is a workaround, not a fix (`de_work.md:722`).
- Cosmetic stretch items skipped: 2 px drop shadows, 2×2 dither desktop pattern
  (`WM_Agile_plan.md:344`, `:512`).

→ Full plan: [E6_Desktop_Completeness_Agile_plan.md](E6_Desktop_Completeness_Agile_plan.md)

---

## E7 — IPC & Mailbox Enhancements · P3

The IPC epic closed with an explicit "future work (out of scope)" list, and the
work log repeated it at epic close:

- ~~**Request queues** / multiple outstanding calls per callee — one request per
  callee forever; `-5 busy` for a second caller~~ — **done, E7 Sprint 1**
  (`mailbox: N queued`, FIFO; `-5` now means *queue full*).
  See [E7_IPC_work.md](E7_IPC_work.md).
  (`IPC_Agile_plan.md:356`, `ipc_work.md:46`, `:248`).
- ~~**Timeout ≠ cancellation** — a timed-out request lingers in the callee mailbox
  until served or the caller dies; no withdrawal~~ — **done, E7 Sprint 2**
  (`expire` withdraws it; requests carry an id so a late `respond` cannot eat
  the next caller's request).  See [E7_IPC_work.md](E7_IPC_work.md).
  (`ipc_work.md:42`).
- ~~**Caller identity** in the mailbox (per-caller state, auth-style services)~~
  — **done, E7 Sprint 3** (`ipc.caller` names the peeked request's caller).
  (`IPC_Agile_plan.md:357`).
- ~~**Parsed-`Module` caching** in `Instance`~~ — **dropped, E7 Sprint 4, closed
  by measurement.** `Module` is zero-allocation (all ten fields are borrowed
  slices), so the "re-parse per call" leaks nothing; and `load` + `find_export`
  costs **~1 µs and is flat in module size** (935 KB → 1.09 µs, 51 KB → 0.71 µs),
  i.e. O(sections), not O(module). Caching it needs a self-referential struct for
  a 0.006%-of-a-frame saving. (`IPC_Agile_plan.md:358`, `:188`; measured in
  [E7_IPC_work.md](E7_IPC_work.md) § Sprint 4.)
- **IPC over the `net` stack** for host↔guest tooling — deferred to an unnamed
  "separate epic" (`IPC_Agile_plan.md:359`).
- No dedicated async send/recv API (async is only an accident of `timeout_ms ≤ 0`
  + poll) (`IPC_Agile_plan.md:91`).
- Cycle detection (`-9`) is E2E-unreachable with current userland — unit-tested
  only (`ipc_work.md:225`).
- Hard limits not configurable: `MAX_IPC_ARGS = 8`, `MAX_IPC_NAME = 32`
  (`IPC_Agile_plan.md:144`).
- Foreground `run` modules are permanently excluded from IPC (error `-10`)
  (`IPC_Agile_plan.md:201`).

→ Full plan: [E7_IPC_Enhancements_Agile_plan.md](E7_IPC_Enhancements_Agile_plan.md)

---

## E8 — WASM Spec & Runtime Completeness · P4

The long tail of spec coverage, host-function stubs, and runtime features that
were deferred or left partial:

- JIT opcode-coverage gaps (the reject list) — overlaps E1; framed as open
  contributor work (`CONTRIBUTING.md:91`).
- Sub-word `i64` load/store ops (`0x8B/0x92/0x93/0xBC/0xBD`) — 9 rejected
  (`jit_work.md:652`).
- Bulk memory is partial: `memory.init` only works with `count == 0`; `data.drop`
  is a no-op (`README.md:246`, `wasm-runtime.md:346`).
- Host-function stubs: `fb_present` is a no-op; `set_ip` / `udp_close` always
  return 0 (`README.md:175`, `wasm-runtime.md:106`).
- Loader silently skips unknown sections; `register_host` is silently dropped
  when the registry is full (`wasm-runtime.md:29`, `:58`).
- `fb_blit` silently ignores out-of-bounds blits (`wasm-runtime.md:90`).
- Hardware floating point in the *interpreter* is soft-float only ("simpler but
  slower"); SSE was enabled only for the JIT's codegen (`Post_MVP_Agile_plan.md:56`).
- **True preemptive scheduling** was deferred at MVP — what shipped is
  cooperative scheduling + a 50 ms watchdog (`MVP_Agile_plan.md:317`,
  `README.md:15`).
- Networking test coverage: only TCP is exercised E2E (`httpd`); UDP, DHCP
  renewal, and TCP teardown states are untested (inferred from absence in
  `AGENTS.md:122`).
- License is `TBD` (`README.md:277`).

→ Full plan: [E8_WASM_Runtime_Completeness_Agile_plan.md](E8_WASM_Runtime_Completeness_Agile_plan.md)

---

## Cross-cutting notes

- **The "silent return 0" theme recurs everywhere.** It is not just a JIT bug:
  `fb_blit` silently drops OOB blits, `register_host` silently drops when full,
  the loader silently skips unknown sections, and `set_ip`/`udp_close` always
  return 0. E1 and E8 both touch this "fail-loud instead of fail-silent"
  philosophy; doing E1 first makes E8's remaining stubs easier to reason about.
- **E1 unblocks everything.** Every LLVM-compiled userland module (gb, doom, and
  anything `rustc`-built) is exposed to the silent-0 class until E1 lands. The
  hand-written test modules and nes-wasm don't stress it, which is exactly why it
  went unnoticed (`AGENTS.md:129`).
- **E2 + E3 together "make the games real."** Input and audio are the two
  sensory gaps that turn the video-rendering emulators into playable ones. They
  are largely independent and can run in parallel.
- **E4 is the architectural keystone.** WM and DE both point at it as "the
  natural next epic," and it builds directly on the IPC plumbing (E7) and the
  surface/input machinery. Sequencing it after E1 (correctness) and alongside E7
  (IPC depth) is the natural order.
- **Deliberate design decisions are not debt.** Single-owner GUI mode, the
  bump allocator, fixed 8-window/8-task pools, and the mouse-only milestone are
  recorded design choices. They are listed only where a doc itself flags them as
  a limitation to revisit (e.g. the fiber-stack budget re-check), not as bugs.