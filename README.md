# WASM-First OS

> A bare-metal research OS that runs **WebAssembly as the primary execution environment**

---

## What is this?

**WASM-First OS** is an experimental operating system that replaces the traditional process/syscall model with a WebAssembly runtime:

- **WebAssembly as the system ABI** — not POSIX, not native binaries
- **VM-based isolation** — sandboxing via the WASM memory model
- **Host functions** instead of syscalls
- **Persistent FAT filesystem** — virtio-blk disk (`disk.img`)
- **Cooperative scheduling** — round-robin task queue with PIT-driven sleep wakeup and a 50 ms preemption watchdog

> What if the OS *was* a WebAssembly runtime?

---

## Current Status

Sprints 1–4 (MVP) and A–E, G (runtime completeness, isolation, scheduling, persistent FS, networking, in-OS WAT assembler) are complete.
Sprint F (JIT compilation) is complete — plan in [`JIT_Agile_plan.md`](JIT_Agile_plan.md), work log in [`docs/jit_work.md`](docs/jit_work.md). NES emulator: 1200ms/frame interpreted → **17–18ms/frame under KVM** (~65×), with a golden frame-12 checksum asserted in-module.

The system boots, acquires an IP address via DHCP, accepts keyboard/serial input, mounts a FAT filesystem, executes real WASM modules, runs multiple modules concurrently as cooperative tasks, and serves HTTP over TCP from a WASM module.

```
Type 'help' for commands.
> ls
  hello.wasm               1234 bytes
  fib.wasm                  567 bytes
  httpd.wasm                890 bytes
> run fib.wasm 10
55
> df
Filesystem    Size (K)  Used (K)  Avail (K)
FAT              32768        16     32752
> task-run httpd.wasm
task 0 spawned: httpd.wasm
[httpd] listening on :8080
```

```bash
# from the host
curl http://localhost:8080/
Hello from WASM-First OS!
```

---

## Build & Run

### Requirements

- Rust with `x86_64-unknown-none` (kernel) and `wasm32-unknown-unknown` (userland crates) targets
- `wabt` (for `wat2wasm`)
- QEMU (`qemu-system-x86_64`)
- `dosfstools` + `mtools` (for `mkfs.fat` / `mcopy`)

```bash
# Install Rust targets
rustup target add x86_64-unknown-none wasm32-unknown-unknown

# Ubuntu/Debian dependencies
sudo apt install wabt qemu-system-x86 dosfstools mtools

# Full pipeline: compile userland → build kernel → launch QEMU
./tools/run-qemu.sh

# Build profiles
./tools/run-qemu.sh           # debug build, VGA window
./tools/run-qemu.sh release   # release build
./tools/run-qemu.sh headless  # debug, no VGA (serial only — good for CI)

# Step by step
./tools/wasm-pack.sh          # compile userland/*.wat → *.wasm
./tools/build-image.sh        # build kernel + disk images
./tools/run-qemu.sh           # boot in QEMU
```

### Disk Image

`tools/pack-fs.sh` packs `userland/**/*.wasm` plus `data/*` into a single FAT
volume, `disk.img` (default 32 MiB; any size ≥ 2 MiB, FAT12/16/32 chosen by
`mkfs.fat`).  `run-qemu.sh` attaches it as a virtio-blk device when present;
the kernel mounts it at boot and loads every file into the in-memory file
table.  Without a mounted volume the file table stays empty.

```bash
# Custom disk size
./tools/pack-fs.sh --disk-size 128M
```

---

## Shell Commands

| Command | Description |
|---|---|
| `help` | List commands |
| `echo <args>` | Print arguments |
| `history` | Show command history |
| `clear` | Clear the screen |
| `ls` | List files in the current directory |
| `cat <file>` | Print file contents |
| `cd <dir>` | Change directory |
| `mkdir <dir>` | Create a directory |
| `df` | Show filesystem space usage |
| `rm <name>` | Remove a file |
| `write <name> <hex>` | Write raw bytes (hex-encoded) as a file |
| `edit <name>` | Line-append editor (`:w` = save, `:q` = quit) |
| `save` | Rewrite the in-memory file table to the FAT volume |
| `info [name]` | Show module section info, or tick count if no name |
| `run <name> [args...]` | Execute a `.wasm` module synchronously |
| `ps` | List active WASM instance pool slots |
| `task-run <name> [args...]` | Spawn a module as a background task |
| `<name> [args...]` | Auto-spawn: if `<name>.wasm` exists, equivalent to `task-run <name>.wasm [args...]` |
| `task-kill <id>` | Kill a task by ID (alias: `kill`) |
| `tasks` | List all tasks with state |

