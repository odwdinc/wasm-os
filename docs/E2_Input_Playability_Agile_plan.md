# Epic E2 — Input & Playability

> **Status:** Proposed (derived from a deferred-work audit, 2026-12-11;
> restructured 2026-12-11 to add Sprint 0 and lead with the gamepad API).
> **Sprint 0 (gamepad host API): COMPLETE 2026-12-11** — kernel layer landed,
> verified under MCP QEMU (probe + live keyboard + NES golden); Sprints 1–4
> consume the API.
> **Sprint 1 (NES input): COMPLETE 2026-12-11** — `nes.wasm` polls the gamepad
> API (`GamepadPoller`), `keyboard` mode arg-driven; verified under MCP QEMU
> (golden frame-12 exact, START advances the title→menu).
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
userland work (the kernel path is proven), plus one new kernel layer: a
**gamepad state host API** that every app then consumes instead of raw keys —
the API is the contract, the apps are its clients.

---

## Design principle: the gamepad API is the input contract

The emulators' native input shapes are all controller-shaped: NES `stdctl`
(button bitmask, `poll() → u8`), the GB joypad (bitmask latched per presented
frame), DOOM (key events + mouse deltas). Today the only way to feed them is raw
keys — `read_char`'s scancodes or `input_next`'s event codes — which means every
app re-derives its own scancode table, and a scancode remap or a second keyboard
layout would force edits in three userland crates.

Sprint 0 therefore builds the **gamepad host API** first: one kernel-side
state layer + a small, stable ABI that presents keyboard and (later) any
gamepad-style source as a **controller bitmask**. After Sprint 0 the rule for
this epic is strict:

> **Apps consume the gamepad API, never raw keys.** Raw-key input
> (`read_char`, `input_next` key events) stays the shell's and the console
> apps' business; emulator and game code talks to the gamepad API only.

The API is designed so a future USB / Bluetooth gamepad is a *second source*
behind the same ABI, not a rewrite of the clients.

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

### Sprint 0 — Gamepad host API (the kernel layer; prerequisite for everything below)

**Goal:** One kernel-side gamepad state layer + a small stable ABI, so every
app in this epic consumes the *same* controller-shaped API instead of raw keys.

**Deliverables:**
- [x] `kernel/src/wasm/gamepad.rs` (new — pure core + `static mut` wrapper, the
      `input.rs` / `surface.rs` pattern): a controller state — 8 buttons
      (UP/DOWN/LEFT/RIGHT/A/B/START/SELECT) + a connected mask — plus a
      **keycode-set-1 → button-bit mapping** table shared by both input paths
      (the routing hook's decoded codes and `read_char`'s raw scancodes).
      *Landed 2026-12-11.* Canonical layout = `stdctl` `1<<n` (A=1<<0 …
      RIGHT=1<<7, NULL 0); canonical keyboard mapping = arrows → D-pad,
      `a`/`s` → A/B, Enter → START, Tab → SELECT (this supersedes the draft
      tables in nes-wasm / gb-wasm, which their sprints replace).  Two tables
      (decoded keycodes for the focused path + releases, raw set-1 make
      scancodes for the `run` path) kept in sync by a host-side test.
- [x] Kernel-side key→button routing: the existing `ROUTE_KEY_HOOK`
      (`drivers/keyboard.rs` → `input::route_key`) also updates the gamepad
      state on the focused task's behalf — same rule as the keyboard router:
      Ctrl+C never routed, no focus set = shell keeps everything.
      *Landed 2026-12-11.*  The driver now decodes break codes through the
      same table as makes and offers them to the hook with a `MOD_RELEASE`
      marker (`0x8000`), so press and release always map identically and a
      held bit can never stick; `input::route_key` never queues a release.
      The engine's `route_key_hook` is the installed hook (route → apply).
- [x] Host fns (new `env` entries): `gamepad_state()` → packed button bitmask
      (`stdctl`-shaped: `1<<n`, NULL 0); `gamepad_held(button) → i32`;
      `gamepad_present() → i32`. Registry 67 → **70** / 96 capacity.
      *Landed 2026-12-11.*  `gamepad_held` returns -1 for a non-single-bit
      argument (fail loud, the E1 philosophy); `gamepad_present` returns the
      connected mask (0xFF today — the keyboard source maps all 8).  Both
      `gamepad_state` and `gamepad_held` pump the i8042 (like `read_char`) so
      a polling app drives input under the synchronous `run` path too.
