# AGENTS.md — WASM-First OS

> Bare-metal Rust kernel. WebAssembly as the system ABI. Sprints 1–4 + A–E, G (runtime completeness, isolation, scheduling, persistent FS, networking, in-OS WAT assembler) are complete.
Sprint F (JIT compilation) is complete — plan in [`JIT_Agile_plan.md`](JIT_Agile_plan.md), work log in [`docs/jit_work.md`](docs/jit_work.md). NES emulator: 1200ms/frame interpreted → **17–18ms/frame under KVM** (~65×), zero interpreter ops/frame, golden frame-12 checksum asserted in-module.
WM epic: Sprint 0 (PS/2 mouse + keyboard, signed off on real hardware), Sprint 1 (first pixels: `userland/wm` desktop + menu bar + mouse-tracking cursor under exclusive-screen "GUI mode"), Sprint 2 (windows: System-1 chrome, drag, raise, close), Sprint 3 (edge/corner resize with min-size clamp, zoom maximize/restore), Sprint 4 (menu bar with dropdowns, hover highlight, New/Close Window actions, input capture) and Sprint 5 (modal alerts: centered info/confirm dialogs with drop shadow + inverted default button, modal input blocking, menu triggers; golden-pixel `wm selftest`) are complete — work log in [`docs/wm_work.md`](docs/wm_work.md).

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

Registry capacity: `MAX_HOST_FUNCS = 64` (currently 33 `env` + 14 `net` built-ins are registered).

## Implementation note

All 47 built-in host functions are registered in `kernel/src/wasm/engine.rs` via `init_host_fns()`:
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

Mouse driver note (WM epic): `kernel/src/drivers/mouse.rs` — IRQ12 ISR sets `MOUSE_MODE` and queues 3-byte packets; `pump()` (scheduler loop + `env.mouse_state`) drains a FIFO that the shell `mouse <dx> <dy> <btn>` command also feeds (headless E2E input source), updating clamped absolute cursor state. Reentrancy fixes (Sprint 3/4): FIFO drain + `drain_mouse` + stale-partial guard under `cli`/`sti`; `drain_keyboard` runs after `sti` so bytes buffered behind a pending IRQ12 are never misdecoded as scancodes. Full input-path diagram: `docs/architecture.md` § Mouse + Input Path.

Integration tests:
- `wasm-test/tests/userland.rs` — runs userland modules host-side via `run_app` and asserts output (hello, greet, fib).
- `wasm-test/tests/qemu.rs` — drives a real QEMU session and asserts shell/task output for hello, arith, collatz, counter, fib, and primes; the `httpd` test exercises the TCP path end-to-end (module listens on :8080, `curl` fetches the response, then `task-kill`).

## Debugging (MCP)

`tools/mcp-qemu/` is an MCP server exposing QEMU + GDB as agent tools: persistent breakpoints, stepping, registers/memory, the serial console, `jit_table`/`jit_stats`, VGA screenshots, and **PS/2 mouse/keyboard injection** via a QMP channel (`mouse_move`, `mouse_button`, `key_send`, `qmp_cmd`) — these feed QEMU's `input-send-event`, so the guest sees real i8042 device events (handy for exercising the WM mouse path headlessly).  `qemu_start` launches its own headless QEMU and picks `accel=kvm` when `/dev/kvm` exists, else falls back to TCG (same as `tools/run-qemu.sh`).  Note: sandboxed shell commands may not see `/dev/kvm` even when the MCP server's QEMU runs with KVM — the same binaries can be ~10× faster under the MCP QEMU than under a sandbox-launched TCG QEMU; quote the accelerator when comparing timings.  Details: `tools/mcp-qemu/README.md`.