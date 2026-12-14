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

---

## Sprint 4 (first half) — window discovery (2026-12-14)

**Done for `nes`; `GUI_APPS` is reduced, not yet retired.** The discovery
mechanism is generic — what remains is migrating the last two apps.

### The design problem this had to solve

`GUI_APPS` supplies two facts the WM needs *before* the app runs: "is this a GUI
app" and "what is its native size." An app can only declare itself once it is
**running**, so self-declaration is inherently late. The resolution is that the
WM does not have to decide at launch:

- Every spawned task gets a window either way (`complete_spawn`), and a console
  window is the default.
- `discover_gui` runs each frame and **promotes** a window to GUI when its task
  appears in `win_list` with a surface.
- A console app never calls `win_open`, never appears in `win_list`, and keeps
  its terminal window.

So GUI-ness became a property the **app declares** rather than one the WM looks
up. The cost is a one-to-two-frame delay before promotion, which is invisible
next to the JIT compile the app is doing anyway.

### What changed

- **`userland/wm/src/lib.rs`** — `discover_gui()`, called each frame after
  `scan_tasks`. Polls `win_list`, and for each windowed task whose window is not
  already surface-backed, `mark_gui(wi, surf, nw, nh)` plus a damage rect so the
  promotion paints that frame. Idempotent, so the per-frame poll is cheap.
- **`userland/nes-wasm/src/lib.rs`** — `declare_window()`: `win_present()` first
  (no desktop → no-op, keeping `task-run nes.wasm` byte-for-byte unchanged), then
  `win_open(256, 240)`. Called beside the existing `enable_keyboard_mode()`
  startup hook. On failure it prints one line rather than failing silently.
- **`userland/wm/src/core.rs`** — `nes` removed from `GUI_APPS`; the const is
  re-documented as a **fallback** for apps that have not migrated. `doom` (C) and
  `gb` remain.

### Verification (MCP QEMU, KVM)

- **`task-run nes.wasm`** — golden frame-12 exact (`nz=32272 cks=17e70da5`),
  157/157, `ops/frame=0`. `win_present()` returns 0, so `declare_window()`
  no-ops and the global blit path is untouched.
- **Icon-click launch under the WM** — live-verified with injected PS/2 input:
  click the `nes` icon → the task spawns, self-attaches, and `discover_gui`
  promotes its window. Screenshot shows SMB3 compositing inside a window titled
  `nes`, **with `nes` absent from `GUI_APPS`**. Frame 2130 at 18–19 ms/frame,
  `ops/frame=0`, and **`blit=15–16 µs/f`** — the redirected-surface memcpy path,
  against ~26 µs/f on the global path under `task-run`. The blit getting
  *cheaper* is the independent confirmation that the redirect is active.
- `SELFTEST PASS`, `DE_SELFTEST PASS` with `discover_gui` in the frame loop.
- Host suite green; `tests/wm_core.rs::gui_native_size_known_and_unknown`
  updated to assert `nes` now reports `None` — the test encoded the old
  name-matching contract, so it had to change with it.

### What is left in Sprint 4

- ~~Migrate **`gb`** (Rust — same shape as `nes`) and **`doom`** (C, via the
  `doom-src/i_wasm.c` platform shim), then delete `GUI_APPS` and
  `gui_native_size` outright. That is the point E4's success criterion 4 is met.~~
  **Done — see the completion section below.**
- The surface-pool budget question (4 × 640×400×4 ≈ 3.9 MiB BSS) — settle or
  raise with a clear error.
- **Not verified:** the promotion path under a *console* app that happens to
  call `win_open` and fail, and two GUI apps competing for the 4 surface slots.

---

## Sprint 4 (completion) — `GUI_APPS` retired, 2026-12-14

The remaining two apps migrated and the table deleted, which is where success
criterion 4 ("a new GUI app is windowed with **no WM source edit**") is actually
met.

### What changed

- **`userland/gb-wasm/src/lib.rs`** — the same `declare_window()` shape as `nes`,
  at the Game Boy's native **160×144**, called beside `enable_keyboard_mode()`.
- **`userland/doom/doom-src/i_wasm.c`** — two import decls
  (`__attribute__((import_module("env"), import_name("win_present"/"win_open")))`)
  and, in `I_InitGraphics()` after the framebuffer `memset`, the same
  present-then-open pair at `screen_width × screen_height`. A negative `win_open`
  prints one line and falls through to the global path, exactly as the Rust side
  does.
