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
