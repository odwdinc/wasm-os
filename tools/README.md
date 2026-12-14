# tools/

Build, packaging and debugging helpers for WASM-First OS.

| Tool | Purpose |
|---|---|
| `run-qemu.sh` | Full pipeline: build userland + kernel, boot QEMU.  Modes: `debug` (default, VGA window), `release`, `headless` (serial only, CI), `gdb` (headless, waits on tcp::1234) |
| `build-image.sh` | Build step 2 of 3: compile userland, then build the kernel and produce the bootable BIOS `kernel-bios.img` |
| `wasm-pack.sh` | Build step 1 of 3: compile every `.wat` under `userland/` with `wat2wasm` and build the Rust `cdylib` crates for `wasm32-unknown-unknown` |
| `pack-fs.sh` | Pack files into a FAT `disk.img` (default 32 MiB, any size ≥ 2 MiB; FAT12/16/32 chosen by `mkfs.fat`).  `build-image.sh` drives it with the `.wasm` artifacts + `data/*` |
| `shadow_check.sh` | The JIT shadow-mode cross-check gate (E1 Sprint 4): builds `--features jit_shadow` into `target-shadow/`, boots headless, drives `userland/test/shadow.wat` (JIT-rejected entry → interpreter dispatch → every callee dual-run), fails on any `[jit_shadow] MISMATCH` |
| `mcp-qemu/` | MCP server exposing QEMU + GDB as agent tools (persistent breakpoints, serial, VGA screenshots, PS/2 input injection, audio capture) — see [`mcp-qemu/README.md`](mcp-qemu/README.md) |

## Rules

- **Test the guest only through `tools/mcp-qemu/`** — never boot QEMU from a
  shell command.  KVM visibility is per-process: a shell-launched QEMU never
  sees `/dev/kvm` and silently drops to TCG (~10× slower), which makes every
  timing/golden-frame claim meaningless.  The MCP rig keeps state between
  turns (breakpoints, injected input) and passes `-cpu host` (KVM) /
  `-cpu max` (TCG).
- `qemu_start` boots the **debug** image only; stop it (`qemu_stop`) before
  any other QEMU touches the image files or the write lock will make the other
  one die instantly.