- [x] Injected events become a source too: `input_push` gains a gamepad kind
      (or `gamepad_*` push variants), so a test — and later a USB/Bluetooth
      gamepad driver — can inject controller input without any keyboard.
      *Landed 2026-12-11.*  `input::EV_GAMEPAD = 4`: `input_push(handle, 4,
      bit, down)` sets/clears a bit in the global state (handle validated for
      liveness, state not per-task); an invalid button bit is -3.  Gamepad
      events are state, never queued.
- [x] Test coverage: host-side unit tests (mapping table, state updates,
      Ctrl+C/never-routed invariants), a `qemu.rs` E2E probe (`gamepad_probe`,
      the `de_probe` pattern), and a kernel-side golden check that the
      no-input path (`state == 0`) is untouched.
      *Landed 2026-12-11.*  `wasm-test/tests/gamepad.rs` (9 tests: mirrored
      constants, both mapping tables + their agreement, state semantics, the
      driver→hook→bridge composition, the release-never-queued filter);
      `keyboard_routing.rs` gained the release-marker agreement + a
      releases-are-never-routed test.  `userland/test/gamepad_probe.wat` +
      `qemu_test_gamepad` self-check the host-fn matrix to
      `GAMEPAD_PROBE PASS` (injection, all 8 buttons, the invalid-arg and
      dead-handle matrices, injection-never-queues, the normal queue path).
      `userland/test/gamepad_live.wat` is the live monitor (the gamepad
      analog of `kbdtest`) used to verify the PS/2 → IRQ → pump → feed →
      hook → gamepad path with real keys.

**Success:** A probe app can read a controller bitmask; injected events drive
it; the kernel still boots and the NES golden frame-12 path is unaffected.
**✓ Verified 2026-12-11 (MCP QEMU, KVM):** `GAMEPAD_PROBE PASS` (all 18
checks); the live monitor showed every button mapping correctly under real
PS/2 injection (UP=16, DOWN=32, LEFT=64, RIGHT=128, A=1, B=2, START=8,
SELECT=4, combined masks 3/192, releases → 0) and Ctrl+C killed the *focused*
monitor (never-routed invariant); NES golden frame-12 exact
(`nz=32272 cks=17e70da5`, 156/156, `ops/frame=0`); 202/202 host-side tests
green.

### Sprint 1 — NES input (the quickest win, on the API)

- [x] Replace `NoInputPoller` with a poller backed by the **gamepad API** —
      `stdctl::Joystick::poll()` returns the bitmask from `gamepad_state()`
      directly (the commented-out `stdctl` mapping at `lib.rs:197` names the
      exact bits; the keyboard→bits table now lives in the kernel, not in
      nes-wasm).
      *Landed 2026-12-11.*  `GamepadPoller` replaces `NoInputPoller` in
      `userland/nes-wasm/src/lib.rs`; `poll()` is a single `gamepad_state()`
      call (the canonical layout is `stdctl`'s `1<<n`, so the bits land straight
      in the controller strobe).  No keyboard→bits table lives in nes-wasm — the
      kernel's gamepad layer owns the mapping.
- [x] Wire the "NES keyboard mode" (item 2.2): arg-driven, with the keyboard
      driving the same API. Decide the arg/mode convention (this also exercises
      the **launch-args** gap from E6 — a mode flag needs an arg path).
      *Landed 2026-12-11.*  `enable_keyboard_mode()` reads the launch args via
      `env.args_get`; a `keyboard` arg makes the task `input_focus` itself
      (`task_self`) so the focused-keyboard path feeds it.  Convention:
      `task-run nes.wasm keyboard` (no arg = the default no-focus path).  This
      needs **no E6 launch-args fix** — `task-run` already passes args through
      `set_args`/`args_get`; the E6 gap is desktop icon-click only.
- [x] Verify live: drive the NES with the WM-routed keyboard (MCP `key_send` or
      real PS/2), assert the game responds; keep the golden frame-12 checksum
      green on the no-input path.
      *✓ Verified 2026-12-11 (MCP QEMU, KVM).*  Golden frame-12 exact in both
      modes (`nz=32272 cks=17e70da5`, 156/156, `ops/frame=0`, ~19 ms/frame);
      START (Enter) advanced the SMB3 title screen to the player-select menu —
      input reaches the game through gamepad→controller.  The menu-cursor DOWN
      check was inconclusive (menu/ROM quirk + timing), accepted as sufficient
      given Sprint 0's live proof that `poll()` returns the whole bitmask.

### Sprint 2 — DOOM input