The in-OS WAT assembler (`userland/asm/asm.wasm`, Sprint G) is a module, not a
built-in command: `asm foo.wat` reads `foo.wat` from the filesystem, assembles
it, and writes `foo.wasm` — invoked through the auto-spawn path above.

---

## Writing a WASM Module

Modules import host functions and export `main`:

```wat
(module
  (import "env" "print"     (func $print     (param i32 i32)))
  (import "env" "print_int" (func $print_int (param i32)))
  (memory 1)
  (data (i32.const 0) "Hello!\n")

  (func (export "main")
    i32.const 0   ;; ptr
    i32.const 7   ;; len
    call $print
  )
)
```

Compile with `wat2wasm`, place under `userland/`, run `tools/wasm-pack.sh`.

### Host Functions

| Import | Signature | Description |
|---|---|---|
| `"env"."print"` | `(param i32 i32)` | Print UTF-8 string from linear memory (ptr, len) |
| `"env"."print_int"` | `(param i32)` | Print i32 as decimal + newline |
| `"env"."print_i64"` | `(param i64)` | Print i64 as decimal + newline |
| `"env"."print_char"` | `(param i32)` | Print low byte as a single ASCII character |
| `"env"."print_hex"` | `(param i32)` | Print i32 as `0x` + 8 uppercase hex digits + newline |
| `"env"."yield"` | `()` | Yield to the scheduler (cooperative multitasking) |
| `"env"."sleep_ms"` | `(param i32)` | Yield for at least N milliseconds |
| `"env"."uptime_ms"` | `() → i32` | Milliseconds since TSC calibration (sub-ms accurate) |
| `"env"."wasm_opcount"` | `() → i64` | Total WASM opcodes dispatched since boot |
| `"env"."jit_oob_count"` | `() → i64` | JIT out-of-bounds trap fires since the last module spawn |
| `"env"."jit_ci_count"` | `() → i64` | Total `call_indirect` dispatches |
| `"env"."jit_ci_no_jit_count"` | `() → i64` | `call_indirect` dispatches whose callee was not JIT-compiled |
| `"env"."jit_miss_count"` | `() → i64` | Interpreter entries for functions expected to be JIT-compiled since the last spawn (target: 0) |
| `"env"."func_call_count"` | `() → i64` | Total WASM `call` dispatches handled by the interpreter (JIT→JIT calls are not counted) |
| `"env"."exit"` | `(param i32)` | Terminate the module cleanly |
| `"env"."read_char"` | `() → i32` | Non-blocking: raw PS/2 scancode of a pressed key, or 0 if no key is pending |
| `"env"."read_line"` | `(param i32 i32) → i32` | Blocking line read into memory (ptr, cap); echoes input; returns byte count or -1 if out of bounds |
| `"env"."args_get"` | `(param i32 i32) → i32` | Copy the module's NUL-terminated args string into memory (ptr, cap); returns its byte length (nothing is copied if the buffer is too small or out of bounds) |
| `"env"."fs_read"` | `(param i32 i32 i32 i32) → i32` | Read file into memory (name_ptr, name_len, buf_ptr, buf_cap); returns byte count or -1 |
| `"env"."fs_write"` | `(param i32 i32 i32 i32) → i32` | Write bytes from memory to a file (name_ptr, name_len, buf_ptr, buf_len); returns 0 or -1 |
| `"env"."fs_size"` | `(param i32 i32) → i32` | Return file size in bytes (name_ptr, name_len), or -1 if not found |
| `"env"."fb_set_pixel"` | `(param i32 i32 i32)` | Write one pixel to the framebuffer (x, y, rgb as 0x00RRGGBB) |
| `"env"."fb_present"` | `()` | No-op |
| `"env"."fb_blit"` | `(param i32 i32 i32)` | Blit a packed 0x00RRGGBB pixel buffer from WASM memory to the framebuffer (ptr, width, height); blits extending past linear memory are silently ignored |
| `"env"."fb_blit_us"` | `() → i64` | Cumulative microseconds spent inside framebuffer blits (TSC-measured) |
| `"env"."fb_blit_calls"` | `() → i64` | Number of `fb_blit` calls since boot |

**Network host functions (registered under `"net"`):**

