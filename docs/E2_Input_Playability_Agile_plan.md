# Epic E2 — Input & Playability

> **Status:** Proposed (derived from a deferred-work audit, 2026-12-11).
> **Priority:** **P1 — high user-visible value.**
> **Consolidates deferred work from:** WM Sprint 4, DE Sprint 4, and the
> NES / Game Boy / DOOM bring-ups. Source index:
> [Deferred_Work_Index.md](Deferred_Work_Index.md).

---

## Summary

The flagship apps **render video but cannot be played.** The kernel already has
the full input plumbing — the WM derives who gets keyboard + mouse from the
focused window and pushes **content-local** events into the target task's queue
(`env.input_push`), and any task pops them with `env.input_next` (DE Sprint 4).
But **no emulator or game on disk consumes it.** The only app that reads input is
the `kbdtest` probe, which exists purely to prove the routing path.

Concretely:

- **NES** (`userland/nes-wasm`) runs on `NoInputPoller` — the controller-input
  mapping is commented out line-by-line (`src/lib.rs:195`). The DE plan's "NES
  keyboard mode behind an arg" stretch was deferred and never picked up
  (`de_work.md:503`).
- **DOOM** (`userland/doom`) has `// mod input;` commented out
  (`src/lib.rs:18`) — no keyboard/mouse path at all, so per `AGENTS.md:6` it
  "cannot be played yet." Demo playback (`G_DeferedPlayDemo`) is also unverified:
  six screenshots over ~3 minutes only ever landed on the static
  `TITLEPIC → HELP2 → CREDIT` pages (`AGENTS.md:147`).
- **Game Boy** (`userland/gb-wasm`) has joypad input "wired but unexercised" —
  the plumbing exists but has never been tested (`AGENTS.md:5`).

This epic turns the video demos into **playable** software. It is mostly
userland work (the kernel path is proven), with a small amount of new host API
for gamepad-style input and cursor feedback.

---

## Why P1

- It is the highest **user-visible value** per unit of work: the emulators go
  from "looks alive" to "you can play them."
- The hard part (kernel input routing) is **already done and tested** — this
  epic wires the last mile.
- It is **independent of E3 (audio)** and can run in parallel; both together are
  what makes the games real.

---

## Deferred items (the backlog)

| # | Item | Source | What's missing | Why it was deferred |
|---|------|--------|----------------|---------------------|
| 2.1 | NES controller input | `userland/nes-wasm/src/lib.rs:195` | `NoInputPoller::poll()` returns 0; the keyboard→`stdctl` mapping (UP/DOWN/LEFT/RIGHT/A/B/START/SELECT) is commented out | Bring-up targeted video; the mapping needs an input source wired to `read_char` |
| 2.2 | "NES keyboard mode behind an arg" (stretch) | `de_work.md:503`, `DE_Agile_plan.md:447` | A mode where the focused keyboard drives NES controller bits | "A real feature (input mapping + arg plumbing in nes-wasm) and did not fit alongside the routing work. Left for later." |
| 2.3 | DOOM keyboard/mouse input | `userland/doom/src/lib.rs:18`, `AGENTS.md:6` | `// mod input;` — no input path; the game is unplayable | Port focused on video/JIT bring-up (attract mode) |
| 2.4 | DOOM demo playback unverified | `AGENTS.md:147` | `G_DeferedPlayDemo` never observed working — only static pages captured | No input path; the attract cycle was the only reachable surface |
| 2.5 | GB joypad unexercised | `AGENTS.md:5` | Joypad plumbing exists but has never been tested | Bring-up targeted video only |
| 2.6 | Per-app cursor shapes | `de_work.md:518`, `DE_Agile_plan.md:452` | Cursor is always WM-drawn; no resize arrows / I-beam / app-specific shapes | Explicitly out of scope per the plan |
| 2.7 | `input_push` queue fairness | `de_work.md:519` | A full queue drops the incoming event, so a mouse-move flood can starve keys in an app that never polls | Sprint-0 drop-on-full behavior; "not exercised by any app on disk" |
| 2.8 | No app consumes mouse yet | `de_work.md:517` | Only `kbdtest` reads input; real apps are output-only | No input-reading apps existed at DE close |
| 2.9 | Gamepad / controller host API | (inferred) | Keyboard-only input today; a gamepad-style input host fn would serve the emulators better than raw keys | Not previously scoped |

