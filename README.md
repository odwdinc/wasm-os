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

## Showcase

Live captures under QEMU/KVM (the [MCP QEMU rig](tools/mcp-qemu/)) — every one
of these is a WebAssembly module running on the kernel:

| | |
|---|---|
| ![WM desktop](docs/showcase/wm.png) | ![DOOM in a window](docs/showcase/doom-wm.png) |
| **The desktop** — menu bar, icon grid, windows, cursor | **DOOM** — attract mode composited into a window via the kernel surface pool |
| ![NES in a window](docs/showcase/nes-wm.png) | ![GB in a window](docs/showcase/gb-wm.png) |
| **Super Mario Bros. 3** — NES emulator in a window | **Pokémon Red** — Game Boy emulator in a window |
| ![Shell](docs/showcase/shell.png) | |
| **The shell** — FAT disk, WASM modules, TCP/IP | |

---

## Current Status

Sprints 1–4 (MVP) and A–E, G (runtime completeness, isolation, scheduling, persistent FS, networking, in-OS WAT assembler) are complete.
Sprint F (JIT compilation) is complete — plan in [`docs/JIT_Agile_plan.md`](docs/JIT_Agile_plan.md), work log in [`docs/jit_work.md`](docs/jit_work.md). NES emulator: 1200ms/frame interpreted → **17–18ms/frame under KVM** (~65×), zero interpreter ops/frame, with a golden frame-12 checksum asserted in-module.

Beyond the core runtime, these epics are complete:

