# AGENTS.md — WASM-First OS

> Bare-metal Rust kernel. WebAssembly as the system ABI. Sprints 1–4 + A–E, G (runtime completeness, isolation, scheduling, persistent FS, networking, in-OS WAT assembler) are complete.
Sprint F (JIT compilation) is in progress — detailed plan in [`JIT_Agile_plan.md`](JIT_Agile_plan.md). Target: NES emulator from 1200ms/frame → 16ms/frame (~75x speedup).

---

## Host Functions (registered under "net")

| Name | Signature | Behaviour |
|---|---|---|
| `"listen"` | `(param i32) → i32` | TCP listen on port; returns listen-socket handle or -1 |
| `"connect"` | `(param i32 i32) → i32` | TCP active connect (ip_u32_le, port); returns handle or -1 |
| `"recv"` | `(param i32 i32 i32) → i32` | Receive into memory (handle, ptr, cap); returns byte count, 0=no data, -1=error |
| `"send"` | `(param i32 i32 i32) → i32` | Send from memory (handle, ptr, len); returns bytes sent or -1 |
| `"close"` | `(param i32) → i32` | Close TCP connection; always returns 0 |
| `"status"` | `(param i32) → i32` | Socket state: 0=closed, 1=listen, 2=handshaking, 3=established, 4=teardown |
| `"get_ip"` | `() → i32` | Kernel IP as u32 little-endian (0 if DHCP not yet bound) |
| `"set_ip"` | `(param i32) → i32` | Manually set the kernel IP (ip_u32_le); always returns 0 |
| `"udp_bind"` | `(param i32) → i32` | Bind UDP socket to port; returns handle or -1 |
| `"udp_connect"` | `(param i32 i32 i32) → i32` | Set UDP remote (handle, ip_u32_le, port); returns 0 or -1 |
| `"udp_send"` | `(param i32 i32 i32) → i32` | Send UDP datagram (handle, ptr, len); returns bytes sent or -1 |
| `"udp_recv"` | `(param i32 i32 i32) → i32` | Receive UDP datagram (handle, ptr, cap); returns byte count or 0 (non-blocking) |
| `"udp_close"` | `(param i32) → i32` | Close UDP socket; always returns 0 |

Registry capacity: `MAX_HOST_FUNCS = 48`.

## Implementation note

All 18 net host functions are registered in `kernel/src/wasm/engine.rs` via `init_host_fns()`:
- `env.print`, `env.print_int`, `env.print_i64`, `env.print_char`, `env.print_hex`
- `env.yield`, `env.sleep_ms`, `env.uptime_ms`, `env.wasm_opcount`, `env.exit`
- `env.read_char`, `env.read_line`, `env.args_get`, `env.fs_read`, `env.fs_write`, `env.fs_size`
- `env.fb_set_pixel`, `env.fb_present`, `env.fb_blit`
- `net.listen`, `net.connect`, `net.recv`, `net.send`, `net.close`, `net.status`
- `net.get_ip`, `net.set_ip`, `net.udp_bind`, `net.udp_connect`, `net.udp_send`, `net.udp_recv`, `net.udp_close`

The corresponding WASM signatures are defined in `wasm-test/tests/userland.rs` as integration tests, verifying:
- TCP connect/listen/recv/send/close/status flow
- UDP bind/connect/send/recv/close flow
- IP get/set behavior