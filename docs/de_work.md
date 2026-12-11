# DE work log

Running log of the DE epic (Desktop Environment — app icons, windows, input
routing, task manager; plan in [`DE_Agile_plan.md`](DE_Agile_plan.md)).  Kept
here so a future session can pick up without re-deriving.

---

## 2026-12-10 — Sprint 0: kernel plumbing

**Delivered:** the kernel can run 8 tasks; a task can spawn / kill / list
others and enumerate the disk; console output is capturable per task; input has
a routing target (focus registry + per-task event queues).  All before the WM
changes anything.  Two real bugs surfaced and were fixed — one JIT (mid-task
spawn), one a stack-overflow that the plan's own "fiber-stack audit"
deliverable predicted.  Every existing suite is green plus a new self-checking
probe (`de_probe`).

| Piece | Where |
|---|---|
| Pool expansion `MAX_INSTANCES` 2 → 8 (SLOT_MEM 8 × 32 MiB = 256 MiB; QEMU `-m 1G`) | `wasm/engine.rs` |
| Per-slot statics sized to 8: console rings, input queues, IPC mailboxes | `console.rs` `CONSOLE_SLOTS=8`, `input.rs` `INPUT_SLOTS=8`, `ipc.rs` `IPC_SLOTS=8` (each asserted `== MAX_INSTANCES` in `init_host_fns`) |
| 9 new host fns: `task_spawn` / `task_kill` / `task_list` / `task_self` / `fs_list` / `console_read` / `input_focus` / `input_push` / `input_next` | `wasm/engine.rs` — registry 54 → **63/96**, `MAX_HOST_FUNCS` 64 → 96 |
| Console capture: per-task 4 KiB ring, drop-oldest + sticky overflow flag, print-path tap; rings **survive task death** (exit-banner drain) until slot reuse | `wasm/console.rs` (new, pure core + `static mut` wrapper) |
| Input: per-task 32-event queues + focus registry; packed i64 events `(kind<<32)\|(a<<16)\|b` | `wasm/input.rs` (new, pure core + wrapper) |
| Keyboard focus routing: `feed()` gains one destination, **Ctrl+C never routed** (kernel kill) → focused task → shell queues | `drivers/keyboard.rs` (`ROUTE_KEY_HOOK`) |
| `spawn_task_full` / `task_id_of_instance` / `kill_by_instance` / `for_each_task_with_tick` | `wasm/task.rs` |
| JIT mid-task-spawn restore (see Bug 1) | `wasm/engine.rs::spawn` |
| Task fiber stacks 256 KiB → **2 MiB** (see Bug 2/3) | `wasm/engine.rs::TASK_STACK_SIZE` |
| Self-checking probe (spawns hello ×2, kills one, drains capture, exercises input) → `DE_PROBE PASS/FAIL` | `userland/test/de_probe.wat` |
| Unit tests: console ring (8), input queues/focus (12), keyboard routing priority (6) | `wasm-test/tests/{console,input,keyboard_routing}.rs` |

### Bug 1 — JIT globals clobbered by a mid-task spawn (`NULL SLOT`)

`compile_jit` does a *fresh publish*: it zeroes and rewrites the shared
`JIT_FN_TABLE` / `JIT_HOST_FN_TABLE` (and friends) for the module it just
compiled.  The IPC-epic per-slot `JIT_CTX` snapshots restore the running
task's tables at every **fiber switch** (`start_task` / `resume_task`), but
that never covered a spawn that happens *from inside a running task* — the
WM's icon click (`env.task_spawn`) is exactly that, and every prior spawn came
from the shell (kernel context, no live JIT code to disturb).  Spawning hello
from `de_probe` left the probe's own JIT code referencing the *new* module's
table → `[jit] NULL SLOT: direct call to uncompiled fn`.

**Fix:** after `compile_jit` + snapshot, `spawn` re-publishes the *caller's*
snapshot when the caller is a live task:

```rust
let cur = unsafe { CURRENT_TASK_SLOT };
if crate::wasm::task::is_task_slot(cur) { unsafe { restore_jit_ctx(cur); } }
```

This is load-bearing for the whole epic — Sprint 1's icon click hits it the
moment it lands.

### Bug 2 + 3 — stack overflow on the task fiber (`HOST_COUNT=0`, then wedge)

**Symptom.** `de_probe`'s *second* `task_spawn(hello.wasm)` failed with
`ImportNotFound` while the *first* (identical args) succeeded, and the system
then wedged (`rsp=0xffffffffffff`, unwovable backtrace) during the
console-read loop.

**Diagnosis.** A registry dump at the failure point showed `HOST_COUNT=0` —
the boot-time registry (63 entries) had been zeroed.  `HOST_COUNT` sits in
BSS immediately **below** `TASK_STACKS[0]`:

```
0x1151338  CURRENT_TASK_SLOT
0x1151398  HOST_COUNT          ← 24 bytes below TASK_STACKS[0]
0x11513b0  TASK_STACKS[0]      ← probe's fiber stack, grows DOWN
```

Disassembly of `spawn` showed Rust's **stack-clash probe** for a ~1.15 MiB
frame (`sub $0x126000,%r11` then a loop that `sub $0x1000,%rsp` /
`movq $0x0,(%rsp)` page-by-page).  `spawn`'s stack-local `Interpreter`
(~117 KiB: `jump_table[4096]`, `ctrl[768]`, the `MAX_FUNCS` arrays) plus the
`Instance` move-temporary, and `Interpreter::new`'s own ~312 KiB construction
frame (`sub $0x4e000`), peak at **~1.46 MiB**.  On the 3 MiB kernel stack
(shell spawns, boot) that fits; on the 256 KiB task fiber it underflows — and
the clash probe's page-zeroing walk marches past `TASK_STACKS[0]`'s base and
**writes zeros through `HOST_COUNT`** and the rest of the fiber-state BSS
below it.  Bug 2 (the zeroed registry) and Bug 3 (the corrupted
fiber-switch state → `rsp` garbage) are the same overflow.

**Fix.** `TASK_STACK_SIZE` 256 KiB → **2 MiB** (8 × 2 MiB = 16 MiB BSS; total
BSS ~319 MiB, fits `-m 1G`).  This is precisely the plan's Sprint 0
"fiber-stack audit … confirm against the kernel memory map" deliverable doing
its job.  Both bugs gone; `de_probe` → `DE_PROBE PASS`.

> **Watch this:** the probe zeroes the whole frame per spawn (~1.15 MiB of
> page touches).  Spawns are rare (icon clicks), so it's free in practice —
> but if `MAX_FUNCS` / `JUMP_SLOTS` / the `Interpreter` layout grow, the
> spawn frame grows with them and the 2 MiB budget must be re-checked (the
> comment at `TASK_STACK_SIZE` says so).  A latent cousin: critical statics
> sitting *below* `TASK_STACKS[0]` means any task that ever overflows its
> stack corrupts `HOST_COUNT` / the fiber-state block first — the 2 MiB
> margin is what keeps that theoretical.