- **WM epic** — a desktop window manager (`userland/wm`): menu bar, windows with drag/resize/zoom, mouse cursor, modal alerts; PS/2 mouse + keyboard, golden-pixel selftest.
- **IPC epic** — inter-task RPC (`ipc.call`/`ipc.respond` over kernel mailboxes): blocking caller, poll/`respond` callee, `ipc dump` shell command; [`docs/IPC_Agile_plan.md`](docs/IPC_Agile_plan.md).
- **DE epic** — Desktop Environment: desktop icons with click-to-launch, console windows with captured output, GUI windows via a kernel **surface pool**, input routing & focus, task manager; [`docs/DE_Agile_plan.md`](docs/DE_Agile_plan.md).
- **E4 epic** — the window protocol: an app **declares** its own window (`win_present`/`win_open`, discovered by the WM through `win_list`), frames go through the surface pool, events through the per-task input queues.  Retired the WM's `GUI_APPS` table — a new framebuffer app needs no WM source edit; [`docs/E4_Window_server_protocol.md`](docs/E4_Window_server_protocol.md).  (Sprint 3's shared SDK crate was measured and deferred: it saves ~12 lines in two Rust apps and cannot help DOOM.)
- **E7 epic** — IPC enhancements: the callee mailbox is a FIFO **queue** (4 deep) so several callers can be in flight, a timeout **withdraws** the request, and `ipc.caller` tells a service *who* asked; [`docs/E7_IPC_Enhancements_Agile_plan.md`](docs/E7_IPC_Enhancements_Agile_plan.md).  (Sprint 4's module caching was measured and dropped: `load` + `find_export` costs ~1 µs and is flat in module size.)
- **E2 epic** — input playability: the **gamepad host API** (canonical `stdctl` button mask) fed by keyboard routing, raw scancodes and injection; NES (`task-run nes.wasm keyboard`), DOOM (playable under `task-run`, keyboard + mouse) and Game Boy (`rgy`) all consume it.
- **E3 epic** — audio: PC-speaker tones (`audio.tone`) and a pull-based PCM ring (`audio.play`) drained at 44.1 kHz into an SB16; Game Boy music verified in a QEMU WAV capture; [`docs/E3_Audio_work.md`](docs/E3_Audio_work.md).

The system boots, acquires an IP address via DHCP, accepts keyboard/serial input, mounts a FAT filesystem, executes real WASM modules (interpreter + x86-64 JIT), runs multiple modules concurrently as cooperative tasks, serves HTTP over TCP from a WASM module, and can render a full desktop with emulators and DOOM running inside windows.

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
| `ipc` / `ipc dump` | Dump per-slot IPC mailboxes and blocked-task records |
| `mouse <dx> <dy> <btn>` | Inject a PS/2 mouse packet (no args: show cursor state) |
| `mem` | Heap / JIT usage vs their ceilings + live task count |
| `fbperf` | Framebuffer draw-path benchmark (rdtsc, logged to serial) |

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
| `"env"."fb_present_area"` | `(param i32 i32 i32 i32)` | Partial framebuffer presentation (x, y, w, h) |
| `"env"."fb_rect"` | `(param i32 i32 i32 i32 i32)` | Clipped solid fill (x, y, w, h, rgb) — framebuffer fast path |
| `"env"."fb_text"` | `(param i32 i32 i32 i32)` | 8×8-font text from linear memory (ptr, len, x, y, rgb) |
| `"env"."fb_dims"` | `() → i32` | Framebuffer dimensions (packed) |
| `"env"."fb_pixel"` | `(param i32 i32) → i32` | Read one pixel back (x, y) |
| `"env"."mouse_state"` | `() → i32` | Packed PS/2 cursor state: bits 0–15 x, 16–31 y, 32–34 button mask |
| `"env"."gui_acquire"` | `() → i32` | Exclusive screen ownership — while held, kernel VGA text is muted (serial unaffected); auto-released on task death |
| `"env"."gui_release"` | `() → i32` | Release exclusive screen ownership |

**DE / task-plumbing host functions (registered under `"env"`):**

| Import | Signature | Description |
|---|---|---|
| `"env"."task_spawn"` | `(param i32 i32 i32 i32 i32) → i32` | `(name_ptr, name_len, args_ptr, argc, flags)` — spawn `<name>.wasm` from the FAT root as a new task; returns pool handle ≥ 0 or a negative error (-1 no file, -2 pool full, -3 bad ptr, -4 bad argc, -10 foreground `run` context). flags bit0 = enable console capture |
| `"env"."task_kill"` | `(param i32) → i32` | Kill the task at pool handle; 0 on success, -1 invalid/dead |
| `"env"."task_list"` | `(param i32 i32) → i32` | Copy up to `cap` task records `(handle, name[32], state, uptime_ms, flags)`; returns count |
| `"env"."task_self"` | `() → i32` | The calling task's own pool handle |
| `"env"."task_exit_code"` | `(param i32) → i32` | Exit status recorded for the task at pool handle, or -1; survives task death until slot reuse |
| `"env"."fs_list"` | `(param i32 i32) → i32` | Copy up to `cap` directory entries `(name[32], size, is_dir, flags)` from the FAT root; returns count (flags bit1 = a `*.wasm` app) |
| `"env"."console_read"` | `(param i32 i32 i32 i32) → i32` | `(handle, dst, cap, clear)` — drain a task's 4 KiB console-capture ring; rings survive task death |
| `"env"."input_focus"` | `(param i32) → i32` | Set the keyboard-routing target pool handle (-1 = shell keeps keys); clears automatically when the focused task dies |
| `"env"."input_push"` | `(param i32 i32 i32 i32) → i32` | `(handle, kind, a, b)` — inject an event (kind 1 = key, 2 = mouse move, 3 = mouse button, 4 = gamepad) |
| `"env"."input_next"` | `() → i64` | Pop the next queued event for the calling task: `(kind << 32) \| (a << 16) \| b`; 0 if none |
| `"env"."win_attach"` | `(param i32 i32 i32) → i32` | `(handle, w, h)` — claim a 640×400 surface slot and redirect the task's `fb_blit` into it; returns surface index ≥ 0 or -1 |
| `"env"."win_blit"` | `(param i32 i32 i32 i32 i32) → i32` | `(surf, dx, dy, dw, dh)` — nearest-neighbour scale the whole surface into the framebuffer rect, clipped |
| `"env"."win_version"` | `(param i32) → i32` | The surface's update counter (bumped on every redirected blit); 0 when out of range |
| `"env"."win_present"` | `() → i32` | 1 if a desktop (WM) is running and self-attaching would be composited, else 0 — an app calls this first and falls back to the global framebuffer path when it returns 0 |
| `"env"."win_open"` | `(param i32 i32) → i32` | `(w, h)` — self-attach a surface for the calling task; returns the surface index ≥ 0, or -1 no server / bad dims, -2 pool full, -3 not a task slot (foreground `run`) |
| `"env"."win_list"` | `(param i32 i32) → i32` | Copy up to `cap` 16-byte window records `(handle, surf, native_w, native_h)` into caller memory; returns the count.  Window discovery — this is what let the WM retire its `GUI_APPS` table |

**Gamepad host functions (registered under `"env"`):**

| Import | Signature | Description |
|---|---|---|
| `"env"."gamepad_state"` | `() → i32` | The held controller-button bitmask (canonical `stdctl` layout: A=1<<0, B=1<<1, SELECT=1<<2, START=1<<3, UP=1<<4, DOWN=1<<5, LEFT=1<<6, RIGHT=1<<7) |
| `"env"."gamepad_held"` | `(param i32) → i32` | 1 if the given single button bit is held, else 0; -1 when the argument is not a single button bit |
| `"env"."gamepad_present"` | `() → i32` | The connected-button mask (which buttons the current source supports; 0 = no controller) |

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

**Audio host functions (registered under `"audio"`):**

| Import | Signature | Description |
|---|---|---|
| `"audio"."tone"` | `(param i32 i32) → i32` | Square-wave tone on the PC speaker (freq_hz, ms); `ms > 0` auto-stops, `ms <= 0` runs until `tone(0)` or `mute`; returns the PIT divisor or -1 |
| `"audio"."play"` | `(param i32 i32 i32) → i32` | Queue little-endian i16 mono samples (ptr, len, sample_rate) into the kernel PCM ring; returns samples queued or -1 |
| `"audio"."volume"` | `(param i32) → i32` | Set output volume (0–100) |
| `"audio"."mute"` | `() → i32` | Silence all output (tone + PCM); returns 0 |
| `"audio"."active"` | `() → i32` | 1 if any sound is playing, else 0 |
| `"audio"."pcm_len"` | `() → i32` | Number of PCM samples buffered in the ring |

**IPC host functions (registered under `"ipc"`):**

| Import | Signature | Description |
|---|---|---|
| `"ipc"."call"` | `(param i32 i32 i32 i32 i32 i32 i32) → i64` | Blocking RPC `(callee_name_ptr, callee_name_len, func_name_ptr, func_name_len, args_ptr, argc, timeout_ms)`; returns the callee's result or a negative error code (-1 no task, -2 self, -3 timeout, -4 callee died, -5 callee queue full (4 deep), -6 bad ptr, -7 argc, -8 not exported, -9 call cycle, -10 foreground context) |
| `"ipc"."status"` | `() → i32` | Last `ipc.call` status for this task: 0 = ok, negative = error code |
| `"ipc"."recv"` | `() → i32` | 1 if a request is pending for this task, 0 if none (peek, non-blocking) |
| `"ipc"."argc"` | `() → i32` | Arg count of the pending request |
| `"ipc"."arg"` | `(param i32) → i32` | Arg `i` of the pending request |
| `"ipc"."func_name"` | `(param i32 i32) → i32` | Copy the pending request's function name into callee memory (dst, cap); returns bytes copied, -1 if none |
| `"ipc"."respond"` | `(param i64) → i32` | Complete the pending request with `result` and unblock the caller; 0 on success, -1 if none |
| `"ipc"."caller"` | `() → i32` | The pool slot of the task whose request this task last *peeked* (`recv`/`argc`/`arg`/`func_name`), or -1 if nothing is peeked or that request has left the queue — lets a service tell *who* asked |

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
| F | JIT compilation: x86_64 codegen, interpreter fallback — see [docs/JIT_Agile_plan.md](docs/JIT_Agile_plan.md) | Done (NES: 17–18 ms/frame under KVM) |
| G | In-OS WAT assembler: edit, assemble, and run without host tools | Done |
| WM | Desktop window manager: menu bar, windows, cursor, alerts — see [docs/WM_Agile_plan.md](docs/WM_Agile_plan.md) | Done |
| IPC | Inter-task RPC over kernel mailboxes — see [docs/IPC_Agile_plan.md](docs/IPC_Agile_plan.md) | Done |
| DE | Desktop Environment: icons, console/GUI windows, input routing, task manager — see [docs/DE_Agile_plan.md](docs/DE_Agile_plan.md) | Done |
| E1 | JIT correctness: trap loudly, CPU-capability gate, code reclamation — see [docs/E1_JIT_Correctness_Agile_plan.md](docs/E1_JIT_Correctness_Agile_plan.md) | Done |
| E2 | Input playability: gamepad API, NES/DOOM/GB input — see [docs/E2_Input_Playability_Agile_plan.md](docs/E2_Input_Playability_Agile_plan.md) | Done |
| E3 | Audio: PC-speaker tones + PCM ring → SB16 — see [docs/E3_Audio_work.md](docs/E3_Audio_work.md) | Done |
| E4 | Window protocol: apps declare their own window, `win_list` discovery, three planes (declare/frames/events) — see [docs/E4_Window_server_protocol.md](docs/E4_Window_server_protocol.md) | Done (Sprint 3's SDK crate measured and deferred) |
| E7 | IPC enhancements: queue, timeout withdrawal, caller identity, cycle guard E2E — see [docs/E7_IPC_Enhancements_Agile_plan.md](docs/E7_IPC_Enhancements_Agile_plan.md) | Done (Sprint 4's module caching measured and dropped) |
| E5, E6, E8 | Robustness & known issues, desktop completeness, WASM runtime completeness — proposed | Next |

---

## Philosophy

> **Working systems > perfect designs**

Always keep the system bootable. Every sprint produces something runnable.

---

## License

TBD
