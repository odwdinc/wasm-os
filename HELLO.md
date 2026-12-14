🚀 **A WASM-first OS that now runs DOOM, NES & Game Boy emulators and a desktop — looking for contributors**

We've got a bare-metal OS (via QEMU) where **WebAssembly is the entire user
world**: no POSIX, no native binaries, no syscalls — just WASM modules, host
functions, and a kernel that treats a module as the unit of execution.

It's well past the "hello world OS" phase.  Right now it boots to a shell,
mounts a FAT disk, JIT-compiles WASM to x86-64, runs a desktop window manager,
and plays DOOM, Super Mario Bros. 3 and Pokémon Red inside its own windows —
all as WebAssembly modules.

Now we're opening it up.

---

## 🧠 What this project is about

This is a research-driven OS that explores:

* WebAssembly as the **primary application ABI**
* VM isolation instead of ring 0 / ring 3 separation
* Replacing syscalls with **host function interfaces**
* A smaller, more predictable execution model

Think: somewhere between a microkernel, a unikernel, and a WASM runtime — but
designed to run on bare metal.

---

## 🎯 Where we are

The runtime is mature:

* **Interpreter + x86-64 JIT** — WASM compiles to native code; the interpreter
  stays the correctness oracle (a shadow-mode cross-check gate diffs them)
* **Desktop** — a window manager (menu bar, windows, drag/resize, alerts), a
  desktop environment (icons, console + GUI windows, task manager), inter-task
  RPC (IPC), and a gamepad/input-routing layer
* **Real apps as WASM** — NES and Game Boy emulators, DOOM (id's source), an
  in-OS WAT assembler, a TCP HTTP server
* **Audio** — PC-speaker tones + a PCM ring into an SB16
* **Networking** — hand-rolled TCP/IP (ARP, IP, TCP, UDP, DHCP) over virtio-net

---

## 🧭 Where we're going

The next epics (plans in [`docs/`](docs/)):

* **E4** — a window server & client SDK: real app↔WM IPC instead of the current
  kernel-mediated surfaces
* **E5** — robustness: close the open anomalies (the intermittent DOOM
  in-window freeze, the GUI-mode strand)
* **E6** — desktop completeness (cursor theming, …)
* **E7** — IPC & mailbox enhancements
* **E8** — WASM spec & runtime completeness

Longer term: a self-hosted toolchain, and exploring eliminating traditional
process boundaries entirely.

---

## 🛠️ Where you can help

We've broken work into clean areas so you can jump in where you're strongest:

### 🔹 Runtime / WASM

* JIT coverage & correctness (the shadow gate catches divergence)
* Memory model + safety guarantees
* Host function interface design

### 🔹 Kernel / Systems

* Memory management, interrupts + scheduling
* Device drivers (keyboard, mouse, storage, virtio-blk/virtio-net, audio)

### 🔹 Desktop / Apps

* The window manager & desktop environment
* Porting more apps to WASM (the surface + input plumbing is generic)

### 🔹 Tooling

* Dev UX inside the OS (the in-OS WAT assembler, shell)
* Build pipeline, debugging + tracing (the MCP QEMU rig)

### 🔹 Language / Compiler

* WAT support, self-hosted compilation

---

## 🧩 Why this is interesting

* You get to work **close to the metal** *and* at the runtime level
* It challenges long-standing OS assumptions (syscalls, privilege rings)
* It's small enough to understand, but deep enough to matter
* It's a clean playground for experimenting with isolation models, execution
  environments, and language/runtime boundaries

---

## 🧪 Current state

* Boots reliably in QEMU (BIOS boot); VGA + serial console, PS/2 keyboard + mouse
* WASM modules execute via a stack-machine interpreter **and** an x86-64 JIT
  (per-function; a rejected function traps loudly, never silently no-ops)
* Persistent FAT filesystem over virtio-blk; in-OS WAT assembler
* Hand-rolled TCP/IP stack over virtio-net; a WASM HTTP server
* Cooperative round-robin scheduler with a preemption watchdog; inter-task IPC
* A desktop: window manager, desktop environment, task manager, input routing
* Emulators & games as WASM: NES (SMB3), Game Boy (Pokémon Red), DOOM — all
  rendering inside WM windows via a kernel surface pool
* Audio: PC-speaker + PCM ring → SB16

We're past the "hello world OS" phase and into **real systems design tradeoffs**.

---

## 🤝 Who we're looking for

* Systems programmers (Rust/C/C++)
* Runtime / VM engineers
* People interested in OS design experiments
* Folks who like building weird but principled systems

You don't need to be an OS expert — just comfortable reading low-level code and
reasoning about performance and safety.

---

## 🧭 How to get involved

* Check out the repo
* Pick an area above
* Open an issue / discussion with what you want to tackle
* Or just start hacking and send a PR

If you've ever wanted to rethink what an OS *should* look like in a WASM-first
world, this is a good place to do it.

Let's build something weird and useful.