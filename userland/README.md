# Userland WASM Modules

WASM modules are the only user-visible execution unit in WASM-First OS.
There are no processes, no native binaries, no POSIX.

Modules can be written in either:
1. WebAssembly Text Format (`.wat`), compiled to binary (`.wasm`) with `wat2wasm`
2. Rust (`.rs` + `Cargo.toml`), compiled to `.wasm` with `cargo build --release`

Both types are embedded into the FAT volume `disk.img` at build time: `tools/build-image.sh` collects the `.wasm` artifacts and hands them to `tools/pack-fs.sh`.

---

## Included Modules

| File | Source | Description |
|---|---|---|
| `hello/hello.wat` | → `hello.wasm` | Prints "Hello from WASM!\n" |
| `greet/greet.wat` | → `greet.wasm` | Prints "Greetings from the second module!\n" |
| `fib/fib.wat` | → `fib.wasm` | Recursive Fibonacci: `run fib.wasm <n>` |
| `primes/primes.wat` | → `primes.wasm` | Sieve of Eratosthenes up to N |
| `counter/counter.wat` | → `counter.wasm` | Counting loop with cooperative yield |
| `collatz/collatz.wat` | → `collatz.wasm` | Collatz sequence for a given starting value |
| `httpd/httpd.wat` | → `httpd.wasm` | Minimal HTTP/1.0 server on `:8080`; responds with "Hello from WASM-First OS!" |
| `asm/src/lib.rs` | → `asm.wasm` | In-OS WAT assembler: `asm foo.wat` assembles and writes `foo.wasm` |
| `wm/` | → `wm.wasm` | Desktop window manager (Rust): menu bar, windows, cursor, alerts; `task-run wm.wasm` (GUI mode needs the task context — `run` can't spawn apps) |
| `ipc_srv/`, `ipc_cli/` | → `ipc_srv.wasm`, `ipc_cli.wasm` | First live cross-task RPC pair (IPC epic): callee polls `ipc.recv`/`ipc.respond`, caller blocks in `ipc.call` |
| `ipc_cycle/` | → `ipc_cycle.wasm` | The A→B→A cycle-guard fixture (E7 item 7.7): a callee that calls back into its blocked caller, so `ipc.call` returns `-9` |
| `kbdtest/` | → `kbdtest.wasm` | Console echo probe: prints both keyboard and mouse events the WM routes to the focused task |
| `gb-wasm/gb.wasm` | → `gb-wasm/gb.wasm` | Game Boy emulator (Rust, `rgy`); renders via the framebuffer and the gamepad API, with E3 audio through `audio.play` |
| `nes-wasm/nes.wasm` | → `nes-wasm/nes.wasm` | NES emulator (Rust); golden frame-12 checksum, `task-run nes.wasm keyboard` for focused-keyboard mode |
| `doom/` | → `doom.wasm` | DOOM (C sources under `doom-src/`, built via stub headers); needs `data/doom.wad` on the FAT disk — supply a shareware WAD before `tools/pack-fs.sh` |
| `test/src/lib.rs` | → `test.wasm` | Integration-test module (interpreter/JIT assertions); `hang.wasm` is a deliberate-hang variant |
| `test/*.wat` | → `test/*.wasm` | Regression fixtures: traps (`trap*.wat`), div edge (`div_edge.wat`), f32 (`f32.wat`), popcnt, shadow (`shadow.wat`), DE/gamepad/audio/surface/win probes, exit codes, and `stomp.wat` — a blitter that never declares a window, kept unwindowed *by construction* so the GUI-stomp guard always has a subject |
| `arith/arith.wat` | → `arith.wasm` | Arithmetic operations demo |

Each substantial app (`wm`, `nes-wasm`, `gb-wasm`, `doom`, `asm`, `ipc_srv`,
`ipc_cli`, `kbdtest`) has its own `README.md` with run modes, layout and known
issues.

---

## Writing a New Module

### For WebAssembly Text Format (.wat)

#### 1. Create the source file

```
userland/<name>/<name>.wat
```

#### 2. Import host functions and export `main`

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

### For Rust (.rs + Cargo.toml)

#### 1. Create the crate structure

```
userland/<name>/src/lib.rs
userland/<name>/Cargo.toml
```

#### 2. Configure Cargo.toml for WASM

```toml
[package]
name = "<name>"
version = "0.1.0"
edition = "2021"

[lib]
crate-type = ["cdylib"]

[dependencies]
# Add your dependencies here

[profile.release]
opt-level = 'z'  # Optimize for size
lto = true
```

#### 3. Implement your module in src/lib.rs

```rust
#![no_std]

use core::fmt::Write;

// Import host functions via linker attributes
extern "C" {
    fn print(ptr: *const u8, len: i32);
    fn print_int(n: i32);
    // ... other host functions as needed
}

#[no_mangle]
pub extern "C" fn main() {
    // Your module entry point
    let msg = b"Hello from Rust WASM!\n";
    unsafe { print(msg.as_ptr(), msg.len() as i32) };
}
```

---

## Compilation

```bash
./tools/wasm-pack.sh
```

This script:
1. Compiles all `.wat` files under `userland/` to `.wasm` using `wat2wasm`
2. Builds any Rust `cdylib` crates under `userland/` for `wasm32-unknown-unknown` target
3. Copies resulting `.wasm` artifacts next to their source

Required tools:
- `wat2wasm` (part of WABT toolkit)
- `cargo` (Rust toolchain with `wasm32-unknown-unknown` target)

---

## Registering in the Kernel

Nothing to do by hand.  `tools/build-image.sh` collects every `.wasm` under
`userland/*/` (depth 2, excluding `target/`) plus `data/*` into `disk.img`;
at boot the kernel mounts the FAT volume and registers every file in its
in-memory file table (`fs::load_fat_files_to_table`).  Modules are then
addressable by bare name (`run <name>.wasm`, or auto-spawn `<name>`).

---

## Build and Run

```bash
./tools/run-qemu.sh
```

Then in the shell:

```
> ls
hello.wasm
greet.wasm
fib.wasm
gb.wasm
nes.wasm
<name>.wasm

> run <name>.wasm
```

---

## Host Functions

All imports are resolved by `(module, name)` at instantiation time.

### `"env"` — kernel services

| Import | Signature | Description |
|---|---|---|
| `"env"."print"` | `(param i32 i32)` | Print UTF-8 string from linear memory (ptr, len) |
| `"env"."print_int"` | `(param i32)` | Print i32 as decimal + newline |
| `"env"."print_i64"` | `(param i64)` | Print i64 as decimal + newline |
| `"env"."print_char"` | `(param i32)` | Print low byte as a single ASCII character |
| `"env"."print_hex"` | `(param i32)` | Print i32 as `0x` + 8 uppercase hex digits + newline |
| `"env"."yield"` | `()` | Yield to the cooperative scheduler |
| `"env"."sleep_ms"` | `(param i32)` | Yield for at least N milliseconds |
| `"env"."uptime_ms"` | `() → i32` | Milliseconds since TSC calibration (sub-ms accurate) |
| `"env"."wasm_opcount"` | `() → i64` | Total WASM opcodes dispatched since boot |
| `"env"."jit_oob_count"` | `() → i64` | JIT out-of-bounds trap fires since the last module spawn |
| `"env"."jit_ci_count"` | `() → i64` | Total `call_indirect` dispatches |
| `"env"."jit_ci_no_jit_count"` | `() → i64` | `call_indirect` dispatches whose callee was not JIT-compiled |
| `"env"."exit"` | `(param i32)` | Terminate the module cleanly |
| `"env"."read_char"` | `() → i32` | Non-blocking: raw PS/2 scancode of a pressed key, or 0 if no key is pending |
| `"env"."read_line"` | `(param i32 i32) → i32` | Blocking line read into memory (ptr, cap); returns byte count or -1 if out of bounds |
| `"env"."args_get"` | `(param i32 i32) → i32` | Copy the module's NUL-terminated args string into memory (ptr, cap); returns its byte length (nothing is copied if the buffer is too small or out of bounds) |
| `"env"."fs_read"` | `(param i32 i32 i32 i32) → i32` | Read file into memory (name_ptr, name_len, buf_ptr, buf_cap); returns byte count or -1 |
| `"env"."fs_write"` | `(param i32 i32 i32 i32) → i32` | Write bytes to a file (name_ptr, name_len, buf_ptr, buf_len); returns 0 or -1 |
| `"env"."fs_size"` | `(param i32 i32) → i32` | Return file size in bytes (name_ptr, name_len), or -1 if not found |
| `"env"."fb_set_pixel"` | `(param i32 i32 i32)` | Write one pixel to the framebuffer (x, y, rgb as 0x00RRGGBB) |
| `"env"."fb_present"` | `()` | No-op |
| `"env"."fb_present_area"` | `(param i32 i32 i32 i32)` | Partial framebuffer presentation (x, y, w, h) |
| `"env"."fb_blit"` | `(param i32 i32 i32)` | Blit a packed 0x00RRGGBB pixel buffer from WASM memory to the framebuffer (ptr, width, height); blits extending past linear memory are silently ignored |
| `"env"."fb_blit_us"` | `() → i64` | Cumulative microseconds spent inside framebuffer blits (TSC-measured) |
| `"env"."fb_blit_calls"` | `() → i64` | Number of `fb_blit` calls since boot |
| `"env"."fb_rect"` | `(param i32 i32 i32 i32 i32)` | Clipped solid fill (x, y, w, h, rgb) — framebuffer fast path |
| `"env"."fb_text"` | `(param i32 i32 i32 i32)` | 8×8-font text from linear memory (ptr, len, x, y, rgb) |
| `"env"."fb_dims"` | `() → i32` | Framebuffer dimensions (packed) |
| `"env"."fb_pixel"` | `(param i32 i32) → i32` | Read one pixel back (x, y) |
| `"env"."mouse_state"` | `() → i32` | Packed PS/2 cursor state: bits 0–15 x, 16–31 y, 32–34 button mask |
| `"env"."gui_acquire"` | `() → i32` | Exclusive screen ownership — while held, kernel VGA text is muted (serial unaffected); auto-released on task death |
| `"env"."gui_release"` | `() → i32` | Release exclusive screen ownership |
| `"env"."task_spawn"` | `(param i32 i32 i32 i32 i32) → i32` | `(name_ptr, name_len, args_ptr, argc, flags)` — spawn `<name>.wasm` from the FAT root as a new task; returns pool handle ≥ 0 or a negative error (-1 no file, -2 pool full, -3 bad ptr, -4 bad argc, -10 foreground `run` context) |
| `"env"."task_kill"` | `(param i32) → i32` | Kill the task at pool handle; 0 on success, -1 invalid/dead |
| `"env"."task_list"` | `(param i32 i32) → i32` | Copy up to `cap` task records `(handle, name[32], state, uptime_ms, flags)`; returns count |
| `"env"."task_self"` | `() → i32` | The calling task's own pool handle |
| `"env"."task_exit_code"` | `(param i32) → i32` | Exit status recorded for the task at pool handle, or -1; survives task death until slot reuse |
| `"env"."fs_list"` | `(param i32 i32) → i32` | Copy up to `cap` directory entries `(name[32], size, is_dir, flags)` from the FAT root; returns count |
| `"env"."console_read"` | `(param i32 i32 i32 i32) → i32` | `(handle, dst, cap, clear)` — drain a task's 4 KiB console-capture ring; rings survive task death |
| `"env"."input_focus"` | `(param i32) → i32` | Set the keyboard-routing target pool handle (-1 = shell keeps keys) |
| `"env"."input_push"` | `(param i32 i32 i32 i32) → i32` | `(handle, kind, a, b)` — inject an event (kind 1 = key, 2 = mouse move, 3 = mouse button, 4 = gamepad) |
| `"env"."input_next"` | `() → i64` | Pop the next queued event for the calling task: `(kind << 32) \| (a << 16) \| b`; 0 if none |
| `"env"."win_attach"` | `(param i32 i32 i32) → i32` | `(handle, w, h)` — claim a 640×400 surface slot and redirect the task's `fb_blit` into it; returns surface index ≥ 0 or -1 |
| `"env"."win_blit"` | `(param i32 i32 i32 i32 i32) → i32` | `(surf, dx, dy, dw, dh)` — nearest-neighbour scale the whole surface into the framebuffer rect |
| `"env"."win_version"` | `(param i32) → i32` | The surface's update counter; 0 when out of range |
| `"env"."win_present"` | `() → i32` | 1 if a desktop is running and self-attaching would be composited, else 0 |
| `"env"."win_open"` | `(param i32 i32) → i32` | `(w, h)` — self-attach a surface; returns the index ≥ 0, or -1 no server / bad dims, -2 pool full, -3 not a task slot |
| `"env"."win_list"` | `(param i32 i32) → i32` | Copy up to `cap` 16-byte `(handle, surf, native_w, native_h)` records; returns the count |
| `"env"."gamepad_state"` | `() → i32` | Held controller-button bitmask (canonical `stdctl` layout: A=1<<0 … RIGHT=1<<7) |
| `"env"."gamepad_held"` | `(param i32) → i32` | 1 if the given single button bit is held, else 0; -1 when the argument is not a single button bit |
| `"env"."gamepad_present"` | `() → i32` | The connected-button mask (0 = no controller) |

### `"net"` — TCP/IP networking

Non-blocking by design: `accept` returns -1 and `recv` returns -1 (or `udp_recv` returns 0) immediately when no data is available. Callers should `yield` and retry.

| Import | Signature | Description |
|---|---|---|
| `"net"."listen"` | `(param i32) → i32` | TCP listen on port; returns listen-socket handle or -1 |
| `"net"."connect"` | `(param i32 i32) → i32` | TCP active connect (ip_u32_le, port); returns handle or -1 |
| `"net"."accept"` | `(param i32) → i32` | Accept pending connection; returns conn handle or -1 if none ready |
| `"net"."recv"` | `(param i32 i32 i32) → i32` | Receive into memory (handle, ptr, cap); returns byte count, or -1 if no data is pending or on error |
| `"net"."send"` | `(param i32 i32 i32) → i32` | Send from memory (handle, ptr, len); returns bytes sent or -1 |
| `"net"."close"` | `(param i32) → i32` | Close TCP connection; returns 0 on success, -1 on error |
| `"net"."status"` | `(param i32) → i32` | Socket state: 0=closed, 1=listen, 2=handshaking, 3=established, 4=teardown |
| `"net"."get_ip"` | `() → i32` | Kernel IP as u32 little-endian (0 if DHCP not yet bound) |
| `"net"."set_ip"` | `(param i32) → i32` | Manually set the kernel IP (ip_u32_le); always returns 0 |
| `"net"."udp_bind"` | `(param i32) → i32` | Bind UDP socket to port; returns handle or -1 |
| `"net"."udp_connect"` | `(param i32 i32 i32) → i32` | Set UDP remote (handle, ip_u32_le, port); returns 0 or -1 |
| `"net"."udp_send"` | `(param i32 i32 i32) → i32` | Send UDP datagram (handle, ptr, len); returns bytes sent or -1 |
| `"net"."udp_recv"` | `(param i32 i32 i32) → i32` | Receive UDP datagram (handle, ptr, cap); returns byte count, or 0 if none pending or on error (non-blocking) |
| `"net"."udp_close"` | `(param i32) → i32` | Close UDP socket; always returns 0 |

### `"audio"` — PC speaker + PCM output (E3 epic)

| Import | Signature | Description |
|---|---|---|
| `"audio"."tone"` | `(param i32 i32) → i32` | Square-wave tone (freq_hz, ms); `ms > 0` auto-stops, `ms <= 0` runs until `tone(0)` or `mute`; returns the PIT divisor or -1 |
| `"audio"."play"` | `(param i32 i32 i32) → i32` | Queue little-endian i16 mono samples (ptr, len, sample_rate) into the kernel PCM ring; returns samples queued or -1 |
| `"audio"."volume"` | `(param i32) → i32` | Set output volume (0–100) |
| `"audio"."mute"` | `() → i32` | Silence all output (tone + PCM); returns 0 |
| `"audio"."active"` | `() → i32` | 1 if any sound is playing, else 0 |
| `"audio"."pcm_len"` | `() → i32` | Number of PCM samples buffered in the ring |

### `"ipc"` — inter-task RPC (IPC epic)

| Import | Signature | Description |
|---|---|---|
| `"ipc"."call"` | `(param i32 i32 i32 i32 i32 i32 i32) → i64` | Blocking RPC `(callee_name_ptr, callee_name_len, func_name_ptr, func_name_len, args_ptr, argc, timeout_ms)`; returns the callee's result or a negative error code (-1 no task, -2 self, -3 timeout, -4 callee died, -5 callee queue full (4 deep), -6 bad ptr, -7 argc, -8 not exported, -9 call cycle, -10 foreground context) |
| `"ipc"."status"` | `() → i32` | Last `ipc.call` status for this task: 0 = ok, negative = error code |
| `"ipc"."recv"` | `() → i32` | 1 if a request is pending for this task, 0 if none (peek, non-blocking) |
| `"ipc"."argc"` | `() → i32` | Arg count of the pending request |
| `"ipc"."arg"` | `(param i32) → i32` | Arg `i` of the pending request |
| `"ipc"."func_name"` | `(param i32 i32) → i32` | Copy the pending request's function name into callee memory (dst, cap); returns bytes copied, -1 if none |
| `"ipc"."respond"` | `(param i64) → i32` | Complete the pending request with `result` and unblock the caller; 0 on success, -1 if none |
| `"ipc"."caller"` | `() → i32` | The pool slot of the task whose request this task last *peeked*, or -1 if none — lets a service tell *who* asked |

---

## Passing Arguments

The shell `run` (and `task-run`) command handles its arguments two ways:

1. Up to 8 trailing integers are parsed and pushed on the value stack before
   `main` is called — non-numeric arguments are silently skipped.
2. The arguments are joined into one space-separated string (truncated at
   128 bytes) and exposed to `env.args_get`.  For `task-run` and auto-spawn
   this string holds only the arguments after the module name; for `run` it
   also includes the module name.

A WAT module receives the integers as declared parameters:

```wat
(func (export "main") (param $n i32)
  local.get $n
  call $fib
  call $print_int
)
```

```
> run fib.wasm 20
6765
```

Rust modules export `main` with no parameters (as all current ones do); they
read the raw args string via `env.args_get` into linear memory.

---

## Constraints

- Linear memory: up to `MAX_MEM_PAGES = 512` pages × 64 KiB = **32 MiB per instance slot**; initial size comes from the module's memory section, and `memory.grow` can extend it up to that cap
- Maximum 128 locals per function (params + declared locals)
- Maximum call depth: 128 frames (`CALL_DEPTH`)
- No OS-provided heap — all allocations (e.g. `wee_alloc` in Rust crates) come from the module's own linear memory
- Rust modules must be `#[no_std]`