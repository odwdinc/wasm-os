# 🤝 CONTRIBUTING.md

Welcome! This project is an experimental **WASM-first operating system**, and contributions are a core part of pushing the design forward.

This guide will help you get from zero → first PR quickly and safely.

---

# 🧠 Project Mindset

This is a **research system**, not a production OS.

We value:

* Working code over perfect abstractions
* Small, testable changes
* Clear reasoning over cleverness

Expect things to evolve.

---

# 🚀 Getting Started

## 1. Prerequisites

* Rust nightly (see `rust-toolchain.toml` — toolchain is pinned)
* `x86_64-unknown-none` target: `rustup target add x86_64-unknown-none`
* `wasm32-unknown-unknown` target (for the userland Rust crates): `rustup target add wasm32-unknown-unknown`
* `wabt` (for `wat2wasm`): `sudo apt install wabt`
* QEMU: `sudo apt install qemu-system-x86`
* `dosfstools` + `mtools` (for `mkfs.fat` / `mcopy`, used by `pack-fs.sh`)

---

## 2. Build & Run

```bash
# Full pipeline: compile userland .wat → build kernel → launch QEMU
./tools/run-qemu.sh

# Or step by step:
./tools/wasm-pack.sh      # compile userland/*.wat → *.wasm  (requires wabt)
./tools/build-image.sh    # build kernel ELF + disk image
./tools/run-qemu.sh       # boot in QEMU
```

You should see a boot log ending in a shell prompt:

```text
vga::init - framebuffer
[mem] phys_mem_offset=0x…
memory::init
jit: code buffer base=0x… size=8192 KiB
pit: TSC calibrated (… MHz)
virtio-blk: FAT volume mounted
network: initialized
Type 'help' for commands.
> _
```

If it boots and you can type, you’re ready.

> **AI-assisted debugging:** `tools/mcp-qemu/` is an MCP server that exposes
> QEMU + GDB (breakpoints, stepping, memory, JIT tables, serial console,
> screenshots) as tools for Claude Code — see [`tools/mcp-qemu/README.md`](tools/mcp-qemu/README.md).

> **Note:** Run `wasm-pack.sh` before building the kernel if you change any `.wat` files.
> `build-image.sh` packs the resulting `.wasm` binaries into `disk.img`, which
> QEMU attaches as a virtio-blk device; the kernel loads them from the FAT
> volume at boot.

---

## 3. Read First

Before contributing:

* `README.md` → project overview
* `AGENTS.md` → architecture + rules

---

# 🧩 How to Contribute

## Step 1: Pick a Task

Good starting points:

* Bug fixes and error-message improvements
* JIT opcode coverage: the `[jit] reject opcodes:` line at spawn time lists
  opcodes the JIT does not compile (interpreter fallback) — pick one and
  teach `jit/compile.rs` to emit it
* Sprint 6 items in [JIT_Agile_plan.md](docs/JIT_Agile_plan.md): frame pacing,
  `fb_blit` audit, JIT regression tests

The sprint plans in `docs/` are historical; the README and
`docs/architecture.md` describe current behaviour.

---

## Step 2: Create a Branch

```bash
git checkout -b feature/short-description
```

---

## Step 3: Make Small Changes

Keep PRs:

* Focused
* Reviewable
* Testable in isolation

---

## Step 4: Test in QEMU

Before submitting:

* [ ] System boots
* [ ] Terminal works
* [ ] No regressions
* [ ] Feature behaves as expected

---

## Step 5: Open a PR

Include:

* What you changed
* Why you changed it
* Any tradeoffs

---

# 📦 Contribution Areas

## 🔹 Kernel

* Memory management
* Interrupt handling
* Device drivers

## 🔹 WASM Runtime

* Instruction support
* Execution engine
* Validation

## 🔹 Host Interface

* API design
* Capability model
* Safety boundaries

## 🔹 Filesystem

* File structures
* Persistence
* APIs

## 🔹 Tooling

* Build system
* Debugging tools
* Developer UX

---

# ⚙️ Development Rules (Important)

## 1. Keep the system bootable

If it doesn’t boot in QEMU, it’s a blocker.

## 2. Don’t break the terminal

Input/output must always work.

## 3. Prefer small PRs

Large rewrites are hard to review and risky.

## 4. Avoid unnecessary dependencies

Especially in kernel code.

## 5. Document non-obvious decisions

Particularly around:

* memory
* safety
* WASM behavior

---

# 🧪 Testing Guidelines

## Required

* Boots successfully
* Terminal accepts input
* Existing commands still work
* WASM execution not broken

## Recommended

* Unit tests (where possible outside kernel)
* Serial logging for debugging

---

# 🧱 Coding Standards

## Rust

* `#![no_std]` for kernel code
* Minimize `unsafe`
* Document every `unsafe` block

## Style

* Clear naming
* Small functions
* Avoid hidden global state

---

# 🐛 Reporting Issues

When opening an issue, include:

* What happened
* What you expected
* Steps to reproduce
* Logs / screenshots (if relevant)

---

# 💡 Good First Contributions

If you’re new, try:

* Improve WASM error messages (e.g. show the bad opcode byte)
* Teach the JIT one more opcode (see the `[jit] reject opcodes:` report)
* Add a new shell command (see `kernel/src/shell/commands/` for examples)

---

# 🚫 What to Avoid

* Large architectural changes without discussion
* Breaking existing functionality
* Overengineering early systems
* Adding heavy libraries

---

# 🧭 Design Philosophy

We are exploring:

* WASM as a system interface
* VM-based isolation
* Simpler OS abstractions

Not trying to:

* replicate Linux
* support POSIX
* be production-ready

---

# 🤖 AI Contributions

AI-generated contributions are welcome, but must:

* Follow all rules above
* Be understandable and reviewable
* Avoid large, speculative changes

---

# 📌 Final Checklist Before PR

* [ ] Builds successfully
* [ ] Boots in QEMU
* [ ] Terminal works
* [ ] No regressions
* [ ] Code is readable
* [ ] Unsafe code is documented

---

# 🙌 Thanks

Every contribution helps push this experiment forward.

Let’s build something weird—and make it work.
