# AGENTS.md — WASM-First OS

> Bare-metal Rust kernel. WebAssembly as the system ABI. Sprints 1–4 + A–E, G (runtime completeness, isolation, scheduling, persistent FS, networking, in-OS WAT assembler) are complete.
Sprint F (JIT compilation) is complete — plan in [`JIT_Agile_plan.md`](JIT_Agile_plan.md), work log in [`docs/jit_work.md`](docs/jit_work.md). NES emulator: 1200ms/frame interpreted → **17–18ms/frame under KVM** (~65×), zero interpreter ops/frame, golden frame-12 checksum asserted in-module.
Game Boy emulator (`userland/gb-wasm`, `rgy` crate): renders video on the VGA framebuffer — **249/249** functions JIT-compiled, ~11 ms/frame, animated title screen — after two kernel JIT fixes (capacity limits, and the `unreachable` trap path that silently returned 0); see § [JIT notes](#jit-notes-capacity-limits-and-the-unreachable-trap) and [`docs/jit_work.md`](docs/jit_work.md) § 8. Audio is not implemented; joypad input is wired but unexercised.
DOOM (`userland/doom`, id Software's source compiled to wasm): renders video on the VGA framebuffer — **448/448** functions JIT-compiled, attract mode cycling `TITLEPIC → HELP2 → CREDIT` at 640×400 — after two kernel changes (SSE enablement, function caps) and a batch of platform-shim fixes; see § [DOOM port](#doom-port-sse-bring-up-and-function-caps) and commit `ebb32dd`. Input is **not** wired, so it cannot be played yet.
WM epic: Sprint 0 (PS/2 mouse + keyboard, signed off on real hardware), Sprint 1 (first pixels: `userland/wm` desktop + menu bar + mouse-tracking cursor under exclusive-screen "GUI mode"), Sprint 2 (windows: System-1 chrome, drag, raise, close), Sprint 3 (edge/corner resize with min-size clamp, zoom maximize/restore), Sprint 4 (menu bar with dropdowns, hover highlight, New/Close Window actions, input capture) and Sprint 5 (modal alerts: centered info/confirm dialogs with drop shadow + inverted default button, modal input blocking, menu triggers; golden-pixel `wm selftest`) are complete — work log in [`docs/wm_work.md`](docs/wm_work.md).
IPC epic (WASM apps calling functions in other WASM apps): Sprint 0 (kernel mailbox RPC core — `ipc.call` blocking caller, poll/`respond` callee API, blocked-task scheduler state), Sprint 1 (`userland/ipc_srv` + `ipc_cli`, first live cross-task RPC under QEMU; surfaced and fixed JIT multi-module context isolation — per-slot JIT ctx snapshots + per-task host-call state — and entry-arg zero-padding), and Sprint 2 (full error-matrix E2E test `qemu_test_ipc`, A→B→A cycle guard `-9`, `ipc dump` shell command) are complete — plan in [`docs/IPC_Agile_plan.md`](docs/IPC_Agile_plan.md), work log in [`docs/ipc_work.md`](docs/ipc_work.md).
DE epic (Desktop Environment — desktop icons, windows per app, input routing, task manager): Sprint 0 (kernel plumbing — task pool `MAX_INSTANCES` 2 → **8**, spawn/kill/list + `fs_list` + console-capture rings + input focus/queues host fns, 9 new `env` built-ins; surfaced and fixed JIT mid-task-spawn context restore and a task fiber-stack overflow — 256 KiB → **2 MiB** per slot), Sprint 1 (desktop icons + click-to-launch — an icon per `.wasm` on disk with monogram tiles, click → real task + System-1 bound window, close → kill; `wm de` golden-pixel selftest), Sprint 2 (console windows — captured output rendered in terminal-style windows with a drain loop + scrollback, typed input routed to the focused app, and exit banners; new `env.task_exit_code` host fn so `env.exit(code)` survives task death; surfaced and fixed a silent wasm-memory overflow — the WM's `stack-size` was below its own `WmState` — and a kernel clobber of the `env.exit` code by the normal-return path), and Sprint 3 (GUI windows — a kernel **surface pool** (`kernel/src/wasm/surface.rs`, 4 reusable 640×400 slots) plus `env.win_attach`/`win_blit`/`win_version`; `host_fb_blit` redirects an attached task's blits into its surface so `nes`/`doom`/`gb` render **scaled inside their windows with zero app changes**, an unattached task keeps today's global path; golden frame-12 checksum exact in both paths) are complete; Sprints 4–5 (input routing, task manager) are planned — plan in [`docs/DE_Agile_plan.md`](docs/DE_Agile_plan.md), work log in [`docs/de_work.md`](docs/de_work.md).

---

## Host Functions (registered under "net")

| Name | Signature | Behaviour |
|---|---|---|
| `"listen"` | `(param i32) → i32` | TCP listen on port; returns listen-socket handle or -1 |
| `"connect"` | `(param i32 i32) → i32` | TCP active connect (ip_u32_le, port); returns handle or -1 |
| `"accept"` | `(param i32) → i32` | Accept a pending connection (non-blocking); returns conn handle or -1 |
| `"recv"` | `(param i32 i32 i32) → i32` | Receive into memory (handle, ptr, cap); returns byte count, or -1 if no data is pending or on error |
| `"send"` | `(param i32 i32 i32) → i32` | Send from memory (handle, ptr, len); returns bytes sent or -1 |
| `"close"` | `(param i32) → i32` | Close TCP connection; returns 0 on success, -1 on error |
| `"status"` | `(param i32) → i32` | Socket state: 0=closed/invalid, 1=listen, 2=handshaking (SYN sent/recv), 3=established, 4=teardown |
| `"get_ip"` | `() → i32` | Kernel IP as u32 little-endian (0 if DHCP not yet bound) |
| `"set_ip"` | `(param i32) → i32` | Manually set the kernel IP (ip_u32_le); always returns 0 |
| `"udp_bind"` | `(param i32) → i32` | Bind UDP socket to port; returns handle or -1 |
| `"udp_connect"` | `(param i32 i32 i32) → i32` | Set UDP remote (handle, ip_u32_le, port); returns 0 or -1 |
| `"udp_send"` | `(param i32 i32 i32) → i32` | Send UDP datagram (handle, ptr, len); returns bytes sent or -1 |
| `"udp_recv"` | `(param i32 i32 i32) → i32` | Receive UDP datagram (handle, ptr, cap); returns byte count, or 0 if none pending or on error (non-blocking) |
| `"udp_close"` | `(param i32) → i32` | Close UDP socket; always returns 0 |

## Host Functions (registered under "ipc")

Inter-task RPC (IPC epic): a task calls an exported function of another task by name. The caller blocks in a kernel mailbox and resumes with the callee's result; the callee polls and responds from its own loop. The kernel only moves messages — it never re-enters another task's interpreter. Plan: [`docs/IPC_Agile_plan.md`](docs/IPC_Agile_plan.md).

| Name | Signature | Behaviour |
|---|---|---|
| `"call"` | `(param i32 i32 i32 i32 i32 i32 i32) → i64` | Blocking RPC: `(callee_name_ptr, callee_name_len, func_name_ptr, func_name_len, args_ptr, argc, timeout_ms)`. Copies the request into the callee's kernel mailbox and blocks the caller (`timeout_ms ≤ 0` = forever); returns the callee's result, or a negative error code (-1 no task, -2 self, -3 timeout, -4 callee died, -5 mailbox busy, -6 bad ptr, -7 argc, -8 not exported, -9 call cycle, -10 foreground context). |
| `"status"` | `() → i32` | Last `ipc.call` status for this task: 0 = ok, negative = error code (disambiguates a legitimately-negative result) |
| `"recv"` | `() → i32` | 1 if a request is pending for this task, 0 if none (peek, non-blocking — the `net.recv` pattern) |
| `"argc"` | `() → i32` | Arg count of the pending request (0 if none) |
| `"arg"` | `(param i32) → i32` | Arg `i` of the pending request (0 if out of range) |
| `"func_name"` | `(param i32 i32) → i32` | Copy the pending request's function name into callee memory (dst, cap); returns bytes copied, -1 if none |
| `"respond"` | `(param i64) → i32` | Complete the pending request with `result` and unblock the caller; 0 on success, -1 if no request is pending |

## Host Functions (registered under "env", DE epic)

Desktop Environment plumbing (DE epic, Sprint 0): a task can spawn/kill/list sibling tasks, enumerate the FAT disk, capture another task's console output, and route/queue input. All new fns are keyed by the **engine pool handle** returned by `task_spawn` (the same currency the IPC mailboxes use), not raw task ids. Plan: [`docs/DE_Agile_plan.md`](docs/DE_Agile_plan.md), work log in [`docs/de_work.md`](docs/de_work.md).

| Name | Signature | Behaviour |
|---|---|---|
| `"task_spawn"` | `(param i32 i32 i32 i32 i32) → i32` | `(name_ptr, name_len, args_ptr, argc, flags)` — spawn `<name>.wasm` from the FAT root as a new task (reuses `start_task`'s load + fiber setup; JIT ctx of the caller is restored after the fresh publish). Returns pool handle ≥ 0, or negative: -1 no such file / spawn failed, -2 pool full, -3 bad name ptr/len, -4 bad argc, -10 foreground (`run`) context (same `is_task_slot` guard as `ipc.call`). `flags` bit0 = enable console capture. |
| `"task_kill"` | `(param i32) → i32` | Kill the task at pool handle (same `destroy` funnel as shell `task-kill` / Ctrl+C, so GUI auto-release, IPC waiter cancel, and JIT cleanup all fire). 0 on success, -1 invalid/dead handle. |
| `"task_list"` | `(param i32 i32) → i32` | Copy up to `cap` task records `(handle, name[32], state, uptime_ms, flags)` into caller memory; returns count. Read-only snapshot — no mailbox contention with IPC. |
| `"task_self"` | `() → i32` | The calling task's own pool handle (so a probe/WM can address itself without a round-trip). |
| `"fs_list"` | `(param i32 i32) → i32` | Copy up to `cap` directory entries `(name[32], size, is_dir, flags)` from the FAT root into caller memory; returns count. Flags bit1 = is a `*.wasm` app. Mirrors the shell `ls` path (`fat_list_path`). WM filters `*.wasm` and drops its own name. |
| `"console_read"` | `(param i32 i32 i32 i32) → i32` | `(handle, dst, cap, clear)` — drain up to `cap` bytes from a task's 4 KiB capture ring into caller memory; returns bytes copied, -1 invalid handle. `clear` truncates the ring after the read. Ring drops oldest on overflow with a sticky flag; rings **survive task death** (exit-banner drain) until slot reuse. |
| `"input_focus"` | `(param i32) → i32` | Set the keyboard-routing target to a pool handle (-1 = shell keeps keys). Focus clears automatically when the focused task dies. |
| `"input_push"` | `(param i32 i32 i32 i32) → i32` | `(handle, kind, a, b)` — inject an event into a task's queue; -1 if the handle is dead. kind: 1 = key (a = keycode, b = modifiers), 2 = mouse move (a/b = x/y), 3 = mouse button (a = mask, b = up/down). |
| `"input_next"` | `() → i64` | Pop the next queued event for the *calling* task: packed `(kind << 32) \| (a << 16) \| b`; 0 if none. Non-blocking (the `net.recv` pattern). |
| `"task_exit_code"` | `(param i32) → i32` | Exit status recorded for the task at pool handle `handle`: the code passed to `env.exit`, or the entry function's return value for a normal return, else `-1` (trapped / killed / never run). Survives task death until the slot is reused by `spawn`. Read by the WM to render "process exited (code N)". |

| `"env"` `"win_attach"` | `(param i32 i32 i32) → i32` | *(Sprint 3)* `(handle, w, h)` — claim a surface slot for the task at pool handle `handle` and mark it **surface-redirected**: its `env.fb_blit` now copies into the surface instead of the global framebuffer. Returns the **surface index** ≥ 0, or -1 (bad handle, zero/over-max size, pool full). Pool: 4 reusable slots × 640×400×4 (`kernel/src/wasm/surface.rs`). Detaches automatically on task death; re-attaching resizes in place. |
| `"env"` `"win_blit"` | `(param i32 i32 i32 i32 i32) → i32` | *(Sprint 3)* `(surf, dx, dy, dw, dh)` — nearest-neighbour scale the whole surface into the framebuffer rect, clipped to the screen, one `WRITER` lock (`vga::blit_scaled_nearest`). Aspect ratio is the caller's job — the WM passes the letterboxed rect. Returns 0, or -1 for an invalid/detached surface. |
| `"env"` `"win_version"` | `(param i32) → i32` | *(Sprint 3)* The surface's update counter, bumped on every redirected blit — the WM's only sync with the app's blit cadence (no locks held across tasks). 0 when out of range. |

Registry capacity: `MAX_HOST_FUNCS = 96` (currently 46 `env` + 14 `net` + 7 `ipc` = **67** built-ins are registered).

## Implementation note

All 67 built-in host functions are registered in `kernel/src/wasm/engine.rs` via `init_host_fns()`:
- `env.print`, `env.print_int`, `env.print_i64`, `env.print_char`, `env.print_hex`
- `env.yield`, `env.sleep_ms`, `env.uptime_ms`, `env.wasm_opcount`, `env.exit`
- `env.jit_oob_count`, `env.jit_ci_count`, `env.jit_ci_no_jit_count`
- `env.jit_miss_count` — interpreter entries for JIT-compiled functions (target: 0)
- `env.func_call_count` — total interpreter `call` dispatches (hot-interpreter-path signal)
- `env.read_char`, `env.read_line`, `env.args_get`, `env.fs_read`, `env.fs_write`, `env.fs_size`
- `env.fb_set_pixel`, `env.fb_present`, `env.fb_blit`
- `env.fb_blit_us` — cumulative µs spent in framebuffer blits (Sprint 6 audit)
- `env.fb_blit_calls` — number of `fb_blit` calls since boot
- `env.mouse_state` — packed PS/2 cursor state (WM epic, Sprint 0): bits 0–15 x, 16–31 y, 32–34 button mask
- `env.fb_rect`, `env.fb_text`, `env.fb_dims`, `env.fb_pixel` — framebuffer fast paths (WM epic, Sprint 1): clipped solid fill, 8×8-font text from wasm memory, dimensions, readback
- `env.gui_acquire`, `env.gui_release` — exclusive screen ownership (WM epic, Sprint 1): while held, kernel VGA `_print`/`clear_screen` are muted (serial unaffected); auto-released in `engine::destroy`, so a killed GUI task can never strand the shell
- `net.listen`, `net.connect`, `net.accept`, `net.recv`, `net.send`, `net.close`, `net.status`
- `net.get_ip`, `net.set_ip`, `net.udp_bind`, `net.udp_connect`, `net.udp_send`, `net.udp_recv`, `net.udp_close`
- `ipc.call`, `ipc.status`, `ipc.recv`, `ipc.argc`, `ipc.arg`, `ipc.func_name`, `ipc.respond` — inter-task RPC (IPC epic, Sprint 0): mailbox state machine in `kernel/src/wasm/ipc.rs` (pure, host-side unit-tested); the caller blocks via the same fiber switch `env.yield` uses; `engine::destroy` unblocks waiters of a dead callee (`cancel_waiters_for`), and `scheduler.rs` expires deadlines (`ipc::pump`).  Sprint 2: `submit` rejects A→B→A wait chains at block time (`would_cycle` → -9), and the `ipc dump` shell command prints each slot's mailbox + blocked record
- `env.task_spawn`, `env.task_kill`, `env.task_list`, `env.task_self`, `env.fs_list`, `env.console_read`, `env.input_focus`, `env.input_push`, `env.input_next` — DE epic plumbing (Sprint 0): console-capture rings + input focus/queues in `kernel/src/wasm/console.rs` / `kernel/src/wasm/input.rs` (both pure cores + `static mut` wrappers, host-side unit-tested); keyboard routing via a fn-pointer hook (`keyboard::ROUTE_KEY_HOOK` ← `input::route_key`) so the driver stays pure, with **Ctrl+C never routed**; `spawn`'s JIT restore fix (re-publish the caller's `JIT_CTX` after a mid-task spawn's fresh compile) is what makes icon-click launch safe
- `env.task_exit_code` — DE epic (Sprint 2): the exit status recorded per pool slot in `EXIT_CODES` (`kernel/src/wasm/engine.rs`).  `host_exit` records the `env.exit(code)` argument and `task_step` records a normal return's value — but only when no code is already set, so the normal-return path does not clobber an explicit `env.exit`.  Cleared on `spawn` (slot reuse); `-1` means "none" (trapped / killed / never run).  Read by the WM to render the console window's "process exited (code N)" banner
- `env.win_attach`, `env.win_blit`, `env.win_version` — DE epic (Sprint 3): GUI window surfaces.  `kernel/src/wasm/surface.rs` (new — pure `SurfaceState` pool + `write_frame`, `static mut` wrappers, host-side unit-tested via `#[path]`); `host_fb_blit` consults `surface::surface_of_task(CURRENT_TASK_SLOT)` and redirects into the surface when attached, else takes today's global path (so `task-run nes.wasm` is unchanged).  `vga::blit_scaled_nearest` does the WM's scaled composite in one `WRITER` lock.  `engine::destroy` detaches a dying task's surface.  Side effect worth knowing: the redirected blit is a memcpy into BSS and is ~48× *cheaper* than `blit_rgb32`'s per-pixel `write_volatile` (19 µs vs ~910 µs per 256×240 frame under KVM)

DE-epic notes (Sprint 0):
- Task pool `MAX_INSTANCES = 8` (`kernel/src/wasm/engine.rs:472`) — was 2.  Per-slot statics sized to 8: console rings (`console.rs`), input queues (`input.rs`), IPC mailboxes (`ipc.rs`), each asserted `== MAX_INSTANCES` in `init_host_fns`.  BSS ~319 MiB → QEMU needs `-m 1G` (`tools/run-qemu.sh`, `tools/mcp-qemu/server.js`).
- Task fiber stacks `TASK_STACK_SIZE = 2 MiB` (was 256 KiB).  A task-context `spawn` peaks at ~1.46 MiB (`spawn`'s ~1.15 MiB stack-local `Interpreter` + `Instance` move-temporary, plus `Interpreter::new`'s ~312 KiB construction frame); Rust's stack-clash probe *zeroes* each 4 KiB page of the frame, so a 256 KiB fiber underflowed and marched zeros through `HOST_COUNT` + the fiber-state BSS below `TASK_STACKS[0]`.  Re-check the budget if `MAX_FUNCS` / `JUMP_SLOTS` / the `Interpreter` layout grow (the comment at `TASK_STACK_SIZE` says so).  See `docs/de_work.md` Bug 2/3.

DE-epic notes (Sprint 3):
- **Launch the WM with `task-run wm.wasm`, not `run wm.wasm`.**  Under the synchronous `run` context the WM is a foreground instance, so `is_task_slot` is false and `env.task_spawn` returns **-10** — icon clicks can never launch anything.
- Surface pool is 4 reusable slots × 640×400×4 ≈ **3.9 MiB BSS** (`SURF_BUF`), not the plan's bump arena at 320×240 ≈ 1.2 MiB: a bump arena cannot reclaim on task death, and DOOM blits 640×400.  Re-check if a bigger app appears.
- **An unlisted GUI app stomps the desktop.**  `GUI_APPS` in `userland/wm/src/core.rs` is the only thing that attaches a surface; a framebuffer app outside that table gets no surface, and GUI mode mutes VGA *text* but not `fb_blit`, so it paints over the WM.  Latent (nes/doom/gb are the only framebuffer apps on disk) — open item for Sprint 5.

Mouse driver note (WM epic): `kernel/src/drivers/mouse.rs` — IRQ12 ISR sets `MOUSE_MODE` and queues 3-byte packets; `pump()` (scheduler loop + `env.mouse_state`) drains a FIFO that the shell `mouse <dx> <dy> <btn>` command also feeds (headless E2E input source), updating clamped absolute cursor state. Reentrancy fixes (Sprint 3/4): FIFO drain + `drain_mouse` + stale-partial guard under `cli`/`sti`; `drain_keyboard` runs after `sti` so bytes buffered behind a pending IRQ12 are never misdecoded as scancodes. Full input-path diagram: `docs/architecture.md` § Mouse + Input Path.

Integration tests:
- `wasm-test/tests/userland.rs` — runs userland modules host-side via `run_app` and asserts output (hello, greet, fib).
- `wasm-test/tests/qemu.rs` — drives a real QEMU session and asserts shell/task output for hello, arith, collatz, counter, fib, and primes; the `httpd` test exercises the TCP path end-to-end (module listens on :8080, `curl` fetches the response, then `task-kill`).
- `wasm-test/tests/{console,input,keyboard_routing}.rs` — DE-epic host-side unit tests (`#[path]`-includes the kernel modules): console capture ring wrap/overflow, input queues + focus, and keyboard routing priority (Ctrl+C never routed, focused-task-first, shell-fallback).
- `userland/test/de_probe.wat` — live QEMU probe run via `task-run de_probe.wasm`: exercises every DE host fn (spawn error matrix, spawn hello ×2, kill, console-capture drain, input focus/push/pop) and self-checks to `DE_PROBE PASS` / `DE_PROBE FAIL` on serial.
- `userland/test/trap.wat` — JIT trap regression: `main` is just `unreachable`, so `run trap.wasm` must print `error: unreachable executed` and return the prompt (guards the `OP_UNREACHABLE` trap stub below; before the fix the JIT compiled it to a silent `return 0` and the task kept going).

## JIT notes: capacity limits and the `unreachable` trap

Two `kernel/src/jit/compile.rs` bugs surfaced while bringing up the Game Boy emulator (`userland/gb-wasm`, 2026-12-10); both only bite LLVM-compiled Rust userland, which neither the hand-written test modules nor nes-wasm stress.

**Capacity (the gb-wasm blocker).** rgy's largest functions — `Cpu::decode`, `Mmu::io_read`, `Mmu::io_write`, `Hardware::vram_update` — were rejected at the old limits and left empty `JIT_FN_TABLE` slots, and `emit_jit_call` **silently returns 0** for an empty slot, so every direct call into them returned a bogus value and the emulator diverged instead of running. rustc lowers a big `match` into a chain of nested `block`s (one per arm) plus jump-table `br_table`s; measured on gb.wasm, `Cpu::decode` nests **495** control frames and a 257-label `br_table` puts **371** forward-branch patches on a single block. Limits raised to cover it: `MAX_JIT_CTRL` 64 → **512**, `MAX_PATCHES` 48 → **512**, `br_table` entries 32 → **512**. The control-frame array now lives in BSS (`static mut JIT_CTRL`, +2.0 MiB) — at 512 frames an on-stack array would be a ~2 MiB stack frame, i.e. the entire `TASK_STACK_SIZE` fiber budget (see the DE Sprint 0 stack-clash note above). Rejections now print `[jit] fn abs=N REJECTED at ip=.. op=0x.. (body_len=..)` plus a per-limit reason instead of only a bare "compile_failed" count. Result: gb.wasm compiles **249/249** (was 245/249 with four silently-empty slots) and renders video — Nintendo logo → animated title screen — at ~11 ms/frame.

**`unreachable` trap (the latent bug).** `OP_UNREACHABLE` used to emit a plain early return with 0, so a userland `panic()` — whose handler ends in `unreachable` — **returned from the handler** and the caller carried on with corrupted state; gb-wasm re-panicked in a loop until the guest halted. It now calls `engine::jit_trap_unreachable()`, which marks the fiber failed with `InterpError::Unreachable` and switches back to the engine, so `task_step` destroys the task and the shell prints `error: unreachable executed` — exactly the interpreter's semantics. Regression module: `userland/test/trap.wat`.

**Still open (same bug class).** The zero-divisor and out-of-bounds JIT guards still emit the old silent-`return 0` shape, and `emit_jit_call`'s NULL-slot path is unchanged — a function rejected for a genuinely unsupported opcode (test.wasm still rejects 9: sub-word `i64` load/store ops 0x8B/0x92/0x93/0xBC/0xBD) will again be called through a slot that returns 0. Those need the same trap-stub treatment, or the rejections need to fail the whole module instead of leaving a hole.

**Pacing caveat.** `env.sleep_ms` only paces tasks the *scheduler* runs; the shell's synchronous `run` (`kernel/src/shell/commands/run.rs`) resumes a yielded task immediately, so frame pacing is inert under `run gb.wasm` and emulators run at natural speed. Spawn the app as a task (DE icon / `task-run`) to exercise pacing.

## DOOM port: SSE bring-up and function caps

`userland/doom` is the first module in this OS to run floating-point code, and it needed two kernel changes to boot. Both are in commit `ebb32dd`.

**SSE was never enabled (`kernel/src/main.rs`).** `bootloader` hands us long mode with the CPU feature bits in their reset state, so every SSE instruction faults with **#UD (vec 6)** — not #GP, which is 13; the stub table in `interrupts/handlers.rs` labels vec 6 `// #UD undefined opcode`. Nothing in the kernel touched floating point before (nes-wasm and gb-wasm are integer-only, and the JIT's f32/f64 paths were simply never exercised), so this went unnoticed until DOOM's `FixedDiv` (`m_fixed.c`) died on the very first `cvtsi2sd` the JIT emitted. `enable_sse()` runs at the top of `kernel_main`, ahead of any path that could reach a float op. The bits that matter are **CR4.OSFXSR + CR4.OSXMMEXCPT** — `cr4` goes `0x20 → 0x620`. `cr0` was already `0x80010011` (EM/TS/MP clear) both before and after, so **do not attribute the fix to the CR0 masking**; it is kept only because Linux clears the same trio in `arch/x86/kernel/head_64.S` and it is free. XCR0 is left alone — CR4.OSXSAVE stays clear, so the extended-state bitmap is not consulted.

**`MAX_FUNCS` / `JIT_TABLE_SIZE` 512 → 1024 (`kernel/src/wasm/interp.rs`, `kernel/src/jit/mod.rs`).** The DOOM port has 627 functions when built at `-O0` — every translation unit keeps its own private copy of the C stdlib stubs (`printf`/`memset`/`strcpy`/…). `build.rs` now runs `-O2`, which inlines those away and brings the module down to 458 (448 defined + 10 imports), i.e. under the old 512; the headroom is kept because `TooManyFuncs` is a hard load-time rejection. `-O2` was required for *correctness*, not just size: at `-O0` clang gives every SSA value its own stack slot, DOOM's functions declared up to 1089 locals against `MAX_LOCALS = 128`, and 212 of 617 were rejected — each leaving an empty `JIT_FN_TABLE` slot that `emit_jit_call` calls straight through to 0, the same silent-no-op class as the gb-wasm capacity bug above.

**Verified.** Under QEMU/KVM: 448/448 functions JIT-compiled, zero rejects, no serial errors, and DOOM's attract mode cycles `TITLEPIC → HELP2 → CREDIT` on the framebuffer at 640×400 with a clean console. Input is **not** wired — the port has no keyboard/mouse path yet. Demo playback (`G_DeferedPlayDemo` in the `%6` demosequence) is unverified: six screenshots over ~3 minutes only ever landed on the static pages.

**Running it.** `run doom.wasm` needs the shareware `data/doom1.wad` on the FAT disk; that file stays gitignored, so a fresh clone must supply it before `tools/pack-fs.sh`. `doom-src/` and `doom.wasm` are tracked (they used to be gitignored, which is how the platform-shim fixes were nearly lost).

## Debugging (MCP)

`tools/mcp-qemu/` is an MCP server exposing QEMU + GDB as agent tools: persistent breakpoints, stepping, registers/memory, the serial console, `jit_table`/`jit_stats`, VGA screenshots, and **PS/2 mouse/keyboard injection** via a QMP channel (`mouse_move`, `mouse_button`, `key_send`, `qmp_cmd`) — these feed QEMU's `input-send-event`, so the guest sees real i8042 device events (handy for exercising the WM mouse path headlessly).  `qemu_start` launches its own headless QEMU and picks `accel=kvm` when `/dev/kvm` exists, else falls back to TCG (same as `tools/run-qemu.sh`).  Note: sandboxed shell commands may not see `/dev/kvm` even when the MCP server's QEMU runs with KVM — the same binaries can be ~10× faster under the MCP QEMU than under a sandbox-launched TCG QEMU; quote the accelerator when comparing timings.  Details: `tools/mcp-qemu/README.md`.