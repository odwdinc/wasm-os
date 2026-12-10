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
| `gb-wasm/gb.wasm` | → `gb-wasm/gb.wasm` | Game Boy emulator (Rust) |
| `nes-wasm/nes.wasm` | → `nes-wasm/nes.wasm` | NES emulator (Rust) |
| `doom/` | → `doom.wasm` | Doom (C sources under `doom-src/`, built via stub headers) |
| `test/src/lib.rs` | → `test.wasm` | Integration-test module (interpreter/JIT assertions); `hang.wasm` is a deliberate-hang variant |
| `arith/arith.wat` | → `arith.wasm` | Arithmetic operations demo |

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
| `"env"."fb_blit"` | `(param i32 i32 i32)` | Blit a packed 0x00RRGGBB pixel buffer from WASM memory to the framebuffer (ptr, width, height); blits extending past linear memory are silently ignored |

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