### Deviations from the plan

- **Handle-based addressing, not task ids.** The plan's API table said
  `task_kill(id)` / `console_read(task_id)` / `input_focus(task id)`.  Every
  new fn is keyed by the **engine pool handle** that `task_spawn` returns —
  the same currency the IPC mailboxes use.  Rationale: console rings and
  input queues must outlive the task that owned them (an exit banner is
  drained *after* the task dies; a dead handle's queue is rejected, never a
  wedge), and handle-keying matches the IPC precedent.  `task_list` records
  carry the handle.
- **9 host fns, registry 63/96** — the plan body said "6 new (54 → 60)" while
  its own API table lists 8; I added a 9th, `task_self()` (the caller's own
  handle), so a probe/WM can address itself without a round-trip.
- **`-5 self` not implemented.** The plan listed a `-5` (spawner's own slot)
  error for `task_spawn`.  It isn't needed: a task spawning its own *name*
  just creates a fresh slot (a clone), which is harmless, and the meaningful
  guard — rejecting the non-task foreground/`run` context — is `-10`
  (`is_task_slot`), the same guard `ipc.call` uses.
- **Keyboard routing via a fn-pointer hook, not a direct call.** `keyboard.rs`
  must stay pure (host-side `#[path]` tests include it with no kernel deps),
  so it can't call `wasm::input` directly.  It exposes
  `ROUTE_KEY_HOOK: Option<fn(u16,u16)->bool>` + `set_route_hook`; the kernel
  installs `input::route_key` at boot (`init_host_fns`).  `None` (the host-test
  default) leaves `feed()` exactly as before the epic.  `tests/keyboard_routing.rs`
  includes *both* files and asserts the mirrored keycode constants agree.
- **QEMU `-m 512M` → `-m 1G`** (`tools/run-qemu.sh`, `tools/mcp-qemu/server.js`):
  BSS is now ~319 MiB (SLOT_MEM 256 + heap 20 + FILE_BUF 16 + JIT_BUF 8 +
  TASK_STACKS 16 + misc).
- **Spawn error matrix tested live, not host-side.** Spawn needs the kernel,
  FAT, JIT and fiber stacks — there's no pure core to `#[path]`-include.  The
  `-1`/`-4` error paths and the full spawn→kill→list→capture→input sequence
  are covered by `de_probe` on live QEMU instead of a host unit test.

### Verification (all green)

| Check | Result |
|---|---|
| Host suites: console 8 · input 12 · keyboard_routing 6 · keyboard 7 · mouse 6 · ipc 24 · wm_core 37 · i32_ops 9 · userland 10 | **119 passed** |
| `de_probe` (live): fs_list, task_self, spawn error matrix, spawn hello ×2, kill, console_read drain, input_push-focus-pop, dead-handle reject | **DE_PROBE PASS** |
| `wm selftest` (golden pixels, JIT 42 fns, mouse) | **SELFTEST PASS** |
| `task-run hello` / `fib 20` | `Hello from WASM!` / `6765` |
| `ps` (live task) · `task-kill` | listed · `task 0 killed` |
| IPC matrix via `ipc_srv` + `ipc_cli` | `add=7 sub=5 mul=42 fib(10)=55 fib(20)=6765` · **IPC_CLI OK** |
| NES golden frame-12 (JIT correctness, 156 fns, table_size 111) | **nz=32272 cks=17e70da5** (no MISMATCH) |
| Ctrl+C (PS/2 leftctrl+`c` via real i8042 → reworked `feed()`) | **`[task 0] killed (Ctrl-C)`** |
| `qemu.rs` E2E: hello·arith·collatz·counter·fib×2·primes·**httpd**·**ipc**·mouse_inject | **10/10 passed** |

### Known open items (non-blocking)

- **`[mouse] not detected (no aux device / no ack)`** at every boot this
  session, where the WM-epic log had shown `aux device present`.  `mouse.rs`
  is untouched by this sprint and QMP/`mouse`-command injection still works,
  so this looks like a QEMU-config / boot-timing quirk in the current MCP
  setup, not a code regression — but it predates a clean answer and is worth
  a look before Sprint 4 leans on the PS/2 path.
- **NES frame timing** read **32–39 ms/frame** this session vs the 17–18 ms
  KVM figure in `AGENTS.md`.  The golden checksum (correctness) is exact and
  nothing in this sprint touches NES's per-frame path, so this is environmental
  (the sandbox can't see `/dev/kvm` to confirm the MCP QEMU's accelerator).
  Quote the accelerator when comparing — re-measure under a confirmed-KVM
  session before treating it as a regression.

### Next — Sprint 1: desktop icons + click-to-launch

WM core icon model (`fs_list` at boot, `*.wasm` filter, grid), monogram tiles,
click → pending-spawn intent (pure core) executed by `lib.rs` via
`task_spawn`, window ↔ task binding, pool-full alert.  The Bug 1 JIT-restore
fix is what makes the icon click safe.
---

## 2026-12-10 — Sprint 1: desktop icons + click-to-launch

**Delivered:** the desktop shows an icon per `.wasm` app on disk (monogram tile +
name label, deterministic colour from a name hash); clicking an icon spawns the
app as a real task and opens a System-1-chrome window bound to it; closing that
window kills the task.  All launch/kill state lives in the pure core
(`Window.task`, pending spawn/kill intents) and `lib.rs` executes the intents via
`task_spawn` / `task_kill` — the core/lib split the epic is built on.  A new
`wm de` selftest golden-pixels the icon grid and scripts the whole launch path
with a fake handle (deterministic, in-module).

| Piece | Where |
|---|---|
| Icon model + column-major grid (6 cols) + monogram/tile-colour hashes | `userland/wm/src/core.rs` (`AppIcon`, `icon_cell`, `icon_area`, `name_hash`, `monogram_letter`, `tile_color`, `fmt_u32`) |
| `Window.task: Option<u32>` binding; `pending_spawn` / `pending_kill` / `pressed_icon`; `complete_spawn` | `core.rs` |
| press→highlight, click(release)→spawn intent, release-away cancels, close→kill intent | `core.rs` (`press` / `release` / `close`) |
| `AlertKind::Error` (single-button launch-failed alert) | `core.rs` + `lib.rs::alert_lines` |
| Disk discovery: `fs_list` → `*.wasm` (flags bit1), drop `wm`, strip `.wasm` | `lib.rs::discover_icons` |
| Icon rendering: tile + embedded 5×7 monogram font + label; pressed inversion | `lib.rs` (`draw_icons`, `FONT5X7`, `glyph_for`, `draw_glyph5x7`) |
| Intent-execution loop: `take_spawn`→`task_spawn`→`complete_spawn`; `take_kill`→`task_kill` | `lib.rs` main loop |
| Bound-window content placeholder ("running / task N") | `draw.rs` |
| `wm de` selftest (golden pixels + scripted launch path, fake handle) | `lib.rs::de_selftest` |
| 10 new core unit tests | `wasm-test/tests/wm_core.rs` |

### Notes (not deviations)

- **The monogram needs the embedded font** the plan calls for: the kernel's
  `fb_text` clamps scale to 2, so a prominent initial on a 48 px tile can't come
  from it.  `FONT5X7` (A–Z/0–9/'?') drawn as `fb_rect` blocks — the plan's
  "same trick as `CURSOR_ARROW`" — is the only route; it renders crisply at
  scale 6 (30×42 on the tile).
- **Click = press (highlight) + release (spawn intent)**, not spawn-on-press.
  The inverted tile is visible while the button is held (screenshot-confirmed),
  and releasing off the icon cancels — proper click semantics.
- **`test.wasm`** (a stray 935 KB build artifact, deliberately not committed)
  packs onto the disk and shows as an icon; harmless.

### Verification (all green)

| Check | Result |
|---|---|
| `cargo test` (wasm-test): wm_core 47 (10 new) · console 8 · input 12 · keyboard_routing 6 · keyboard 7 · mouse 6 · ipc 24 · i32_ops 9 · userland 10 | **139 passed** |
| `qemu.rs` E2E (hello·arith·collatz·counter·fib×2·primes·httpd·ipc·mouse_inject) | **10/10 passed** |
| `wm de` selftest (live QEMU) | **DE_SELFTEST PASS** |
| Live: desktop icon grid renders | screenshot: 17 icons, monograms + labels + colours |
| Live: press highlights icon | screenshot: `hello` tile inverts (black/white) |
| Live: click `hello` → real task + bound window | serial `Hello from WASM!` / `[task 1] done`; window "hello / running / task 1" |
| Live: close box on bound window | screenshot: window closed (kill intent recorded) |

### Next — Sprint 2: console windows (capture ring → terminal render)

---

## 2026-12-10 — Sprint 2: console windows

**Delivered:** a task-bound window renders its captured console output as a
terminal — black background, a fixed scrollback ring (no allocator), a block
cursor on the live bottom line, auto-scroll once output passes the bottom, and a
▲/▼ scroll-button strip to page back through history.  Typed input reaches the
focused app (`input_next` poll convention, verified with `userland/kbdtest`).
When a task dies its window keeps the output and appends an inverted
**"process exited (code N)"** banner — the code comes from a new
`env.task_exit_code` host fn, because `env.exit`'s argument used to be consumed
and thrown away.  `wm de` golden-pixels the console view + exit banner.

| Piece | Where |
|---|---|
| `EXIT_CODES` record + `note_exit_code` / `exit_code` / `exit_code_set` + `host_task_exit_code` | `kernel/src/wasm/engine.rs` |
| `host_exit` records the `env.exit(code)` argument; `spawn` clears the slot's code on reuse | `engine.rs` |
| normal return records the entry value — **only when no code is already set** | `kernel/src/wasm/task.rs` |
| `ConsoleView` scrollback ring, `format_exit_banner` (signed decimal, `i32::MIN`-safe), `mark_exited` / `note_task_gone`, `NO_EXIT_CODE` | `userland/wm/src/core.rs` |
| terminal render: bottom-aligned scrollback, block cursor, inverted exit banner, ▲/▼ buttons; **text clipped to the window** | `userland/wm/src/draw.rs` |
| drain loop (`console_read` → scrollback), `scan_exits`, `task_exit_code` import | `userland/wm/src/lib.rs` |
| `stack-size` 64 KiB → **1 MiB** (see Bug 1) | `userland/wm/.cargo/config.toml` |
| `exitcode.wasm` (exits 3) + `de_probe` step 9 (spawn → wait → assert code) | `userland/test/` |
| `kbdtest` probe app (polls `input_next`, echoes keys) | `userland/kbdtest/` |
| 1 new core unit test (`exit_banner_formats_the_code`) | `wasm-test/tests/wm_core.rs` |

### Bugs found & fixed

1. **WM wasm-memory overflow (the sprint's headline break).**  Adding
   `console: [ConsoleView; 8]` grew `WmState` 1,968 → **33,808 B**, but the WM's
   linear memory was pinned at 2 pages (128 KiB) by `stack-size=65536`.
   `wasm32-unknown-unknown` has **no stack guard**, so the overflow silently
   corrupted rodata/statics instead of trapping — `wm de` came up with
   `screen_w=0`, `icon_count=0` and `wm selftest` printed nothing.  Fixed by
   raising `stack-size` to 1 MiB (2 → 17 pages).  `SLOT_MEM` is sized by
   `MAX_MEM_PAGES`, so the pages a module requests cost **zero extra BSS**.
2. **Kernel clobbered the `env.exit` code.**  `host_exit` recorded the code, but
   `InterpError::Exited` surfaces as `TaskResult::Completed(None)`, and
   `task_step`'s normal-return path then overwrote it with `v.map_or(0, …)` — so
   every `env.exit(N)` was recorded as `0`.  Fixed with `engine::exit_code_set`:
   the normal-return write is skipped when a code is already recorded.  (A plain
   `exit_code() == -1` check can't be used — a task may legitimately exit `-1`.)
3. **`de_probe` step-9 wait loop read too early.**  The poll tested `$m` — left
   at `1` by step 7 — *before* refreshing it, so it broke on the first iteration
   and read the code before `exitcode.wasm` had run (`-1`).  Fixed by refreshing
   `task_list` before the test.
4. **Golden pixels.**  `wm de` "line ink" was off by one — the kernel 'f' glyph
   (`0x1C`) inks cols **3–5** under `row_bits >> (7 - col)`, not 2–4; the test
   comment was wrong too.  `wm selftest` "title bar pixel" now checks both focus
   states (a focused bar renders `FOCUS_BAR` grey).
5. **Console text overflowed the window.**  `fb_text` clips to the *screen* only,
   so a line longer than the window painted straight over the desktop.  Now
   clipped to the text area (`CON_PAD`-aware char budget).
6. **Untracked build config.**  `userland/wm/.cargo/config.toml` (and
   `userland/kbdtest/`) were untracked — `.gitignore` is `.*`.  A fresh clone
   would have built the WM with bulk-memory enabled, which `interp.rs` rejects.
   Force-added.

### Notes (not deviations)

- **Launch args are still `argc=0`** (zero-padded), so `fib`/`arith` show `x(0)`
  from a desktop click.  A `fib`-side default was tried and **rejected** — it
  breaks `fib_base_cases`, which needs `fib(0) == 0` reachable.  The fix is a
  WM-passed sentinel; left open in the plan (launcher-convention decision).
- **`read_char`/`read_line` in a task still block on the shell queues** — per-task
  blocking keyboard input is out of scope; the `input_next` poll convention
  covers what the demo apps need.

### Verification (all green)

| Check | Result |
|---|---|
| `cargo test` (wasm-test): wm_core 60 (1 new) · console 8 · input 12 · keyboard_routing 6 · keyboard 7 · mouse 6 · ipc 24 · i32_ops 9 · userland 10 | **142 passed** |
| `qemu.rs` E2E (hello·arith·collatz·counter·fib×2·primes·httpd·ipc·mouse_inject) | **10/10 passed** |
| `de_probe` step 9 (live QEMU): `task_exit_code(exitcode) == 3`, unknown handle `-1` | **DE_PROBE PASS** |
| `wm de` selftest (live QEMU) | **DE_SELFTEST PASS** |
| Live: icon click → console window with captured output | screenshot: `primes` output, clipped at the window edge |
| Live: exit banner | `process exited (code 0)` |
| Live: focus matrix (kbdtest) | app focused → keys echoed; desktop click → focus cleared → keys to shell; window re-click → focus restored |

### Next — Sprint 3: GUI windows (surface redirection, scaled composite)

---

## 2026-12-11 — Sprint 3: GUI windows (surfaces + scaled composite)

**Delivered:** GUI apps run *inside* their window.  A task the WM marks as a
GUI app gets a kernel **surface** (`env.win_attach`); every `env.fb_blit` it
issues is redirected into that surface instead of the shared framebuffer, and
the WM composites the surface into the window's content rect — nearest-neighbour
scaled, aspect preserved, letterboxed — with one `env.win_blit` per dirty
frame.  **Zero app changes:** `nes`/`doom`/`gb` still call `env.fb_blit` and
know nothing about windows, and a task with no surface attached takes today's
global-framebuffer path unchanged (`task-run nes.wasm` is byte-identical).

| Piece | Where |
|---|---|
| `SurfaceState` pool (4 reusable slots × 640×400×4 ≈ **3.9 MiB** BSS), `write_frame` stride copy, `static mut` wrappers | `kernel/src/wasm/surface.rs` (new, pure core + wrappers, `#[path]`-host-tested) |
| `blit_scaled_nearest` — nearest-neighbour scale into a clipped dest rect, one `WRITER` lock, explicit `src_stride` | `kernel/src/vga.rs` |
| `host_fb_blit` redirection (attached slot → surface, else today's path); `win_attach` / `win_blit` / `win_version`; auto-detach in `destroy`; `TASK_SLOTS == MAX_INSTANCES` assert | `kernel/src/wasm/engine.rs` |
| `GUI_APPS` table + `gui_native_size`, `GuiView` (surf / native size / version / exited / exit_code), `letterbox_rect`, `mark_gui` / `mark_gui_exited`, `note_task_gone` GUI branch, `AlertKind::NoSurface` | `userland/wm/src/core.rs` |
| `draw_window(…, gui: Option<&GuiView>, …)`; `draw_gui` — letterbox surround while running, centred exit banner once the task dies | `userland/wm/src/draw.rs` |
| attach at launch, `sync_gui_frames` (version poll → damage), composite in `paint_windows`, exhaustion alert | `userland/wm/src/lib.rs` |
| 14 host tests (pool attach/detach/exhaustion/re-attach, `write_frame` clamping) | `wasm-test/tests/surface.rs` (new) |
| 7 new core tests (`gui_native_size`, `letterbox_rect` ×3 incl. a contain-invariant property sweep, `GuiView` liveness, GUI exit banner, `NoSurface` buttons) | `wasm-test/tests/wm_core.rs` |
| `surface_probe.wat` — live QEMU probe of every surface fn + the error matrix | `userland/test/` |

### Deviations from the plan

1. **Fixed pool, not a bump arena — and 3.9 MiB, not 1.2 MiB.**  The plan
   sketched a bump arena at ≤ 320×240×4 ≈ 1.2 MiB.  A bump arena cannot reclaim,
   and this sprint must free a surface when its task dies (spawn/kill cycles),
   so the pool is 4 reusable slots; and DOOM blits **640×400**, which the
   320×240 cap would reject, so each slot is sized for it.  Same "no OOM panic —
   `-1` when exhausted" contract the plan asked for.  Cost: ~2.7 MiB more BSS
   than planned (still inside `-m 1G`).
2. **No default size for an unlisted GUI app.**  The plan said "known apps
   nes/doom/gb-wasm, else default 256×240".  `gui_native_size` returns `None`
   for anything unlisted, so such an app gets **no surface** and its `fb_blit`
   would hit the *global* framebuffer — stomping the WM's desktop (GUI mode
   mutes VGA *text*, not `fb_blit`).  Latent today (nes/doom/gb are the only
   framebuffer apps on disk) but it is a real hole; closing it means either a
   default size or a kernel-side "GUI mode ⇒ block unattached `fb_blit`" guard.
   **Left open for Sprint 5.**
3. **Registry is 67, not the planned 66.**  46 `env` + 14 `net` + 7 `ipc`.  The
   plan's Sprint-0 tally missed `task_exit_code` (Sprint 2), so its "+3 → 66"
   was already stale.  `MAX_HOST_FUNCS` stays 96.
4. **Exit banner instead of "repaint the last frame once more".**  The plan
   wanted `destroy` to bump the surface version so a window showing a dying
   app repaints it one last time.  Not implementable safely: keeping a freed
   surface's pixels readable races with slot reuse (a stale window index would
   then composite a *new* app's frames), and generation-counting that is more
   machinery than the feature is worth.  Instead `note_task_gone` switches the
   GUI window to the Sprint-2 banner state — centred **"process exited (code
   N)"** over the window background, window stays open until closed.
5. **`AlertKind::NoSurface` added (beyond the plan).**  Surface exhaustion gets
   its own flavor ("Surface pool full / app cannot window") rather than reusing
   `Error` ("Could not launch app") — the launch *succeeded*, only the windowing
   failed.  Single OK button, like `Error`.

### Notes (not deviations)

- **Launch the WM with `task-run wm.wasm`, not `run wm.wasm`.**  Under the
  synchronous `run` context the WM is a foreground instance, `is_task_slot` is
  false, and `env.task_spawn` returns **-10** — icon clicks can never launch
  anything.  Worth a line in the docs; cost a debugging detour.
- `sync_gui_frames` polls `has_surface()`, not `is_gui()`, so a dead app's
  window stops polling a detached surface (which would only ever report the
  out-of-range 0).
- Fixed an orphaned doc comment: Sprint 3's `sync_gui_frames` had been inserted
  between `arg_mode`'s doc comment and its `fn`, so the comment documented the
  wrong function.

### Verification (all green)

| Check | Result |
|---|---|
| `cargo test` (wasm-test): wm_core **67** (7 new) · surface **14** (new) · console 8 · input 12 · keyboard_routing 6 · keyboard 7 · mouse 6 · ipc 24 · i32_ops 9 · userland 10 | **163 host passed** |
| `qemu.rs` E2E (hello·arith·collatz·counter·fib×2·primes·httpd·ipc·mouse_inject) | **10/10 passed** |
| `surface_probe` (live QEMU): attach, redirection (version 0→1), nearest-neighbour 2×2→4×4 corner colours, error matrix (`-1`/`-1`/`-1`/`0`) | **SURFACE_PROBE PASS**, fails=0 |
| NES golden frame-12, **unattached** path (`run nes.wasm`) | `nz=32272 cks=17e70da5` — exact |
| NES golden frame-12, **attached** path (windowed) | `nz=32272 cks=17e70da5` — exact |
| `wm selftest` / `wm de` (live QEMU) | **SELFTEST PASS** / **DE_SELFTEST PASS** |
| Live: `nes` icon click → window, frame scaled inside, letterboxed | screenshot (System-1 chrome, title `nes`) |
| Live: `doom` icon click → window, TITLEPIC scaled at 640×400 | screenshot |
| Live: `task-kill` a GUI app → window shows the exit banner | screenshot: centred `process exited`, window stays open |

### Perf (MCP QEMU, `accel=kvm`)

The app's own blit stops being the bottleneck once windowed — the surface copy
is a plain memcpy into BSS, while `vga::blit_rgb32` does per-pixel
`write_volatile` stores into the framebuffer:

| Path | `blit=` per frame | `ms/frame` |
|---|---|---|
| unattached (`run nes.wasm`, fullscreen `blit_rgb32`) | 908–933 µs | 15–18 |
| attached (windowed, surface memcpy) | **19 µs** | 20 |

So the Sprint-3 pacing question is no longer about `fb_blit` — it is the WM's
`win_blit` nearest-neighbour composite, still unmeasured.  Measure that in
Sprint 5.

### Known open items (non-blocking)

- Surface-pool exhaustion is wired (alert) and unit-tested for geometry, but
  **not reachable live**: only 3 GUI apps exist on disk and the pool is 4.
- `letterbox_rect` / `gui_native_size` / the GUI exit-banner state are covered
  by host tests; the *rendered* banner is verified by screenshot only, not by
  `fb_pixel` golden asserts in a `wm selftest` GUI scenario.
- Focus is not cleared when a GUI app dies (`focus_idx` still points at the
  window).  The kernel's `input_focus` auto-clears, so no keys leak — the WM's
  own focus bookkeeping is Sprint 4's matrix.

---

## 2026-12-11 — Sprint 4: input routing & focus

**Delivered:** the focused window now *really* receives input.  One derived
rule — `WmState::input_target()` — answers "who gets the keyboard and the mouse
this frame": the focused window, unless an alert, an open dropdown, or an
in-progress drag/resize owns the input.  `lib.rs` mirrors it onto the kernel's
router (`input_focus`) and gates `input_push` with it, so capture is a property
of the state, not of bookkeeping: closing a menu or finishing a drag restores
the same focus without anything having to be remembered.  The mouse half is
new: the WM translates the absolute cursor to **content-local** pixels and
pushes move/button events (`env.input_push`, kinds 2/3) to the focused task.
A window whose task dies on its own loses focus — closing the Sprint-3 open
item.

| Piece | Where |
|---|---|
| `input_target()` — derived capture rules (alert / dropdown / drag-resize / focused window) | `userland/wm/src/core.rs` |
| `app_mouse(moved, pressed, released)` — content-local coords, suppression off-content, packed `[AppMouseEvent; 3]`; `EV_MOUSE_MOVE` / `EV_MOUSE_BUTTON` / `NO_MOUSE_EVENT` / `MOUSE_OUT_MAX` | `userland/wm/src/core.rs` |
| `update_cursor` now returns `(pressed, released, moved)` | `userland/wm/src/core.rs` |
| `note_task_gone` clears focus when the *focused* window's task died | `userland/wm/src/core.rs` |
| `sync_focus` routes via `input_target()`; new `deliver_mouse`; `env.input_push` import | `userland/wm/src/lib.rs` |
| `de_selftest` + the Sprint-4 focus matrix (menu / drag / chrome / content-local / task death) | `userland/wm/src/lib.rs` |
| `kbdtest` echoes mouse events too (kinds 2/3), so one probe proves the whole routed path | `userland/kbdtest/kbdtest.wat` |
| 9 new core tests incl. `mouse_event_abi_matches_the_kernel` (`#[path]`-includes the kernel's `input.rs` to assert the mirrored kind constants) | `wasm-test/tests/wm_core.rs` |

### Deviations from the plan

1. **Mouse goes to the focused task, GUI *or* console.**  The plan scoped mouse
   delivery to "the focused *GUI* task".  No GUI app on disk reads input at
   all, so GUI-only gating would have shipped a path that cannot be exercised
   live — the same class of gap as Sprint 3's unreachable pool exhaustion.
   `kbdtest` (a console app) now echoes both kinds, which proves WM →
   `input_push` → queue → `input_next` → app end to end.  The policy can be
   narrowed to GUI later if a console app ever misbehaves; nothing in the
   kernel cares which kind of task it is.
2. **Coordinates are content-local, not surface-native.**  The WM keeps the
   letterbox rect for compositing only; an app that renders a surface maps
   content-local → native pixels itself.  One coordinate space for every app,
   and no letterbox knowledge leaking into the ABI.
3. **Events are suppressed, not clamped, outside the content rect.**  A move or
   click on the title bar, a scroll button, the menu bar or another window is
   dropped rather than remapped, so an app never sees coordinates it cannot
   interpret — and a focused app is not flooded while the user works elsewhere.
   Verified live: a cursor crossing a window delivers exactly the in-window
   packet(s) and nothing else.
4. **Drag/resize suspends keyboard input too**, not just mouse.  The plan's
   wording tied the rule to "the press went to chrome"; one derived rule
   covering both is simpler and matches how a modal alert already behaves.
5. **`note_task_gone` clears focus** (closes the Sprint-3 open item: "focus is
   not cleared when a GUI app dies").  The kernel already cleared its router on
   the `destroy` funnel; the WM now stops claiming the handle too, so the title
   bar un-shades and `input_target` stops handing input to a dead slot.

### Notes (not deviations)

- The kernel side is **untouched**: queues, routing, and the auto-clear on task
  death are Sprint 0's and already unit-tested in `wasm-test/tests/input.rs`.
  Sprint 4 is entirely WM-side plus the probe app.
- `deliver_mouse` runs *after* the WM's own press/move/release state machine, so
  a press that landed on chrome — or opened a menu — is reflected in
  `input_target` before the app is asked about it; the same press is never both
  chrome and app.
- `app_mouse` returns the events packed from slot 0 (move, press, release) with
  `NO_MOUSE_EVENT` filler; `MOUSE_OUT_MAX` is exactly three wide, so the array
  cannot overflow.
- The mirrored `EV_MOUSE_*` constants are guarded by a host test that includes
  the kernel's `input.rs` — the same trick `keyboard_routing.rs` uses for the
  key codes — so the WM and the kernel cannot drift apart silently.

### Verification (all green)

| Check | Result |
|---|---|
| `cargo test` (wasm-test): wm_core **76** (9 new) · surface 14 · console 8 · input 12 · keyboard_routing 6 · keyboard 7 · mouse 6 · ipc 24 · i32_ops 9 · userland 10 | **172 host passed** |
| `qemu.rs` E2E (hello·arith·collatz·counter·fib×2·primes·httpd·ipc·mouse_inject) | **10/10 passed** |
| `wm selftest` / `wm de` (live QEMU, clean boot) | **SELFTEST PASS** / **DE_SELFTEST PASS** (`de` now scripts the focus matrix) |
| Live: `kbdtest` icon click → window opens focused (grey title bar) | screenshot |
| Live: keys typed while focused | `aaa` echoed in the window |
| Live: cursor moved inside the content | `mouse 148` / `48` — content-local |
| Live: cursor crossing the window | only the in-window packet delivered; off-content moves suppressed |
| Live: left press + release inside the content | `<down> 1` / `<up> 1` |
| Live: desktop click | title bar un-shaded; the next key reached the **shell** prompt, not the app |
| Live: window re-click | refocused; `z` echoed again |
| Live: task dies on its own (`collatz`) | exit banner **and** title bar un-shaded (focus dropped); shell regained keys |

### Known open items (non-blocking)

- **Stretch item not done:** the plan's optional "NES keyboard mode behind an
  arg" (keyboard → NES controller bits).  The default golden-checksum path is
  untouched; the mode is a real feature (input mapping + arg plumbing in
  `nes-wasm`) and did not fit alongside the routing work.  Left for later.
- **GUI-mode strand after `task-kill` — observed once, not reproduced.**  In the
  first live session, after `task-run wm.wasm` → `task-kill <id>`, every later
  `wm …` returned at `gui_acquire` (−1) and printed nothing at all.  A clean
  boot replaying the *identical* sequence (`wm selftest` → `task-run wm.wasm`
  → `task-kill` → `wm de`) passes, so this is not deterministic on the
  current kernel.  It is kernel-side (`GUI_TASK_SLOT` in
  `kernel/src/wasm/engine.rs`, a pre-existing path untouched by this sprint's
  diff).  Recorded with the repro steps because "a killed WM can never strand
  the shell" is a claim the docs make; Sprint 5's `qemu_test_de` should cover
  kill → relaunch.
- Mouse delivery is proven end to end by `kbdtest`'s echo, but no app *uses*
  the events yet; per-app cursor shapes are out of scope per the plan.
- `input_push` on a full queue drops the incoming event (kernel, Sprint 0).  A
  mouse-move flood could therefore starve keys in an app that never polls; not
  exercised by any app on disk.

---

## 2026-12-11 — Sprint 5: task manager, E2E suite, perf audit, docs

**Delivered:** a task manager — a *system* window listing every live task
(`env.task_list`), selectable by row, killable behind the existing modal
confirm alert — plus the epic's proof: a headless `qemu_test_de`, a KVM perf
audit of every WM hot path, and the GUI-stomp guard that closes the one
Sprint-3 open item.  The task manager needed **no kernel change**: it is built
entirely from host fns that already existed (`task_list`, `task_kill`,
`task_self`), and its model lives in the pure core, so all 16 new behaviours
are host-tested without a framebuffer.

| Piece | Where |
|---|---|
| `View ▸ Task Manager` menu item + `MenuAction::TaskManager` | `userland/wm/src/core.rs` |
| `WindowKind::{User, System}` — a system window is never a console or GUI window, and `input_target()` returns `None` for it | `userland/wm/src/core.rs` |
| `TaskRow` / `TaskManagerView` — rows from `task_list`, window binding, selection, poll throttle | `userland/wm/src/core.rs` |
| `open_task_manager` (idempotent), `sync_tasks` (dirty-rows-only), `tm_select`, `ask_kill`, `tm_refresh` | `userland/wm/src/core.rs` |
| `AlertKind::ConfirmKill` — two-button "Kill selected task?" confirm | `userland/wm/src/core.rs` |
| `AppIcon::system_icon` + `add_system_icon` — the `taskmgr` desktop icon | `userland/wm/src/core.rs` |
| `draw_task_manager` / `draw_tm_button` — header rule, columns, inverted selection, armed/grey Kill | `userland/wm/src/draw.rs` |
| `scan_tasks` — one `task_list` snapshot per frame feeds the rows *and* the exit scan | `userland/wm/src/lib.rs` |
| `perf` legs: icon grid, console drain+render, `win_blit` 1×/2×/3×, 1- and 8-task yield rounds, poll block | `userland/wm/src/lib.rs` |
| `de_selftest` task-manager block (golden pixels: system window, rows, selection, buttons, kill confirm, refresh, unbind on close) | `userland/wm/src/lib.rs` |
| `wm: gui_acquire failed` — the silent-exit diagnostic (Sprint-4 open item) | `userland/wm/src/lib.rs` |
| **GUI-stomp guard** — an unattached task's `fb_blit` is rejected (once) while another task owns GUI mode | `kernel/src/wasm/engine.rs` |
| 16 new core tests (76 → **92**) | `wasm-test/tests/wm_core.rs` |
| `qemu_test_de` — headless DE E2E (both selftests, `de_probe`, kill→relaunch, stomp guard) | `wasm-test/tests/qemu.rs` |
| `JIT_SCRATCH` — `compile_jit`'s 512 KiB scratch buffer moved off the never-freeing heap into BSS | `kernel/src/wasm/interp.rs` |
| `mem` shell command — heap / JIT / task-count readout for the two monotonic guest resources | `kernel/src/shell/commands/mem.rs` (+ `allocator::heap_used`, `engine::instance_count`) |

### How the task manager works

**One snapshot per frame, two consumers.**  `scan_tasks` in `lib.rs` calls
`env.task_list` once, decodes the 48-byte records into a `[TaskRow; MAX]`, runs
the existing exit scan over them, and hands the same array to
`WmState::sync_tasks`.  The manager and the "process exited" banners therefore
always agree — there is no second source of truth.

**Rows are derived, windows are joined.**  `task_list` reports *live* tasks
only; a dead one leaves the list entirely.  So `sync_tasks` appends synthetic
`TS_EXITED` rows for any window whose bound task has died (`console[i].exited
|| gui[i].exited`) and whose handle is absent from the live set.  That is why a
killed task stays visible in the manager as `exit 0 2` instead of vanishing —
the same "rings survive task death" property the console capture uses.

**System window, not an app window.**  `open_task_manager` sets
`WindowKind::System` and leaves `task: None`.  Both of those fall out of the
Sprint-4 design rather than needing new rules: `sync_focus` routes `-1` when
the focused window has no task, and `app_mouse` has nothing to deliver to — so
the manager's keys never leak to an app and its mouse events go nowhere.  The
close box kills nothing because there is no handle to kill.

**Damage stays proportional.**  `sync_tasks` diffs the new rows against the
previous ones: a row whose *identity* changed (handle/name/state) damages just
that row's rect; a poll where only the uptime clock moved damages the single
uptime strip; a change in row *count* damages the whole list rect once (which
also keeps the change inside the 8-deep damage set).  An idle manager repaints
nothing.

### Deviations from the plan

1. **Poll is throttled to 500 ms + event-driven, not "every frame".**  The plan
   said "poll `task_list` each frame".  At ~60 fps that is 60 `task_list` host
   calls per second to copy a table that changes when a task is spawned, killed,
   or blocks — and it would have made the **Refresh** button meaningless.  So
   `TaskManagerView::poll_due` throttles to `TM_POLL_MS = 500`, and
   `request_poll()` forces an immediate re-read on every event that *can* change
   the list (`add_window`, `close`, `note_task_gone`, opening the manager,
   pressing Refresh).  Live-updating is preserved; the button has a job.

2. **Exited rows are WM-derived, not kernel-reported.**  The kernel's
   `task_list` has no notion of a dead task (it is gone from the pool the moment
   `destroy` runs).  Adding an "exited" state would mean a kernel ABI change for
   something the WM can already infer from the console-capture ring and
   `task_exit_code`.  Kept WM-side; the cost is that an exited row disappears
   when its *window* is closed, not when the task died.

3. **The kill-confirm text is static.**  The plan implied the alert would name
   the task.  `AlertKind::ConfirmKill` renders "Kill selected task? / OK to
   terminate" — no name, no handle.  The alert body is a fixed string table
   (`alert_lines`), and threading a dynamic name through it would mean a
   variable-length alert for one caller.  The selected row is inverted while the
   alert is up, so the target is never ambiguous on screen.

4. **`win_blit` is measured against a zero-filled surface.**  The perf leg
   attaches a 256×240 surface to the WM's *own* slot and blits it 1×/2×/3×; the
   surface is never written by an app, so the numbers measure
   `vga::blit_scaled_nearest`'s copy loop, not a real app frame.  That is
   deliberate — the loop is content-independent (nearest-neighbour sampling has
   no early-out), so the µs/px figure transfers — but it is not a substitute
   for measuring a live NES or DOOM composite.

5. **The GUI-stomp guard rejects instead of defaulting.**  Sprint 3's open item
   offered two fixes: give unlisted GUI apps a default 256×240 surface, or
   reject an unattached `fb_blit` while GUI mode is held.  This ships the
   **guard** — `host_fb_blit` now checks `gui_owned_by_another(slot)` and, when
   true, notes the offending slot once instead of painting over the desktop.
   The default-surface option would have silently *succeeded* for `nes`/`doom`
   and hidden the fact that they are not in `GUI_APPS`; the guard makes the gap
   visible on serial.  `GUI_APPS` in the WM is still the only thing that
   attaches a surface, so adding a framebuffer app still requires a WM edit —
   but now the failure mode is a log line, not a corrupted desktop.

### Notes (not deviations)

- **The kernel diff is one `else if`.**  The stomp guard is four lines in
  `host_fb_blit` plus `gui_owned_by_another()` and a one-shot
  `note_unattached_blit()` (`STOMP_NOTED: AtomicBool`, so a 60 fps app produces
  exactly one line, not 60).  No host-fn signature changed; the registry is
  still **67 / 96**.
- **`wm: gui_acquire failed`** closes the Sprint-4 open item's *opacity*, not
  its cause.  GUI mode mutes the kernel's VGA text but not the serial console,
  so the line is visible exactly when it matters: a stranded `GUI_TASK_SLOT`
  now announces itself instead of returning silently.  The anomaly itself was
  re-verified **non-reproducible** across three clean boots
  (`wm selftest` → `task-run wm.wasm` → `task-kill` → `wm selftest` → PASS, and
  → `wm de` → PASS), and `qemu_test_de` now replays kill → relaunch on every
  run.
- **Idle cost is zero.**  GUI mode already protects the framebuffer from the
  kernel's text path, and `sync_tasks` damages nothing when the table is
  unchanged, so an open-but-idle task manager costs one `task_list` host call
  per 500 ms and no `fb_*` traffic.
- The task manager is `TM_MAX_ROWS = MAX_WINDOWS` deep, so it can never list a
  task whose window it cannot bind, and the row geometry helpers
  (`tm_row_rect`, `tm_kill_btn`, …) are the single source for both
  `Window::hit` and `draw_task_manager` — what is drawn and what is clickable
  cannot disagree.

### Bug found & fixed — the guest OOM-ed part-way through the suite

`qemu_test_de` passed on its own and hung inside a full `qemu.rs` run, and an
earlier ordering ended in `KERNEL PANIC: memory allocation of 524288 bytes
failed` during `qemu_test_ipc`.  Neither the DE test nor the IPC test was
wrong — the *guest* ran out of memory, and nothing in the kernel could say how
close it was.

**Measurement first.**  Added a `mem` shell command
(`kernel/src/shell/commands/mem.rs`, + `allocator::heap_used/heap_size` and
`engine::instance_count`) printing heap used/total, JIT used/total and the live
task count.  Both resources are monotonic — the bump heap's `dealloc` is a
no-op and `JIT_FILL` is never rewound — and neither had a readout.

```
boot                          heap  6984 / 20480 KiB (34%)   jit     0 / 8192 KiB
after the whole DE sequence   heap 13453 / 20480 KiB (65%)   jit  5960 / 8192 KiB
```

**Cause.**  `Interpreter::compile_jit` took its 512 KiB emitted-code scratch
buffer as `vec![0u8; MAX_FN_BYTES]` — **once per module compile** — on a heap
that never gives anything back.  `wm.wasm` compiles 84 functions and is launched
six times by the DE test, so the test alone walked the heap forward ~3.9 MiB of
pure scratch, on top of the ~7 MiB already spent at boot.  Ten smaller tests
before it added their own 512 KiB per compile, and `qemu_test_ipc`'s eight
spawn/kill cycles finished the job.

**Fix.**  The scratch is now a BSS array (`JIT_SCRATCH`, +512 KiB BSS) instead
of a heap `Vec`.  That is safe because `compile_jit` runs to completion
atomically: it makes no host calls, never yields, and already publishes the
whole-module `JIT_FN_TABLE` / `JIT_CTRL` globals — two concurrent compiles could
not coexist anyway.  It is the same reasoning that moved `JIT_CTRL` to BSS when
the control-frame limit went to 512.

```
after the whole DE sequence   heap  8204 / 20480 KiB (40%)   jit  5084 / 8192 KiB
```

**+6.3 MiB → +1.2 MiB** for the identical sequence, and the full suite
(11 tests, one shared guest) now runs green end to end.  Two things worth
keeping: the **JIT buffer is the tighter of the two** for spawn-heavy sessions
(8 MiB, and `wm.wasm` emits ~875 KiB per compile — the session above reached
84%), and `mem` is now the first thing to run when a long session degrades.

### Verification (all green)

| Check | Result |
|---|---|
| `cargo test` (wasm-test): wm_core **92** (16 new) · ipc 24 · surface 14 · input 12 · userland 10 · i32_ops 9 · console 8 · keyboard 7 · keyboard_routing 6 · mouse 6 | **188 host passed** |
| `qemu.rs` E2E — hello·arith·collatz·counter·fib×2·primes·httpd·ipc·mouse_inject + **`qemu_test_de`** | **11/11 passed** (24.6 s, one shared guest) |
| `run wm.wasm selftest` / `run wm.wasm de` (live QEMU, KVM) | **SELFTEST PASS** / **DE_SELFTEST PASS** |
| `task-run de_probe.wasm` — every DE host fn from a spawned task | **DE_PROBE PASS** |
| Live: `View ▸ Task Manager` opens the manager; rows `0 wm.wasm run 41 -` and `1 kbdtest.wasm wait 0 2` | screenshots `sprint5-view-menu`, `sprint5-tm-two-rows` |
| Live: row click selects (inverted) and arms **Kill**; clicking the bound window's row refocuses it | `sprint5-tm-selected` |
| Live: **Kill** → "Kill selected task? / OK to terminate"; OK → exit banner, row flips to `1 kbdtest exit 0 2`, Kill greys out | `sprint5-tm-kill-confirm`, `sprint5-tm-after-kill` |
| Live: manager opened with an empty pool | `sprint5-taskmanager-empty` (`no tasks`) |
| Live: **GUI-stomp guard** — `task-run wm.wasm` then `task-run nes.wasm` | exactly one `[vga] fb_blit from task 1 rejected: GUI mode is owned by another task (no window surface)`, desktop intact, `blit=0us/f` thereafter — `sprint5-gui-stomp-guard` |
| Live: `wm: gui_acquire failed - screen already owned` | observed firing when a second WM was launched while the first held GUI (the Sprint-4 silent-exit path, now legible) |
| Live: kill → relaunch of a running WM (the Sprint-4 strand anomaly) | **non-reproducible** across three clean boots; `qemu_test_de` now replays it every run |
| NES frame-12 golden, re-verified on this kernel | `nz=32272 cks=17e70da5` — unchanged |
| `mem` after the whole DE sequence | heap 8204/20480 KiB (40%), jit 5084/8192 KiB (62%) |

### Perf (MCP QEMU, `accel=kvm`, 1280×720)

`run wm.wasm perf` (as a *task* — the `win_blit` and yield legs need a task
slot).  µs per op; the timer is `env.uptime_ms`, so resolution is ±1 ms per leg.

| Leg | µs/op | over | Read |
|---|---:|---:|---|
| full desktop repaint (icons + 2 windows) | 16210 | 100 | **does not fit** the 16 ms budget — this is why the WM redraws damage only |
| one damaged window + menu/alert/cursor | 4529 | 1000 | the real idle-path cost |
| 18-icon grid | 1985 | 200 | ~110 µs per icon (tile + monogram + label) |
| console drain + render | 4615 | 200 | a full terminal repaint, not a diff |
| `win_blit` 256×240 → 256×240 | 1370 | 100 | 22.3 ns/px |
| `win_blit` 256×240 → 512×480 | 5200 | 100 | 21.2 ns/px |
| `win_blit` 256×240 → 768×720 | 11830 | 100 | 21.4 ns/px |
| yield round, 1 task | 3 | 300 | — |
| yield round, 8 tasks | 26 | 300 | scheduler fairness is not the constraint |
| `task_list` poll block, 8 tasks | 30 | 200 | the manager's whole per-poll cost |

`blit_scaled_nearest` is **content-independent** at ~21–22 ns per destination
pixel across all three scales, so a 640×400 DOOM window costs ~5.5 ms of the
16 ms budget in the composite alone — and the surface it copies out of is a
memcpy the app paid for already (Sprint 3's 19 µs vs ~910 µs).  The two legs
that *do* matter for pacing — the 8-task yield round (26 µs) and the manager's
poll block (30 µs) — are three orders of magnitude under budget.

### Known open items (non-blocking)

- **The bump heap still never frees.**  Sprint 5 removed the biggest per-spawn
  term (the 512 KiB JIT scratch), but `kernel/src/memory/allocator.rs` is still
  a bump allocator with a no-op `dealloc`: module bytes, wasm linear memory and
  every `Vec` a task allocates are reclaimed only when the guest reboots.  A
  session that spawns enough *large* modules will still walk into the ceiling —
  `mem` is how you see it coming.  Real fixes, in order of cost: a per-slot
  free list, or raising `HEAP_SIZE` (BSS is ~320 MiB against a 1 GiB `-m`).
- **`GUI_APPS` is still a manual table.**  The guard makes an unlisted
  framebuffer app fail loudly, but it does not make it work; adding one is
  still a WM edit (and a surface-pool budget question at 4 × 640×400×4).
- **The task manager does not sort or filter.**  Rows are in pool-handle
  order; with ≤ 8 tasks that is fine, and the plan did not ask for more.
- **No per-app frame-rate readout.**  `win_version` is the WM's only sync with
  an app's blit cadence; a "fps" column would need the manager to sample it per
  row per poll.

### Next — epic complete