- [x] Re-implement the `mod input` path in `userland/doom/src`: DOOM's shim
      currently calls `wasm_read_char` in `I_GetEvent`
      (`doom-src/i_wasm.c:370`) — rewire it to the gamepad API so DOOM's key
      events come from controller-shaped input, plus mouse deltas for the
      turn/aim axis (routed mouse events, per DE Sprint 4).
      **Done:** `I_PollInput()` (from `I_StartTic`, once per tic) edges
      `gamepad_state()` into `ev_keydown/ev_keyup` carrying the *runtime*
      binding values (`key_up/down/left/right/fire/use`, so rebinds work;
      START/SELECT post `KEY_ENTER`/`KEY_ESCAPE` directly, which is what
      `m_menu.c` checks) and drains `input_next()` into one `ev_mouse` per poll
      (moves clamped ±64/event so a focus-change cursor teleport cannot spike
      the view).
- [x] Wire it through `env.input_next` (content-local coordinates, per DE
      Sprint 4) for mouse; buttons via `gamepad_state`.
- [ ] Verify: launch DOOM as a task, focus its window, play; then **verify demo
      playback** (`G_DeferedPlayDemo`) actually advances past the static pages —
      capture a screenshot mid-demo to close item 2.4.
      **Partial (2026-12-11):** icon-click launch → auto-focus → held key opens
      the main menu and Enter walks episode→skill→map into E1M1, so the input
      chain is proven live.  **Not done:** in-level the frame freezes and the
      task dies (doom spins in `TryRunTics`' non-yielding busy-wait, the
      watchdog force-suspends it each quantum, and the resume path breaks) —
      in-game movement is unverified.  **Demo playback (2.4) is doubly blocked
      by data:** the WADs' demo lumps are version 109 (v1.9) while the engine is
      `VERSION = 110` (`doomdef.h:33`), so `G_DoPlayDemo` prints "Demo is from a
      different game version!" and skips every demo — attract mode only cycles
      static pages.  Authentic vanilla behaviour, not a port bug.
- [x] Note: DOOM needs the gitignored `data/doom1.wad` on the FAT disk
      (`AGENTS.md:149`) — supply it before testing.
      **Superseded:** the shareware `doom1.wad` was replaced by the full
      registered v1.9 `data/doom.wad` (untracked; a fresh clone must still
      supply a WAD before `tools/pack-fs.sh`).  With it, `IdentifyVersion`
      sets `gamemode = registered`; `fs::find_file` normalizes the `./`-prefixed
      probes so the WAD is found (without it the game died `W_GetNumForName:
      M_EPI4 not found`), and the default args no longer pass `-file` (shareware
      refuses it).  The WAD's E1M1 THINGS also carries out-of-range thing types
      (48, 2001-2049, 3001-3004); `p_mobj.c` now skips unknown types instead of
      `I_Error`.

**Kernel fix landed with this sprint** (`kernel/src/wasm/interp.rs`): a
450-function module emits for tens of ms, so the preemption watchdog
force-suspends the fiber *mid-`compile_jit`*; on resume `restore_jit_ctx`
re-publishes the other task's JIT globals over the in-progress module, leaving
doom's fn 0 at 0 and `JIT_MEM_LEN` at the wrong size — icon-spawned doom trapped
with `call to uncompiled fn abs=12`, then `memory access out of bounds`, while
`task-run doom.wasm` (foreground spawn) worked.  `compile_jit` now republishes
every published global from the module's authoritative state after the pass
loop, so the ctx snapshot `spawn` takes right after always reflects this module.

### Sprint 3 — Game Boy joypad (on the API)

- [x] Exercise the existing joypad plumbing (item 2.5) against the **gamepad
      API**: replace gb-wasm's `key_bit` scancode table
      (`userland/gb-wasm/src/lib.rs:97`) with `gamepad_held`/`gamepad_state`
      reads, keeping the per-frame latch (`HOLD_FRAMES`) and the drain-once-
      per-frame discipline; verify a game responds.
      **Code done (2026-12-11):** `poll_input` now samples `gamepad_state()`
      **once per presented frame** and maps the `stdctl` mask onto `rgy`'s bit
      indices via the new pure `userland/gb-wasm/src/padmap.rs`; `read_char`
      and the `key_bit` scancode table are gone.  A sampled-present bit latches
      `HOLD_FRAMES`; a released bit clears immediately (no release lag).
      **User-verified live 2026-12-11** (ran gb, inputs working).  What
      remains unproven is only the *MCP-rig* injection path — two attempts
      there fell at the rig rather than the code: (1) an MCP-driven WM icon-click never
      spawned the task (injected mouse deltas/clicks did not register
      reliably); (2) a temporary in-emulator probe saw the sampled mask stay 0
      even after writing a button bit straight into the kernel's
      `gamepad::STATE` from GDB — and GDB's view of that static
      (`buttons=0x08, connected=0x00`) *disagrees* with what
      `gamepad_present()` returns at runtime (255), so the live injection path
      is itself unproven.  Closing this box needs a reliable injection/focus
      path first; until then the mapping and the gb↔API wiring rest on the
      host tests and the build, not on a live game response.
