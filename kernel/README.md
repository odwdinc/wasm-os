# kernel/

The bare-metal `no_std` kernel for WASM-First OS, targeting
`x86_64-unknown-none` (BIOS boot via the `bootloader` crate).  Built by
`tools/build-image.sh` (which produces the bootable `kernel-bios.img`), or
directly with `cargo build --package kernel`.

## Layout (`src/`)

| Path | Contents |
|---|---|
| `main.rs` | Kernel entry: SSE enablement, CPUID gate, scheduler loop, panic handler |
| `wasm/` | The WASM runtime: `loader` (binary parser), `interp` (interpreter + `compile_jit` dispatch), `engine` (instance pool, host-fn registry — `init_host_fns`), `task` (task lifecycle), `ipc` (mailbox RPC state machine), `gamepad` (controller state), `input` (event queues + focus routing), `console` (capture rings), `surface` (GUI window surface pool), `opcode` (opcode constants) |
| `jit/` | x86-64 JIT compiler: `compile.rs` (codegen), `emit.rs` (instruction encoding), `mod.rs` (code-buffer allocation, per-slot regions + shared tail, CPU-feature flags) |
| `shell/` | The interactive shell: command loop, line editor, and `commands/` (one module per command: `run`, `task_run`, `ipc`, `mem`, `mouse`, `fbperf`, …) |
| `fs/` | Filesystem: virtio-blk block device, FAT mount (`fatfs`), in-memory file table |
| `drivers/` | Hardware: `keyboard`, `mouse`, `pit` (timer + preemption watchdog), `serial`, `vga` (framebuffer), `audio` (PC speaker + PCM ring), `sb16`, `virtio_blk`, `virtio_net`, `netstack/` (ARP, IP, TCP, UDP, DHCP) |
| `interrupts/` | IDT setup and exception/interrupt handlers |
| `memory/` | Bump allocator + per-task spawn arenas |
| `scheduler.rs` | Cooperative task scheduler, fiber switching, PIT watchdog |
| `vga.rs` | VGA text + framebuffer output (WRITER spinlock) |

## Notes

- The host-function registry lives in `wasm/engine.rs::init_host_fns`;
  capacity is `MAX_HOST_FUNCS = 96` (currently 81 registered: 53 `env`,
  6 `audio`, 14 `net`, 8 `ipc`).  Full table in the [root README](../README.md#host-functions).
- `MAX_INSTANCES = 8` task-pool slots; every per-slot static (console rings,
  input queues, IPC mailboxes, exit codes) is asserted `== MAX_INSTANCES` in
  `init_host_fns`.
- Features: `kernel_jit` (default) compiles the JIT into the interpreter
  dispatch loop; `jit_shadow` dual-runs JIT-compiled callees through the
  interpreter for the cross-check gate (`tools/shadow_check.sh`).
- The dev profile pins `opt-level = 2` for this package only (root
  `Cargo.toml`) so the debug image MCP QEMU boots is representative.