# wasm-test/

Host-side test crate for the WASM runtime.  It builds the kernel's pure cores
into std test binaries (`#[path]`-includes them, so kernel code is tested
without booting anything) and drives a real QEMU session for end-to-end
checks.  Runs with:

```bash
cd wasm-test && cargo test
```

`.cargo/config.toml` overrides the root workspace's `build.target` so this
crate builds for the host (`x86_64-unknown-linux-gnu`) — otherwise std tests
cannot run.

## Tests (`tests/`)

| File | What it covers |
|---|---|
| `userland.rs` | Runs userland modules host-side via `run_app` and asserts output (hello, greet, fib) |
| `qemu.rs` | Drives a real QEMU session: shell/task output for hello, arith, collatz, counter, fib, primes; `httpd` end-to-end over TCP; `qemu_test_ipc` (the error matrix, the queue, and the A→B→A cycle guard via `ipc_cycle.wasm`); `qemu_test_de` (WM selftests, kill → relaunch, and the GUI-stomp guard — its subject is `userland/test/stomp.wasm`, a fixture that never declares a window *by construction*, so it cannot be invalidated by an app later adopting `win_open`); `qemu_test_jit_traps` (trap fixtures); `qemu_test_jit_coverage` (known-good modules compile N/N with zero rejects); `qemu_test_f32` |
| `console.rs`, `input.rs`, `keyboard.rs`, `keyboard_routing.rs`, `mouse.rs`, `gamepad.rs`, `audio.rs`, `surface.rs`, `ipc.rs` | DE-epic / E2-epic host-side unit tests of the kernel's pure cores (capture rings, input queues + focus, routing priority, gamepad state, audio ring, surface pool, mailbox RPC) |
| `wm_core.rs` | WM core model: window hit-testing, resize, cursor shapes, task-manager view; also mirrors the kernel's `EV_*` constants and key codes to prove they agree |
| `gb_padmap.rs` | Game Boy joypad mapping (stdctl → gb bits) |
| `f32_ops.rs`, `i32_ops.rs` | Interpreter float/int op results against hand-written expected values (the oracle for the JIT) |
| `shadow_fixture.rs` | Host-side half of the JIT shadow gate: checks `userland/test/shadow.wat`'s 35 constants against the interpreter |
| `common/mod.rs` | Shared helpers + the f32 expected-value table |

## Conventions

- Pure kernel cores are `#[path]`-included here and unit-tested against the
  same source the kernel compiles — a fix lands in one place and is proven in
  both.
- QEMU-dependent tests use the MCP QEMU rig (`tools/mcp-qemu/`) when timing or
  golden-frame claims matter; a sandboxed shell QEMU drops to TCG and is ~10×
  slower, so treat its timings as meaningless.  **Inside a sandbox the whole
  `qemu.rs` suite fails with `Error: Eof` in under a second** — QEMU cannot open
  its audio socket (`Failed to connect to PipeWire instance: Operation not
  permitted`) and exits at spawn, before any guest code runs.  That is
  environmental, not a regression: run the other `--test <name>` targets for
  real and replay the QEMU scenarios by hand over the MCP serial console.