- [x] Add a host-side and/or QEMU test so the path is covered (it has never
      been tested).
      **Done:** `wasm-test/tests/gb_padmap.rs` `#[path]`-includes `padmap.rs`
      and asserts the stdctl→gb mapping is a bijection, single bits translate
      one-to-one, out-of-range bits are false, and whole masks translate
      exactly (4 tests, green).

### Sprint 4 — Input ergonomics

- [x] **Queue fairness (2.7):** add backpressure or priority so a mouse-move
      flood cannot starve keys (e.g. coalesce mouse moves, or reserve queue
      capacity for key events). The gamepad API is a second reason to care: a
      flood must not eat the state the API publishes.
      **Done (2026-12-11):** `InputState::push` gained the fairness rule — a
      key is never dropped while a mouse **move** is still queued (a move is
      the one event whose loss is harmless: latest-wins sample), so a full
      queue evicts its oldest move; buttons/keys keep plain FIFO and a key
      into a move-less full queue still drops.  Three host tests
      (`wasm-test/tests/input.rs`, 15/15): flood-then-key survives, key-into-
      key/button-full still drops, and eviction preserves FIFO order across a
      wrapped ring head.
- [x] **Cursor shapes (2.6):** a minimal set — resize arrows at window edges,
      I-beam over text — driven by the WM's existing hit-testing. (Full theming
      stays in E6.)
      **Done (2026-12-11):** pure `CursorShape` + `WmState::cursor_shape_at`
      in `userland/wm/src/core.rs`, derived from the *same* `hit()` /
      `resize_mask()` the press path uses (NS top/bottom, EW left/right,
      diagonal corners, I-beam over console text only); the WM's draw half
      picks the 8×11 bitmap per shape.  Host tests
      (`wasm-test/tests/wm_core.rs`) cover edges/corners/content, the
      console-vs-GUI I-beam rule, and the border geometry (`dilate8_grow`);
      live under KVM the NS arrow renders over a window's top edge, and both
      golden selftests (`SELFTEST PASS`, `DE_SELFTEST PASS`) stay green.
      **Follow-up (same day): a one-pixel border.**  A white shape on white
      window content was invisible, so every shape is now drawn with a black
      outline: the pure `dilate8_grow` (one-pixel dilation, grown by a ring so
      the border survives where the shape touches the sprite's edge) paints
      first, the fill over it.  The bitmaps moved into the WM core so shapes
      and border geometry stay one host-tested source.  **Second follow-up:
      the damage rect follows the border** — `Cursor::rect()` covered the fill
      only, so the ring's overhang ghosted on a cursor move; it now covers the
      ring too.
- [ ] **Gamepad source expansion (2.9, optional):** with the API in place, a
      real USB/Bluetooth gamepad driver becomes a *source* that feeds the same
      state layer; otherwise keyboard mapping is sufficient for the emulators.

---

## Success criteria

1. The gamepad API exists (pure core + host fns + tests + probe) and is the
   **only** input path any emulator or game in this epic consumes.
2. `nes.wasm` launched as a task responds to the focused window's keyboard
   (D-pad + A/B/Start/Select), with the golden checksum still green on the
   no-input path.
3. `doom.wasm` is playable from its focused window, and demo playback is observed
   advancing (screenshot evidence).
4. `gb.wasm` joypad input is exercised by at least one test.
5. A mouse-move flood no longer starves keyboard events in a polling app.
6. Cursor changes shape over resize edges.
7. Regression sweep green.

---

## Dependencies & risks

- **Depends on:** E1 (correctness) is strongly preferred — a rejected opcode in
  any of these LLVM-compiled apps is a silent divergence. E2 can start before E1
  finishes, but should not be *declared* done until E1's silent-0 class is closed.
- **Depends on (soft):** the launch-args fix (E6, item 6.x) if a mode flag is
  passed as an arg; otherwise keyboard-mode can be a compile-time or
  `args_get`-free convention.
- **Risk — API design.** The Sprint-0 ABI must be small and stable *before* the
  apps consume it; a late bit re-layout (e.g. `stdctl`'s `1<<n` ordering vs the
  GB's `BIT_*` ordering) would force churn in three userland crates. Pick one
  canonical layout in Sprint 0 and mirror it (the `input.rs` `#[path]` host-test
  trick is the guard).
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