| Import | Signature | Description |
|---|---|---|
| `"net"."listen"` | `(param i32) → i32` | TCP listen on port; returns listen-socket handle or -1 |
| `"net"."connect"` | `(param i32 i32) → i32` | TCP active connect (ip_u32_le, port); returns handle or -1 |
| `"net"."accept"` | `(param i32) → i32` | Accept pending connection (non-blocking); returns conn handle or -1 if none ready |
| `"net"."recv"` | `(param i32 i32 i32) → i32` | Receive into memory (handle, ptr, cap); returns byte count, or -1 if no data is pending or on error |
| `"net"."send"` | `(param i32 i32 i32) → i32` | Send from memory (handle, ptr, len); returns bytes sent or -1 |
| `"net"."close"` | `(param i32) → i32` | Close a TCP connection; returns 0 on success, -1 on error |
| `"net"."status"` | `(param i32) → i32` | Socket state: 0=closed, 1=listen, 2=handshaking, 3=established, 4=teardown |
| `"net"."get_ip"` | `() → i32` | Kernel IP address as u32 little-endian (0 if DHCP not yet bound) |
| `"net"."set_ip"` | `(param i32) → i32` | Manually set the kernel IP (ip_u32_le); always returns 0 |
| `"net"."udp_bind"` | `(param i32) → i32` | Bind UDP socket to port; returns handle or -1 |
| `"net"."udp_connect"` | `(param i32 i32 i32) → i32` | Set UDP remote (handle, ip_u32_le, port); returns 0 or -1 |
| `"net"."udp_send"` | `(param i32 i32 i32) → i32` | Send UDP datagram (handle, ptr, len); returns bytes sent or -1 |
| `"net"."udp_recv"` | `(param i32 i32 i32) → i32` | Receive UDP datagram (handle, ptr, cap); returns byte count, or 0 if none pending or on error (non-blocking) |
| `"net"."udp_close"` | `(param i32) → i32` | Close UDP socket; always returns 0 |

---

## Architecture

```
+-----------------------------+
|     WASM Modules (.wasm)    |  ← userland/
+-----------------------------+
|  WASM Runtime               |  ← kernel/src/wasm/, kernel/src/jit/
|  - loader, engine, interp   |
|  - JIT compiler (x86-64)    |
|  - host function registry   |
|  - cooperative task layer   |
+-----------------------------+
|  Shell + FAT Filesystem     |  ← kernel/src/shell/, kernel/src/fs/
|  - commands, CWD tracking   |
|  - virtio-blk (FAT volume)  |
+-----------------------------+
|  TCP/IP Network Stack       |  ← kernel/src/drivers/netstack/
|  - virtio-net PCI driver    |
|  - ARP, IP, TCP, UDP, DHCP  |
|  - socket host functions    |
+-----------------------------+
|  Kernel (no_std Rust)       |  ← kernel/src/
|  - framebuffer, serial      |
|  - PS/2 keyboard, PIT timer |
|  - interrupts, page tables  |
+-----------------------------+
|  x86_64 bare metal / QEMU   |
+-----------------------------+
```

For full details see [docs/architecture.md](docs/architecture.md) and [docs/wasm-runtime.md](docs/wasm-runtime.md).

---

## Supported WASM Opcodes

- **Control:** `block` `loop` `if/else/end` `br` `br_if` `br_table` `return` `nop` `unreachable`
- **Calls:** `call` `call_indirect`
- **Stack:** `drop` `select`
- **Locals/Globals:** `local.get/set/tee` `global.get/set`
- **Memory:** full load/store suite for i32, i64, f32, f64 (including narrow widths); `memory.size`; `memory.grow`
- **i32:** full arithmetic, bitwise, comparison, and sign-extension suite
- **i64:** full arithmetic, bitwise, comparison, and sign-extension suite
- **f32/f64:** full arithmetic, comparison, and conversion suite (via `libm`)
- **Conversions:** wrap, extend, trunc, convert, demote, promote, reinterpret; saturating trunc (`0xFC` prefix)
- **Bulk memory:** `memory.copy` `memory.fill` `data.drop`; `memory.init` (only with count 0)

See [docs/wasm-runtime.md](docs/wasm-runtime.md) for the complete opcode table.

---

## Roadmap

| Sprint | Focus | Status |
|---|---|---|
| 1–4 | MVP: boot, framebuffer, keyboard, WASM interpreter, shell, in-memory FS | Done |
| A | WASM spec completeness: i64, globals, `call_indirect`, `br_table`, f32/f64 | Done |
| B | Runtime isolation: instance pool, named host registry, `ps` | Done |
| C | Cooperative scheduling: PIT timer, task queue, `task-run`/`task-kill`/`tasks` | Done |
| D | Persistent filesystem: virtio-blk, FAT12/16/32, shell FS commands | Done |
| E | Networking: virtio-net, TCP/IP stack, socket host functions, `httpd.wasm` | Done |
| F | JIT compilation: x86_64 codegen, interpreter fallback — see [JIT_Agile_plan.md](JIT_Agile_plan.md) | Done (NES: 17–18 ms/frame under KVM) |
| G | In-OS WAT assembler: edit, assemble, and run without host tools | Done |

---

## Philosophy

> **Working systems > perfect designs**

Always keep the system bootable. Every sprint produces something runnable.

---

## License

TBD
