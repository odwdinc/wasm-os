# Epic: DE — Desktop Environment: app icons, windows, input routing, task manager

> **Status (2026-12-11).** **Epic complete — Sprints 0–5 done.** Sprint 0: kernel plumbing
> (task pool 2 → 8, spawn/kill/list + `fs_list` + console capture + input
> focus/queues, 9 new `env` host fns; two real bugs fixed — JIT mid-task-spawn
> context restore and a task fiber-stack overflow). Sprint 1: desktop icons +
> click-to-launch (icon per `.wasm` on disk, monogram tiles, click → real task
> + bound window, close → kill; `wm de` selftest). Sprint 2: console windows
> (capture ring → terminal render, typed input, exit banners; new
> `env.task_exit_code`). Sprint 3: GUI windows — kernel surfaces + `fb_blit`
> redirection + scaled `win_blit` composite (3 new `env` host fns, zero app
> changes; `nes`/`doom` render inside their windows). Sprint 4: input routing &
> focus — the focused window receives real keyboard **and** mouse input
> (`input_target` capture rules, content-local mouse events via `input_push`,
> focus dropped when the focused task dies); `kbdtest` echoes both kinds.
> Sprint 5: task manager — a *system* window fed by `env.task_list`, row-select
> + modal kill confirm + Refresh, `View ▸ Task Manager` and a desktop icon; no
> kernel ABI change.  Plus the epic's proof: `qemu_test_de`, a KVM perf audit
> of every WM hot path, and the GUI-stomp guard (closes the Sprint-3 open
> item).  Work log: [`de_work.md`](de_work.md).
> Follow-on to the [`WM_Agile_plan.md`](WM_Agile_plan.md) epic (complete:
> desktop, windows, menus, alerts, GUI mode) and the
> [`IPC_Agile_plan.md`](IPC_Agile_plan.md) epic (complete: cross-task RPC).
> This epic turns the WM from a demo shell
> into a **desktop environment**: an icon per `.wasm` app found on disk,
> click-to-launch as a new task, GUI apps rendered **scaled inside windows**
> (NES-style), console apps shown in **terminal windows**, keyboard/mouse
> routed to the focused window, and a **task manager**.
>
> The ask:
> - Desktop icons for each WASM app found on the disk
> - Clicking an icon creates a new window running the app as a new task
> - GUI apps draw scaled in the window (nes, doom, gb-wasm)
> - Console apps show output like a command prompt (fib, greet, arith, primes…)
> - Keyboard and mouse pass input to the current (focused) window
> - A task manager
>
> Everything below is grounded in what the kernel and WM already have: the
> FAT filesystem on `disk.img` with flat-root `.wasm` app discovery
> (`tools/pack-fs.sh`, `fat::fat_list_path`), task spawn/kill
> (`shell/commands/tasks.rs`), GUI mode exclusive screen ownership, the pure
> WM core (`userland/wm/src/core.rs`, host-unit-tested), mouse injection via
> the shell (`mouse <dx> <dy> <btn>`) for headless E2E, MCP QEMU screenshots,
> and the in-module golden-selftest convention.
>
> **The load-bearing constraint (resolved in Sprint 0):** `MAX_INSTANCES = 2`
> (`kernel/src/wasm/engine.rs`). The WM itself holds one slot, so before this
> epic exactly **one** app could run beside the desktop. Sprint 0 raised the
> pool to **8** (`-m 1G` QEMU, 2 MiB fiber stacks) plus the spawn/list/
> capture plumbing every later sprint builds on.
>
> **Second constraint:** GUI apps (`nes-wasm`, `doom`) call `env.fb_blit`
> straight into the *shared* framebuffer at 1:1. To get windowed, scaled
> output **without touching those apps**, the kernel must redirect a
> windowed task's `fb_blit` into a per-window surface and let the WM
> composite it scaled. This is the same "kernel moves bytes, apps don't
> know" philosophy the IPC epic used for mailboxes.

## Milestone 1 (the ask)

- [x] Desktop icons for every `.wasm` app on disk
- [x] Click icon → new task + new window
- [x] GUI apps render scaled inside their window
- [x] Console apps render in a terminal window
- [x] Keyboard + mouse route to the focused window
- [x] Task manager window

| Milestone item | Sprints |
|---|---|
| Kernel plumbing: slot pool 2 → 8, spawn/kill/list, `fs_list`, console capture, input queues | 0 ✅ |
| Desktop icons + click-to-launch + app windows (placeholder content) | 1 ✅ |
| Console windows: capture ring → terminal render, typed input works | 2 ✅ |
| GUI windows: `fb_blit` redirection → kernel surfaces → scaled composite | 3 ✅ |
| Input routing & focus: keyboard focus, window-local mouse events | 4 ✅ |
| Task manager + E2E suite + docs | 5 ✅ |

---

## Architecture at a glance