- **`userland/wm/src/core.rs`** — **`GUI_APPS` and `gui_native_size` deleted.**
  The comment that replaces them says where the knowledge went: a future
  unwindowed framebuffer app is fixed by calling `win_present()`/`win_open()` in
  *that app*, not by editing the WM.
- **`userland/wm/src/lib.rs`** — the icon-click launch path no longer does a
  table lookup; every spawned task keeps its Sprint-2 console window until
  `discover_gui` promotes it.
- **`wasm-test/tests/wm_core.rs`** — `gui_native_size_known_and_unknown` deleted
  with the function it pinned (96 → 95 tests).

### A bug worth recording: the `#[no_mangle]` that was not

The first `gb` build produced a **589-byte** module exporting only
`declare_window`, and `[task 2] error: entry point not found in exports`. The
cause was the edit itself: `declare_window` was inserted *between* the
`#[no_mangle]` attribute and the `pub extern "C" fn main()` it annotated, so the
attribute moved onto the new function and `main` lost its export. Nothing in the
build catches this — wasm-pack succeeded, the module was valid, only the export
was gone. Moving the attribute back above `main` restored it (122297 bytes,
`func[215] <main>`). `nes` and `doom` were checked and unaffected.

The lesson is narrow but real: when adding a function next to an attributed one
in this codebase, re-read the two lines between the attribute and the `fn`.

### `qemu_test_de` lost its stomp subject

`qemu_test_de`'s GUI-stomp check picked `nes.wasm` because nes "is not in the
WM's `GUI_APPS` table". Sprint 4 invalidated that premise twice over: the table
is gone, and nes now declares its own window, so it is **never** rejected — the
test would have waited forever for a line that cannot come.

Rather than find another shipping app that happens not to declare (there is none,
by design), the subject is now **`userland/test/stomp.wasm`**: it calls
`env.fb_blit` in a yield loop and deliberately never declares, so it is
unwindowed *by construction*. A yield per pass keeps the preemption watchdog from
having to force-suspend it, and the loop keeps the task alive for the test's
`task-kill`.

### Verification (MCP QEMU, KVM)

- **`gb` icon-clicked under the WM** — 255/255 functions, composites inside a
  window titled `gb`, and **animates**: Nintendo logo → POKEMON RED title screen
  across two screenshots. This is the migration that had failed earlier in the
  session (the `#[no_mangle]` bug), re-verified after the fix.
- **`doom`** — windowed with the title screen (marine + logo + id Software) at
  562/562, zero rejects, `GUI_APPS` entirely absent from the build.
- **`stomp.wasm`** — `task 1 spawned: stomp.wasm` → `STOMP blitted (unwindowed
  on purpose)` → `[vga] fb_blit from task 1 rejected: GUI mode is owned by
  another task (no window surface)` → `task 1 killed`. The rejection names the
  fixture's slot, which is what the test asserts.
- **`nes` under the WM** — golden frame-12 exact (`nz=32272 cks=17e70da5`),
  157/157, `ops/frame=0`, and **no rejection**: it declares and attaches, which
  is precisely why the old test could not work.
- `SELFTEST PASS`, `DE_SELFTEST PASS`, `DE_PROBE PASS`, `WIN_PROBE PASS`; WM
  compiles **87/87** (one fewer function than before — the deleted lookup).
- Host suite **118/118** green.

### Known gap, deliberately not closed

The WM only ever windows tasks **it spawns**. `scan_tasks` decodes `task_list`
to detect task death and feed the task manager; it never opens a window for a
task that appeared on its own. So `task-run nes.wasm` while the WM runs shows no
window — which was also true before Sprint 4, but the failure mode changed:

- **Before:** nes blitted globally, the stomp guard rejected it loudly, desktop
  intact.
- **Now:** nes attaches a surface **nobody composites**. Invisible, desktop
  intact, `blit=13–19 µs/f` (the redirected path). Quieter, not better.

Two things make this acceptable to leave: the desktop is still safe either way,
and closing it means the WM opening a window for an external task — a real design
decision (where does it go, what size, is it focused?) that belongs with the SDK
sprint, not bolted onto the migration. Note also that the guard's diagnostic is
**one-shot per boot** (`STOMP_NOTED`), so even before Sprint 4 a *second*
unwindowed blitter was silent.