---

## Proposed scope

### Sprint 1 — NES input (the quickest win)
- Replace `NoInputPoller` with a poller backed by `env.read_char` /
  `env.input_next`, mapping PS/2 scancodes to `stdctl` bits (the commented-out
  mapping at `lib.rs:197` is the starting point).
- Wire the "NES keyboard mode" so a focused NES window's keyboard drives the
  controller (item 2.2). Decide the arg/mode convention (this also exercises the
  **launch-args** gap from E6 — a mode flag needs an arg path).
- Verify live: drive the NES with the WM-routed keyboard (MCP `key_send` or real
  PS/2), assert the game responds, and keep the golden frame-12 checksum green on
  the no-input path.

### Sprint 2 — DOOM input
- Uncomment and implement `mod input` in `userland/doom/src`: map the routed
  keyboard (and optionally mouse) to DOOM's event queue (`I_GetEvent` /
  `sendevents`).
- Wire it through the existing `env.input_next` convention (content-local
  coordinates, per DE Sprint 4).
- Verify: launch DOOM as a task, focus its window, play; then **verify demo
  playback** (`G_DeferedPlayDemo`) actually advances past the static pages —
  capture a screenshot mid-demo to close item 2.4.
- Note: DOOM needs the gitignored `data/doom1.wad` on the FAT disk
  (`AGENTS.md:149`) — supply it before testing.

### Sprint 3 — Game Boy joypad
- Exercise the existing joypad plumbing (item 2.5): route focused keyboard to the
  GB's `rgy` joypad input and verify a game responds.
- Add a host-side or QEMU test so the path is covered (it has never been tested).

### Sprint 4 — Input ergonomics
- **Queue fairness (2.7):** add backpressure or priority so a mouse-move flood
  cannot starve keys (e.g. coalesce mouse moves, or reserve queue capacity for
  key events).
- **Cursor shapes (2.6):** a minimal set — resize arrows at window edges, I-beam
  over text — driven by the WM's existing hit-testing. (Full theming stays in E6.)
- **Gamepad host API (2.9, optional):** if a gamepad-style input source is wanted,
  add an `env` host fn; otherwise keyboard mapping is sufficient for the
  emulators.

---

## Success criteria

1. `nes.wasm` launched as a task responds to the focused window's keyboard
   (D-pad + A/B/Start/Select), with the golden checksum still green on the
   no-input path.
2. `doom.wasm` is playable from its focused window, and demo playback is observed
   advancing (screenshot evidence).
3. `gb.wasm` joypad input is exercised by at least one test.
4. A mouse-move flood no longer starves keyboard events in a polling app.
5. Cursor changes shape over resize edges.
6. Regression sweep green.

---

## Dependencies & risks

- **Depends on:** E1 (correctness) is strongly preferred — a rejected opcode in
  any of these LLVM-compiled apps is a silent divergence. E2 can start before E1
  finishes, but should not be *declared* done until E1's silent-0 class is closed.
- **Depends on (soft):** the launch-args fix (E6, item 6.x) if a mode flag is
  passed as an arg; otherwise keyboard-mode can be a compile-time or
  `args_get`-free convention.
- **Risk — content-local coordinates.** DE Sprint 4 delivers mouse events in
  content-local pixels, not surface-native; an app that renders a surface must
  map them itself (`de_work.md:451`). DOOM/NES render to their own framebuffers,
  so this is mostly moot for them, but any surface-rendering game must handle it.
- **Risk — `run` vs `task-run`.** Input routing requires the app to be a task
  (the WM routes to the *focused* task). Emulators under synchronous `run` won't
  receive routed input; document/verify the `task-run` path.

---

## Out of scope (for this epic)

- Audio (that is E3).
- Cursor theming / animations / multiple pointers (E6).
- New window-manager input features beyond what Sprint 4 shipped.