| Component | Location | Role |
|---|---|---|
| Task pool expansion | `kernel/src/wasm/engine.rs` | `MAX_INSTANCES` 2 → 8; audit fiber stacks, JIT ctx, IPC mailboxes, watchdog fairness |
| Spawn/kill/list host fns | `kernel/src/wasm/engine.rs` + `wasm/task.rs` | `task_spawn` (reuse `start_task`), `task_kill`, `task_list` — the WM becomes a launcher, not just a screen owner |
| Disk enumeration | `kernel/src/fs/fat.rs` + host fns | `fs_list(dst, cap)` — iterate FAT root, filter `*.wasm` WM-side |
| Console capture | `kernel/src/wasm/engine.rs` (print path) + per-task ring buffers | `print` from a capture-enabled task also lands in a kernel ring the WM drains |
| Input routing | `kernel/src/drivers/keyboard.rs` + new `wasm/input.rs` | Decoded keys go to the *focused* task's queue (shell keeps them when focus is none); per-task event queue for injected mouse/window-local events |
| Window surfaces | `kernel/src/vga.rs` (new surface pool) + `engine.rs` | Per-window pixel buffer (bump-arena, the `fs` precedent); `fb_blit` from an attached task redirects into the surface |
| Scaled composite | `kernel/src/vga.rs` + host fns | `win_blit(win, x, y, w, h)` — nearest-neighbor scale + clip from surface → framebuffer, one lock |
| WM core (icons, app windows, focus) | `userland/wm/src/core.rs` | Pure state: icon grid, window↔task binding, focus, pending spawn/kill intents — host-unit-tested as always |
| WM host-I/O layer | `userland/wm/src/lib.rs` | Executes core intents via host fns; composites surfaces; drains capture rings; draws the task manager |
| Task manager window | `userland/wm` | List of live tasks (name/state/uptime) from `task_list`; Focus / Kill (confirm alert) / Refresh |
| Test injection | shell `mouse` command + `de` selftest mode | Existing headless input path; golden-pixel/state asserts (nes/wm convention) |

### System picture

```
                 disk.img (FAT, flat root)
                  hello.wasm fib.wasm nes.wasm doom.wasm …
                        │  fs_list (Sprint 0)
                        ▼
  ┌──────────────── WM task (slot 0, GUI mode owner) ────────────────┐
  │  desktop: icon grid ──click──► task_spawn(name) ──► kernel slot N │
  │  window layer: chrome + content                                   │
  │    ├─ console window ◄── console_read(ring)  (Sprint 2)          │
  │    ├─ GUI window ◄── win_blit(surface, scaled) (Sprint 3)        │
  │    └─ task manager ◄── task_list()  (Sprint 5)                   │
  │  focus = frontmost app window                                     │
  └──────┬───────────────────────────────────────────────┬───────────┘
         │ input_push(task, ev)   /  win_blit            │ gui_acquire (held)
         ▼                                               ▼
  kernel input queue (focused task) ◄── keyboard::feed  framebuffer (vga.rs)
         │                                   ▲            ▲
         ▼                                   │            │ surface pool (new)
  app task (slot N):                         │            │
    env.input_next() ── keys/mouse           │   fb_blit ─┴─ redirected when
    env.print ──► capture ring + serial      └── win_blit   task is window-attached
```

**Why kernel-side redirection instead of app changes or IPC pixel push:**
`nes-wasm`/`doom`/`gb-wasm` already call `fb_blit(ptr, w, h)` and are
golden-tested as-is (NES frame-12 checksum). Editing each app to render into
a private buffer and export a frame accessor would fork the app surface and
break the "apps don't know they're windowed" property. Pushing pixels over
IPC is 240 KiB per frame through a one-request mailbox — never. The kernel
copying the app's blit into a fixed surface (and the WM compositing with one
`win_blit` call) keeps every existing app byte-compatible: a task with no
surface attached gets today's global-framebuffer `fb_blit` unchanged, so
`task-run nes` from the shell still works exactly as before.

**Why the WM stays the single screen owner:** GUI mode (Sprint 1 of the WM
epic) already gates all kernel VGA text while a task holds the registration,
with auto-release on task death. This epic does not add a compositor for
concurrent screen writers — surfaces *are* the composition mechanism, and
the WM remains the only `fb_*` writer.

---

## New kernel API

Registry after Sprint 0: 54 + **9** = **63** built-ins, `MAX_HOST_FUNCS`
raised 64 → 96 (headroom preserved, per the WM-epic precedent).  Sprint 2
added `task_exit_code` (→ 64); Sprint 3 adds 3 more surface fns
(`win_attach` / `win_blit` / `win_version`) → **67** (46 `env` + 14 `net` +
7 `ipc`).  Sprint 4 adds **none** — `input_focus` / `input_push` /
`input_next` already existed from Sprint 0; the sprint is WM-side.  ABI conventions unchanged: `(ptr, len)` into the *caller's* memory,
bounds-checked; args/results as i64 on the value stack; negative error codes.
**Addressing note (deviation):** every Sprint-0 fn is keyed by the **engine
pool handle** that `task_spawn` returns — not a raw task id — because console
rings and input queues must outlive the task that owned them (an exit banner
is drained *after* death) and handle-keying matches the IPC-mailbox precedent.

### Task lifecycle (Sprint 0)

| Name | Signature | Behaviour |
|---|---|---|
| `"env"` `"task_spawn"` | `(param i32 i32 i32 i32 i32) → i32` | `(name_ptr, name_len, args_ptr, argc, flags)` — spawn module `<name>.wasm` from disk as a new task (reuses `start_task`'s load + fiber setup). Returns **pool handle** ≥ 0, or negative: -1 no such file / spawn failed, -2 pool full, -3 bad name ptr/len, -4 bad argc. `flags` bit0 = console capture. Foreground (`run`) context rejected with **-10** (`is_task_slot`, same guard as `ipc.call`). *Deviation:* the planned `-5 self` was not implemented — a task spawning its own name just creates a harmless clone; the meaningful guard is the `-10` foreground rejection. |
| `"env"` `"task_kill"` | `(param i32) → i32` | Kill task by **pool handle** (same path as shell `task-kill` / Ctrl+C: `task_kill` → `engine::destroy`, so GUI auto-release, IPC waiter cancel, and JIT cleanup all fire). 0 on success, -1 invalid/dead handle. |
| `"env"` `"task_list"` | `(param i32 i32) → i32` | Copy up to `cap` task records `(handle, name[32], state, uptime_ms, flags)` into caller memory; returns count. Read-only snapshot — no mailbox contention with IPC. |
| `"env"` `"task_self"` | `() → i32` | *Added beyond the plan:* the calling task's own pool handle, so a probe/WM can address itself without a round-trip. |

### Filesystem (Sprint 0)

| Name | Signature | Behaviour |
|---|---|---|
| `"env"` `"fs_list"` | `(param i32 i32) → i32` | Copy up to `cap` directory entries `(name[32], size, is_dir, flags)` from the FAT root into caller memory; returns count. Flags bit1 = is a `*.wasm` app (the WM's filter). Mirrors the shell `ls` path (`fat_list_path`). |

### Console capture (Sprint 0/2)

| Name | Signature | Behaviour |
|---|---|---|
| `"env"` `"console_read"` | `(param i32 i32 i32 i32) → i32` | `(handle, dst, cap, clear)` — drain up to `cap` bytes from the task's 4 KiB capture ring into caller memory; returns bytes copied, -1 invalid handle. `clear` truncates the ring after the read (the WM keeps its own scrollback). Overflow drops oldest with a sticky flag the WM can surface. Rings **survive task death** (exit-banner drain) until slot reuse. |

Capture is enabled at spawn (`flags` bit0): `env.print`/`print_int`/`print_i64`
from that task append to the ring **and** still go to serial (debug trail
unchanged — GUI mode already mutes their VGA half). A task spawned without
the flag behaves exactly as today.

### Input routing (Sprint 0/4)

| Name | Signature | Behaviour |
|---|---|---|
| `"env"` `"input_focus"` | `(param i32) → i32` | Set the keyboard-routing target to a **pool handle** (or -1 = shell keeps keys). Only the GUI-mode owner may set focus (the WM). Focus clears automatically when the focused task dies (`destroy` funnel). |
| `"env"` `"input_push"` | `(param i32 i32 i32 i32) → i32` | `(handle, kind, a, b)` — inject an event into a task's queue; -1 if the handle is dead. The WM uses this for window-local mouse events; the kernel uses it internally for routed keys. kind: 1 = key (a = decoded keycode, b = modifiers), 2 = mouse move (a/b = x/y), 3 = mouse button (a = mask, b = up/down). |
| `"env"` `"input_next"` | `() → i64` | Pop the next queued event for the *calling* task: packed `(kind << 32) \| (a << 16) \| b`; 0 if none. Non-blocking (the `net.recv` pattern). Apps that want blocking input poll in their loop and `sleep_ms` between. |

**Keyboard routing rule (the contention answer):** `keyboard::feed()` gains
one extra destination. Priority order, evaluated per byte:
1. **Ctrl+C** (0x03 with Ctrl held) stays a kernel-level foreground kill —
   never routed, never queued. The escape hatch from the WM epic survives.
2. If a focus is set and the focused task is alive and not IPC-blocked →
   `input_push(focus, key, …)`.
3. Otherwise → the existing shell queues (`try_next_key`/`try_sc`), so the
   prompt, `read_line`, autocomplete, and `mouse` injection are untouched.

The WM sets focus to the frontmost app window and to -1 when the desktop or
a system window (task manager, alerts) has focus — so Escape-menu dialogs and
the task manager never eat keys meant for an app.

### Window surfaces (Sprint 3 — ✅ shipped)

All three are keyed by the **surface index** `win_attach` returns (not a pool
handle), and by the **pool handle** for the attach itself — the surface pool is
independent of the task pool, so a surface outlives neither nor both.

| Name | Signature | Behaviour |
|---|---|---|
| `"env"` `"win_attach"` | `(param i32 i32 i32) → i32` | `(handle, w, h)` — claim a surface slot (fixed pool of **4 reusable** slots, each **640×400×4**; *not* the planned bump arena at 320×240 — a bump arena cannot reclaim on task death, and DOOM blits 640×400) and mark the task as surface-redirected: its `fb_blit` now copies into the surface instead of the framebuffer. Returns the surface index ≥ 0, or -1 (bad handle, zero/over-max size, pool full). Detaches automatically on task death. Re-attaching a task that already owns a surface resizes it in place. |
| `"env"` `"win_blit"` | `(param i32 i32 i32 i32 i32) → i32` | `(surf, dx, dy, dw, dh)` — nearest-neighbor scale the whole surface into framebuffer rect (dx, dy, dw, dh), clipped to the screen, one `WRITER` lock. Returns 0, or -1 for an invalid/detached surface. Aspect ratio is the caller's job (the WM passes the letterboxed rect). |
| `"env"` `"win_version"` | `(param i32) → i32` | Surface update counter — bumped on every redirected blit; the WM repaints a window when it changes (dirty-rect discipline carries over; no polling of pixels). 0 when out of range. |

`fb_blit` redirection happens inside `host_fb_blit`: if the calling slot has
an attached surface, copy caller-mem → surface at 1:1 (app-native
resolution, clamped to the attached size *and* the buffer); otherwise today's
global path. The final scaling to window size is the WM's single `win_blit` per
dirty frame — one host call, kernel-side blit, no pixel ever crosses into WM
memory.

---

## Sprints

### Sprint 0 — Kernel plumbing: slots, spawn, list, capture, input queues

**Goal:** The kernel can run 8 tasks, a task can spawn/kill/list others, the
disk is enumerable from wasm, console output is capturable, and input has a
routing target — all before the WM changes anything.

**Deliverables — ✅ COMPLETE (2026-12-10):**
- [x] `MAX_INSTANCES` 2 → 8 with an audit of every per-slot static:
  - [x] fiber stacks (`TASK_STACKS`, 256 KiB each → **2 MiB** static BSS —
        the audit found the overflow; see [`de_work.md`](de_work.md) Bug 2/3)
  - [x] `JIT_CTX` snapshots — 8 slots verified correct; **fixed** the
        mid-task-spawn context restore (Bug 1, `spawn` re-publishes the
        caller's snapshot after the fresh `compile_jit`)
  - [x] IPC mailboxes + blocked records — sized to 8, `ipc dump` verified
  - [x] watchdog fairness — 8 round-robin tasks at the 50 ms quantum; a
        yielding task keeps its turn (scheduler O(n), n=8)
  - [x] `ps` / `tasks` / `ipc dump` shell output over the larger pool
- [x] `env.task_spawn` (reuses `start_task`; disk load by name),
  `env.task_kill` (reuses `task_kill` → `destroy` funnel), `env.task_list`
  (+ `env.task_self`, added beyond the plan)
- [x] `env.fs_list` over `fat_list_path`
- [x] Console capture: per-task 4 KiB rings, print-path tap,
  `env.console_read` (`kernel/src/wasm/console.rs`, pure core + wrapper)
- [x] `wasm/input.rs` (new): per-task event queues + focus registry, pure
  core (`#[path]` host-test trick); `keyboard::feed` routing rule (Ctrl+C
  first, focus second, shell third) via a fn-pointer hook so the driver
  stays pure; `env.input_focus` / `input_push` / `input_next`;
  focus auto-clear in `engine::destroy`
- [x] `MAX_HOST_FUNCS` 64 → 96; registry 54 → **63** (*9 new this sprint,
  not 6 — the plan's own API table listed 8; `task_self` is the 9th*)
- [x] Unit tests: input routing priority (Ctrl+C never routed, focus→queue,
  none→shell), capture ring wrap/overflow, keyboard keycode agreement.
  *Deviation:* the **spawn error matrix** is tested live via `de_probe`
  (`-1`/`-4` paths + the full spawn→kill→list→capture→input sequence), not
  host-side — spawn needs the kernel, FAT, JIT and fiber stacks, so there is
  no pure core to `#[path]`-include. `task_list` snapshot shape is exercised
  by the same probe.

**Success — ✅ met:** `cargo test` green (119 host tests); kernel boots;
`de_probe` spawns `hello` twice and kills one (`DE_PROBE PASS`); `ps` shows
3+ slots; Ctrl+C still kills the foreground task (verified live via PS/2);
NES golden checksum (frame-12 exact) + `qemu.rs` suite **10/10** green (no
behavior change for unattached tasks).  Full verification table in
[`de_work.md`](de_work.md).

---

### Sprint 1 — Desktop icons + click-to-launch

**Goal:** The desktop shows an icon per app on disk; clicking launches it as
a task in a window. Console output isn't visible yet (Sprint 2) and GUI apps
still blit fullscreen (Sprint 3) — this sprint is the launch path end-to-end.

**Deliverables — ✅ COMPLETE (2026-12-10):**
- [x] WM core: icon model — `fs_list` at boot, filter `*.wasm` (flags bit1),
  drop `wm` itself; column-major grid (6 cols, 64×68 px cells: 48 px monogram
  tile + name label).  *(`View ▸ Refresh Icons` menu item deferred — icons are
  discovered once at boot; the refresh path is a Sprint-5 nicity.)*
- [x] Monogram tiles: embedded 5×7 A–Z/0–9 bitmap table in the WM (`FONT5X7`,
  drawn as `fb_rect` blocks — the `CURSOR_ARROW` trick; the kernel's `fb_text`
  clamps scale to 2 so it can't render a tile-sized initial); tile = app-initial
  on a colored background (FNV-1a name hash → 8-swatch palette)
- [x] Icon hit-testing + press highlight (inverted tile, the menu-hover
  pattern); click (press→highlight, release→intent) → **pending spawn intent**
  recorded in pure core state; release-off-icon cancels (`core.rs` stays
  host-call-free; `lib.rs` executes intents — the existing core/lib split)
- [x] `lib.rs`: execute spawn intents via `env.task_spawn` (name = basename
  minus `.wasm`); on success create a bound app window (System-1 chrome reused:
  title = app name, close box, drag/resize/zoom all work on it); on failure
  (`-2` pool full etc.) show the modal `AlertKind::Error` alert
- [x] Window ↔ task binding in core: `Window.task: Option<u32>`; close box
  on a bound window → pending kill intent → `task_kill`; focus rules stubbed
  (frontmost bound window is "focused" for Sprint 4)
- [x] App window content placeholder: "running" + "task N" via `fb_text`
  (console/Sprint 2 and GUI/Sprint 3 replace it)
- [x] Core unit tests (10 new): monogram/colour determinism, grid layout,
  add/hit/capacity, click→intent, release-away cancels, spawn→bind, fail→alert,
  close→kill intent, `fmt_u32`
- [x] Selftest scenario: new **`wm de`** mode — scripted icon click with a
  **fake** handle (intent asserted in pure state, no real `task_spawn`) +
  golden pixels for tile colour / monogram / pressed inversion

**Success — ✅ met:** MCP screenshot shows the desktop covered in icons; an
injected-mouse click on `hello` spawned a real task (`Hello from WASM!`,
`[task 1] done`) and opened a bound window ("running / task 1"); its close box
closes it; `wm de` selftest PASS; regressions green (139 host tests +
`qemu.rs` 10/10).  Pool-full alert is covered by the core/de-selftest failure
path (a live 7-launch fill was never added — `qemu_test_de` covers spawn/kill/list instead).  See
[`de_work.md`](de_work.md) Sprint 1.

---

### Sprint 2 — Console windows (the command-prompt experience)

**Goal:** Console apps (fib, greet, arith, primes, collatz, counter, hello,
httpd, ipc_cli) render their output in a terminal-style window, and typing
into the focused console window reaches the app.

**Deliverables:**
- [x] WM spawns console apps with `flags` bit0 (capture on); every app
  window gains a console view: black background, `fb_text` scale 1 (or 2
  for readability at 720p — WM decides per window size), monospace lines
- [x] Drain loop: each frame, `console_read(focused-or-all bound tasks)` →
  append to per-window scrollback (fixed ring in WM memory, no allocator);
  repaint only the damaged text rows (dirty-rect discipline)
- [x] Terminal chrome: block cursor on the last line, auto-scroll when the
  output passes the bottom, manual scroll via title-bar-less wheel-free
  System-1 idiom — Page Up/Down keys when the window is focused (Sprint 4
  routing) or a small scroll button row  *(shipped as the ▲/▼ scroll-button
  row at the bottom of the console view)*
- [x] Exit handling: task death (`destroy` funnel) → window shows
  "process exited (code N)" via the last `console_read` + task state from
  `task_list`; window stays until closed (like a classic terminal)  *(the
  code comes from the new `env.task_exit_code` host fn — see `docs/de_work.md`)*
- [x] Typed input: with focus set to the console task, `input_next()` on the
  app side… **apps poll, the WM doesn't type for them** — console apps that
  read input need a tiny convention: poll `env.input_next()` in their loop.
  For Sprint 2, verify with a new `userland/kbdtest` probe app (polls, echoes
  keys); existing apps are output-only and need no change
- [x] `read_char`/`read_line` inside a *task* still block on the shell
  queues — per-task blocking keyboard input is explicitly out of scope
  (documented; the poll convention covers what the demo apps need)
- [x] Core unit tests: scrollback ring wrap, drain → line split, exit
  banner state, focus-gated scroll keys
- [x] Selftest: scripted console window with canned output lines + golden
  pixels; exit-banner scenario

**Success:** Clicking `fib`'s icon opens a window showing its captured output
(`fib` prints a single `fib(n)`, never a series; the WM launches with `argc=0`
and entry args are zero-padded, so a desktop click yields `fib(0)` — see the
args note below); `primes`, `arith`, `greet`, `collatz`, `counter`, `hello` all
render correctly; `kbdtest` echoes typed keys when its window is focused and
stops when focus moves away; a finished app shows its exit banner and stays
readable; serial log keeps the full trail; regressions green.

**Note — launch args (open).** The WM calls `task_spawn` with `argc=0`, and the
kernel zero-pads entry args, so the three demo apps whose `main` takes `$n`
(`fib`, `arith`, `collatz`) all receive `n = 0`.  `collatz` guards for it in its
own source ("if no arg passed, default to 27"); `fib` and `arith` do not, so a
desktop click shows `fib(0) = 0`.

A `fib`-side default (`if n == 0 → 10`, mirroring `collatz`) was tried and
**rejected**: entry args are zero-padded, so `n == 0` *is* the "no args" signal
and the app cannot tell the two apart — that makes `fib(0)` unreachable and
breaks `fib_base_cases` in `wasm-test/tests/userland.rs`, which asserts
`fib(0) == 0` and `fib(1) == 1` as the recursion's base cases.

The fix that satisfies both is a **sentinel** the WM passes rather than `argc=0`
(e.g. `-1`), so `fib` can default on a value no caller would request while
`fib 0` stays reachable and testable.  That needs the WM to build an args
buffer — a launcher-convention decision, left for a later sprint.

---

### Sprint 3 — GUI windows: surfaces + scaled composite (NES-style)

**Goal:** GUI apps run *inside* their window, scaled — `nes` shows a 256×240
frame scaled into the window, `doom` its 320×200 — with zero app changes and
the golden checksum intact.

**Deliverables — ✅ COMPLETE (2026-12-11):**
- [x] Kernel surface pool — *fixed pool of 4 reusable slots, not a bump arena*
  (a bump arena cannot reclaim, and surfaces must free on task death); sized
  **640×400×4 ≈ 3.9 MiB BSS**, not the planned 320×240 ≈ 1.2 MiB, because DOOM
  blits 640×400.  Same no-OOM-panic / `-1`-when-exhausted contract.
  `win_attach` / `win_blit` (nearest-neighbor, clipped, one `WRITER` lock) /
  `win_version` — `kernel/src/wasm/surface.rs` (new, pure core + wrappers)
- [x] `host_fb_blit` redirection: attached slot → surface (1:1, clamped to the
  attached logical size *and* the buffer); unattached → today's global path
  (verified: `run nes.wasm` golden frame-12 exact — see the perf table in
  [`de_work.md`](de_work.md))
- [x] Auto-detach in `engine::destroy`.  *Deviation:* the plan's "version
  bumped so a window repaints once more" is not implementable safely (keeping a
  freed surface readable races with slot reuse), so the WM switches the window
  to the Sprint-2 **exit-banner** state instead — centred "process exited
  (code N)", window stays open until closed
- [x] WM: GUI app windows get a surface view — `win_attach` at launch from the
  `GUI_APPS` table (nes 256×240, doom 640×400, gb 160×144); `sync_gui_frames`
  polls `win_version` → damage → `paint_windows` composites `win_blit` into the
  letterboxed content rect (`letterbox_rect`, fixed-point, aspect preserved).
  *Deviation:* **no 256×240 default** for an unlisted app — it gets no surface
  and would blit over the WM's desktop — **closed by Sprint 5's guard** (an unattached `fb_blit` is now rejected while GUI mode is held)
- [x] Zoom/maximize = bigger `win_blit` rect (falls out for free: `content()`
  derives from `w`/`h` and the composite is recomputed on every repaint)
- [x] Frame pacing — *measured, and the question moved*: the app's blit is no
  longer the bottleneck once windowed (**19 µs/frame** attached vs
  **908–933 µs** fullscreen, KVM).  The composite was measured in Sprint 5:
  **~21–22 ns per destination pixel**, content-independent — numbers in
  [`de_work.md`](de_work.md)
- [x] Unit/integration: 14 host tests (`wasm-test/tests/surface.rs` — pool
  attach/detach/exhaustion/re-attach, `write_frame` clamping) + 7 new WM core
  tests (`letterbox_rect` incl. a contain-invariant property sweep,
  `gui_native_size`, `GuiView` liveness, GUI exit banner) + `surface_probe.wat`
  live QEMU probe (`SURFACE_PROBE PASS`, fails=0)
- [x] Selftest/E2E: `nes` in a window — golden frame-12 checksum exact **in
  both** the attached and unattached paths; screenshots show the scaled frame
  inside System-1 chrome; `doom` renders in its window.  *Not added:* a GUI
  scenario in `wm selftest`/`de_selftest` (the rendered banner is verified by
  screenshot only) and a `qemu_test_de` — **both added in Sprint 5**

**Success — ✅ met (two items deferred):** `nes` icon click → window with the
NES frame scaled inside, close kills the task; NES golden checksum + full
regression suite green (163 host + `qemu.rs` 10/10); `doom` windowed; surface
pool exhaustion (-1) shows an alert (new `AlertKind::NoSurface` — *wired and
unit-tested for geometry, but not reachable live: only 3 GUI apps exist on disk
and the pool is 4*).  Screenshots document windowed NES and DOOM; the 1×/2×
scale pair and live resize rescaling were not separately captured.

---

### Sprint 4 — Input routing & focus: keyboard + mouse to the current window

**Goal:** The focused window receives real keyboard and mouse input;
everything else keeps working (shell, Ctrl+C, WM menus).

**Deliverables:**
- [x] Wire `input_focus`: WM sets focus to the frontmost app window on
  click/raise; -1 when focus is on the desktop, a menu, an alert, or the
  task manager; auto-clear on task death (Sprint 0 registry) — verified the
  full matrix live (kill/death of the focused task → focus clears → shell
  regains keys).  *The task-manager leg landed in Sprint 5; everything else here is
  `WmState::input_target` — a derived rule, so closing a menu or ending a drag
  restores the same focus.*
- [x] Keyboard path E2E: `kbdtest` receives keys via the routed queue and
  echoes them in its window (live: `aaa`).  *The NES-keyboard stretch is
  **not** done — deferred; the golden-checksum default path is untouched.*
- [x] Mouse path: WM translates absolute cursor → **content-local** coordinates
  and `input_push`es move/button events (kinds 2/3) to the focused task; apps
  opt in by polling `input_next`.  GUI-mode cursor stays WM-drawn; per-app
  cursor shapes out of scope.  *Deviation: delivery is to the focused task
  whichever kind it is (GUI **or** console), because no GUI app on disk reads
  input — GUI-only gating would have been untestable live; `kbdtest` echoes
  both kinds.  Coordinates are content-local, not surface-native.*
- [x] Input capture rules: alert / open dropdown / drag-resize take input away
  from the app (`input_target` → `None`); `input_push` to a dead/blocked task is
  a no-op (-1), never a wedge (kernel, Sprint 0 — re-verified by `de_probe`).
- [x] Contention audit: shell `read_line` during GUI mode — with no focus the
  shell keeps every key exactly as before (live: `q`/`w`/`x` typed at the
  prompt while an app window was open but unfocused); Ctrl+C is never routed
  (`keyboard_routing.rs`); `mouse` shell injection feeds the driver, so the WM
  sees it as its own cursor — one path, no double-delivery (live E2E used it).
- [x] Unit tests: focus matrix, capture rules, push-to-dead-task,
  window-local coordinate math (pure core) — 9 new `wm_core` tests, incl.
  `mouse_event_abi_matches_the_kernel` which `#[path]`-includes the kernel's
  `input.rs` so the mirrored `EV_MOUSE_*` constants cannot drift.
- [x] Selftest/E2E: `de_selftest` scripts the focus matrix; live QEMU proves
  key echo, content-local mouse coords, off-content suppression, button edges,
  desktop-click → shell, refocus, and focus-drop on task death.  *No separate
  `mousetest` probe — `kbdtest` covers both kinds, as the plan allowed.*

**Success — ✅ met:** typing in a focused window echoes; clicking the desktop
drops focus and the shell regains keys; re-clicking refocuses; a task that dies
on its own drops focus (exit banner + un-shaded title bar); mouse
clicks/moves inside a window arrive window-local and off-content moves are
suppressed; Ctrl+C still kills the foreground task from anywhere (never routed);
shell on serial still fully operable; regressions green (172 host + `qemu.rs`
10/10 + `SELFTEST PASS` + `DE_SELFTEST PASS`).  *Not met:* the NES-keyboard
stretch (deferred).  The task-manager focus leg landed in Sprint 5.*

---

### Sprint 5 — Task manager, E2E suite, perf audit, docs

**Goal:** The "some sort of task manager", the full-system proof, and the
docs that keep AGENTS.md honest.

**Deliverables:**
- [x] Task manager window (menu: `View ▸ Task Manager`, plus an icon on the
  desktop): list from `task_list` — id, name, state (running/sleeping/
  blocked/exited), uptime, window binding; row click = focus that window;
  **Kill** button → existing modal confirm alert → `task_kill`; Refresh
  button; live-updating (poll `task_list` each frame, dirty rows only)
  — *deviation: the poll is throttled to 500 ms + event-forced, not every
  frame, so Refresh has a job; see the work log*
- [x] Task manager is a *system* window: focus -1 while it's frontmost
  (its keys don't leak to apps), close box kills nothing
- [x] Full MCP-driven E2E (`qemu_start`, KVM — quote the accelerator, the
  TCG lesson): boot → desktop icons → launch console app → type → launch
  nes → scaled frame → resize → focus/task manager → kill via manager →
  Ctrl+C escape; screenshots at each stage (the `wm-screenshots/`
  convention → `de-screenshots/`)
- [x] `wasm-test/tests/qemu.rs`: a `qemu_test_de` covering the headless
  parts (spawn via shell-driven WM selftest mode, task_list/ps assertions,
  console capture of a known app's output) — the `qemu_test_ipc` pattern
- [x] Perf audit under KVM: icon grid repaint, console window drain+
  render, `win_blit` scaled 1×/2×/3×, 8-task scheduler round cost —
  numbers recorded in the work log (frame-budget table like WM Sprint 6)
- [x] Regression sweep: NES frame-12 golden, fib/primes/collatz/counter,
  `httpd` TCP, `qemu_test_ipc` error matrix, wm_core/userland/mouse/
  keyboard/i32_ops suites — all green
- [x] Docs: `AGENTS.md` (host-fn table +13, registry 67/96, epic status,
  DE note), `docs/architecture.md` (input routing diagram, surface
  composition, task lifecycle from wasm), this plan's status header, and a
  `docs/de_work.md` work log (the epic's running log, per convention)

**Success:** All selftests + E2E green on KVM; task manager lists/kills
live; screenshots document every milestone feature together; regression
sweep fully green; docs updated; work log records deviations and numbers.

---

## Test strategy (summary)

| Layer | Mechanism | Sprints |
|---|---|---|
| Input routing / capture / spawn core | pure `wasm/input.rs` + host-side unit tests (`#[path]` trick) | 0 |
| WM core (icons, binding, focus, scrollback, layouts) | pure `core.rs`, host `cargo test` — no wasm, no kernel | 1–4 |
| Task lifecycle from wasm | probe app (`kbdtest`/spawn probe) + `task_list`/`ps` assertions | 0–2 |
| Surface redirection | host_fb_blit attach/detach matrix; `task-run nes` unchanged-path check | 3 |
| Golden pixels | `fb_pixel` asserts in `wm selftest` (icon grid, terminal, letterbox) | 1–3 |
| In-module golden | NES frame-12 checksum unchanged (redirection inert when unattached) | 3 |
| Whole system | MCP QEMU (KVM): serial drive + `mouse` injection + screenshots; real mouse/keyboard manually in `run-qemu.sh debug` | 4–5 |
| E2E automation | `qemu_test_de` (spawn, list, console capture) following `qemu_test_ipc` | 5 |
| Regressions | NES checksum, fib/primes/collatz, httpd, ipc matrix, all host suites | 5 |

Determinism rules (inherited): fixed layouts, events fed synchronously
through the pure core, no wall-clock dependence, golden pixels at known
coordinates.

---

## Risk register

| Risk | Status | Notes |
|---|---|---|
| `MAX_INSTANCES` 2 → 8: static memory (2 MiB fiber stacks), JIT ctx ×8, IPC arrays, BSS growth vs the kernel memory map | **Resolved (Sprint 0)** | Pool raised to 8; BSS ~319 MiB fits `-m 1G`. The audit paid off: it found the 256 KiB fiber-stack overflow (zeroed `HOST_COUNT` via the stack-clash probe) → stacks now 2 MiB. See [`de_work.md`](de_work.md) Bug 2/3. |
| Scheduler fairness at 8 tasks (50 ms watchdog, round-robin) | **Measured (Sprint 5)** | All demo apps yield via `sleep_ms(0)` frame loops; shell stays a peer. A full 8-task yield round costs **26 µs** and an 8-task `task_list` poll block **30 µs** (KVM) — two orders of magnitude under the 16 ms frame budget, so fairness is not the constraint. A task that never yields is already watchdog-suspended (existing behavior). |
| `fb_blit` redirection breaks the NES golden path | **Designed around** | Redirection is per-slot and inert without `win_attach`; `task-run nes` takes the exact current path. Regression sweep + in-app checksum are the guard. |
| Surface memory (4 × 320×240×4 ≈ 1.2 MiB) | **Resolved (Sprint 3), budget raised** | Shipped as a fixed pool of 4 reusable **640×400×4** slots ≈ **3.9 MiB BSS** — the planned 320×240 cap would reject DOOM's 640×400 blit, and a bump arena cannot reclaim on task death. Still no-panic: pool-full is an explicit `-1` → `AlertKind::NoSurface`. ~2.7 MiB over the planned budget; BSS fits `-m 1G`. |
| Keyboard contention: shell vs focused app vs Ctrl+C | **Designed around (Sprint 0 rule)** | Priority: Ctrl+C (kernel kill) → focus queue → shell. Focus defaults to none, so out-of-the-box behavior is exactly today's. Focus auto-clears on task death. Documented so nobody "fixes" it by stealing keys globally. |
| An unlisted GUI app stomps the WM's framebuffer | **Resolved (Sprint 5)** | The plan's "else default 256×240" was not shipped: `gui_native_size` returns `None` for anything outside `GUI_APPS`, so such a task got no surface and its `fb_blit` wrote the *global* framebuffer straight over the desktop (GUI mode mutes VGA *text*, not `fb_blit`).  Sprint 5 ships the **guard**, not the default size: `host_fb_blit` rejects an unattached blit while another task owns GUI mode and notes the slot once (`[vga] fb_blit from task N rejected: …`), so the gap is loud instead of destructive.  `GUI_APPS` is still the manual table — adding a framebuffer app is still a WM edit, it just fails legibly now. |
| Mouse double-delivery (shell `mouse` injection vs WM-routed events) | Held | Injection feeds the *driver* (one cursor); the WM translates and pushes window-local events. Two layers, one source — no app ever sees raw packets. |
| Blocking keyboard input for tasks (`read_line` in a task) | Out of scope | Poll convention (`input_next`) covers demo apps; per-task blocking input needs the fiber-switch machinery re-applied to keyboard waits — a documented future sprint, not this epic. |
| Registry pressure | Held | 54 → 63 in Sprint 0 (9 new), → 64 with Sprint 2's `task_exit_code`, → **67** after Sprint 3's 3 surface fns (46 `env` + 14 `net` + 7 `ipc`); cap 64 → 96. |
| TCG vs KVM timing confusion | Held (known) | All perf numbers from the MCP QEMU (KVM), accelerator named explicitly (WM/NES-epic lesson). |
| IPC mailbox is one-request-per-callee; task manager polling could collide with app RPCs | Held | `task_list` is a read-only snapshot host fn, not IPC — no mailbox interaction. `ipc dump` still works over 8 slots (Sprint 0 check). |
| App-name collisions / duplicate `.wasm` on disk | Held | FAT root is flat and `pack-fs.sh` packs basenames — duplicates already collapse at pack time. WM dedupes by name defensively. |

---

## Out of scope (later epics)

- **Real app↔WM window protocol** — this epic's windows are kernel-mediated
  (surfaces, capture rings, input queues). A client-SDK window server over
  IPC (content push, event channels, input methods as exported functions)
  is the natural *next* epic and builds directly on this one's plumbing.
- Per-task blocking keyboard input (`read_line` semantics inside a task).
- Clipboard, drag-and-drop between windows, file-manager window, minimized/
  iconified windows, window-layout persistence.
- Cursor shape changes per app (resize arrows, I-beam), animations, themes,
  sound, multiple pointers, a real compositor for concurrent screen writers.
- Fonts beyond the 8×8 kernel FONT (scale-2 via `fb_text` remains the
  readability escape hatch); variable-resolution / HiDPI surfaces.
- Nested VMs as desktop citizens (the NES epic's golden path stays a
  standalone `task-run` demo; windowing it is Sprint 3's *integration*, not
  a re-architecture).

---

## Definition of Done (Milestone 1)

1. Desktop shows an icon per `.wasm` on disk; clicking launches a real task
   in a bound window; close-box kills it; pool-full alerts instead of
   failing silently.
2. `nes` renders scaled inside its window (drag/resize rescales live;
   maximize fills the screen) with the golden frame-12 checksum and full
   regression suite green; `doom` windowed.
3. Console apps (fib, greet, arith, primes, collatz, counter, hello) render
   in terminal windows with scrollback and exit banners; a probe app echoes
   typed keys when focused.
4. Keyboard and mouse route to the focused window only; Ctrl+C, the serial
   shell, WM menus, and alerts all keep working everywhere (focus matrix
   tested).
5. Task manager window lists live tasks and kills via confirm alert.
6. `wm selftest` (+ `qemu_test_de`) green; MCP screenshots document every
   feature; perf numbers recorded (KVM, accelerator named).
7. `AGENTS.md` + `architecture.md` updated (host fns, registry count, input
   routing, surfaces); `docs/de_work.md` work log written; this plan's
   status header reflects completion.