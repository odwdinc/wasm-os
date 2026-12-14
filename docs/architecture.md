# Architecture

## Overview

WASM-First OS is a bare-metal x86_64 kernel written in `no_std` Rust (with `alloc`).
The OS itself is the single `kernel` crate; host-side tooling lives in `runner/`
(ELF → bootable image) and `wasm-test/` (integration tests).
WebAssembly modules are the only user-visible execution unit — there are no processes, no POSIX, no native binaries.

```
+-----------------------------+
|     WASM Modules (.wasm)    |  ← userland/
+-----------------------------+
|  WASM Interpreter + JIT     |  ← kernel/src/wasm/, kernel/src/jit/
|  - loader / engine / interp |
|  - x86-64 JIT (per-fn, with |
|    interpreter fallback)    |
|  - host function registry   |
|  - task scheduler           |
+-----------------------------+
|  Shell + FAT Filesystem     |  ← kernel/src/shell/, kernel/src/fs/
|  - command dispatcher       |
|  - CWD tracking             |
|  - virtio-blk (FAT volume)  |
+-----------------------------+
|  TCP/IP Network Stack       |  ← kernel/src/drivers/netstack/
|  - virtio-net PCI driver    |
|  - ARP, IP, TCP, UDP, DHCP  |
|  - socket host functions    |
+-----------------------------+
|  Drivers + Interrupts       |  ← kernel/src/drivers/, interrupts/
|  - framebuffer, serial      |
|  - PS/2 keyboard, PIT timer |
+-----------------------------+
|  x86_64 bare metal / QEMU   |
+-----------------------------+
```

---

## Boot Sequence

1. BIOS loads the bootloader (built by the `bootloader` crate, BIOS mode; the `runner` crate wraps the kernel ELF into `kernel-bios.img`)
2. Bootloader sets up long mode, page tables, and calls `kernel_main`
3. `kernel_main` initialises the file table, serial, interrupts, the host-function registry, and the framebuffer
4. The physical-memory mapping offset is resolved and `memory::init` records it (page-table walking for virt→phys translation)
5. `jit::make_jit_executable()` clears the NX bit over the JIT code buffer; `pit::calibrate_tsc()` calibrates RDTSC against the PIT
6. The FAT volume is mounted over virtio-blk (no ramdisk fallback at boot — without a device or volume the in-memory file table stays empty)
7. All files from the mounted FAT volume are loaded into the in-memory file table
8. The network stack is initialised; a spin-poll loop waits for DHCP to bind
9. The cooperative round-robin scheduler starts (`scheduler::run`) — the shell and WASM tasks share the loop; a PIT watchdog force-suspends tasks that run past a 50-tick (50 ms) quantum

Stack size: 3 MiB (configured via `BootloaderConfig::kernel_stack_size`; the interpreter struct and its `Result` temporaries are large, call frames are heap-boxed).

---

## Kernel Components

### Framebuffer (`vga.rs`)

- Writes directly to the linear framebuffer provided by the bootloader
- 8×8 pixel bitmap font for printable ASCII (32–126)
- Tracks character cursor (col, row); scrolls when the last row is exceeded
- `clear_screen()` zeroes the framebuffer and resets the cursor
- Protected by a `spin::Mutex`
- All output is also mirrored to the serial port (`drivers/serial.rs`) for headless use

### Serial (`drivers/serial.rs`)

- 16550 UART on COM1 (I/O base 0x3F8), 115200 8N1, FIFOs enabled
- `write_byte` / `write_str` — output (mirrored from the `print!` macro)
- `read_byte` — non-blocking receive from the IRQ4-fed RX ring (used by the shell for serial terminal input)
- A raw `0x03` received byte raises the task kill request (Ctrl+C)

### Keyboard (`drivers/keyboard.rs`)

- Polled PS/2 driver (scancode set 1) — no IRQ1; the shell editor and host functions poll the controller
- `try_next_key()` — non-blocking decode to `Key`; used by the shell editor and `env.read_line`
- `try_sc()` — non-blocking raw scancode byte; used by `env.read_char`
- Tracks Shift/Ctrl state; Enter triggers command dispatch in the shell editor

### Mouse + Input Path (`drivers/mouse.rs`)

IRQ-driven mouse with a software demux against the keyboard:

```
 PS/2 mouse (IRQ12)                 shell: mouse <dx> <dy> <btn>
        |                                   |
        v                                   v
  ISR: set MOUSE_MODE,               mouse::inject()  (synthetic
  queue 3-byte packets               packets, FIFO cap 16)
        |                                   |
        +--------------> mouse::pump() <----+
                          |   (scheduler loop AND
                          |    env.mouse_state)
                          v
                 cursor state (x, y, buttons),
                 clamped to the framebuffer
                          |
                          v
                env.mouse_state  ------>  WM task (userland/wm)
```

- The IRQ12 ISR (slave PIC bit 4) sets `MOUSE_MODE`; the polled drain reads
  3-byte packets from port 0x60 into a FIFO.  `pump()` drains the FIFO into
  the absolute cursor state and runs from both the scheduler loop and the
  `env.mouse_state` host function.
- `mouse::inject()` feeds the same FIFO from the shell `mouse` command — the
  input source for headless E2E (no physical mouse required).
- Reentrancy (WM epic Sprint 3/4 fixes): under PIT preemption `pump` and
  `inject` can interleave across scheduler and host-function contexts.  The
  FIFO drain + `drain_mouse` + stale-partial-packet guard run under
  `cli`/`sti`; `drain_keyboard` runs *after* `sti` so bytes buffered behind a
  pending IRQ12 are decoded as mouse packets, never misattributed as
  scancodes (the real-mouse garble regression).
- `env.mouse_state` packs x (bits 0–15), y (16–31), button mask (32–34) into
  one i64 for the WM.

### Input routing to apps (DE epic, Sprint 4)

The WM owns the cursor; the kernel owns the routing.  One derived rule decides
who receives input each frame — `WmState::input_target()`: the focused window,
unless an alert, an open dropdown, or an in-progress drag/resize owns the
input (then `None`, mirrored as `input_focus(-1)` so the shell keeps the keys).
Because it is derived rather than stored, closing a menu or finishing a drag
restores the same focus with nothing remembered, and a window whose task dies
loses focus on the same `destroy` funnel that clears the kernel's router.

```
 keyboard (IRQ1)                        WM task (userland/wm)
      |                                       |
      v                                       | env.mouse_state
 keyboard::feed → ROUTE_KEY_HOOK              |
      |                                       v
      |  focus set?                    WmState::input_target()
      +-- input::route_key ---------->   |  focused window minus
          (focused task's queue)         |  alert / dropdown / drag
                                         |
                       focus != None ----+--> env.input_focus(handle)
                                          |
                       mouse edges -------+--> env.input_push(handle, 2/3, x, y)
                                          |    x/y = content-local pixels
                                          v
                             app task: env.input_next()  (non-blocking poll)
```

- **Keyboard**: `drivers/keyboard.rs` decodes every scancode and calls the
  `ROUTE_KEY_HOOK` (`input::route_key`).  With a focus set the key lands in
  that task's queue and the shell never sees it; **Ctrl+C is never routed** (it
  stays a kernel-level foreground kill), so it works from anywhere.
- **Mouse**: the WM translates the absolute cursor to the focused window's
  **content-local** pixels — `(0, 0)` is the top-left of the content area, just
  under the title bar — and pushes `EV_MOUSE_MOVE` / `EV_MOUSE_BUTTON` with
  `env.input_push`.  An event is only delivered while the cursor is inside that
  rect: moves or clicks on chrome, the menu bar or another window are
  suppressed, not clamped.  The WM keeps the letterbox rect for compositing
  only; an app that renders a kernel surface maps content-local → native
  pixels itself.
- **Apps opt in** by polling `env.input_next()` (packed
  `(kind << 32) | (a << 16) | b`; 0 = empty).  `userland/kbdtest` is the
  reference consumer: it echoes keys, moves and button edges, which is what
  makes the routed path provable live.
- The WM mirrors the kernel's `EV_MOUSE_*` kind constants (it cannot depend on
  the kernel); `wasm-test/tests/wm_core.rs` includes the kernel's
  `wasm/input.rs` and asserts the two agree, so they cannot drift silently.

### GUI Mode (`wasm/engine.rs`)

- `env.gui_acquire` — exclusive screen ownership for a GUI task; while held,
  the kernel VGA `_print`/`clear_screen` are muted (serial is unaffected), so
  kernel text never overdraws the WM.
- Ownership is auto-released in `engine::destroy`: a killed or crashing GUI
  task can never strand the shell.  Release clears the framebuffer and the
  shell prompt redraws on a clean terminal (Ctrl+C lifecycle E2E, Sprint 6).

### PIT Timer (`drivers/pit.rs`)

- Configured for 1 kHz (IRQ0, divisor 1193); `ticks()` returns the monotonic tick count (1 tick = 1 ms)
- Tick counter drives `sleep_ms` task wakeups; the timer ISR also runs the preemption watchdog (`QUANTUM_TICKS = 50`) that force-suspends non-yielding tasks
- `calibrate_tsc()` measures the TSC against one PIT tick so `uptime_ms()` is sub-millisecond accurate
- Also remaps the 8259 PIC so hardware IRQs don't collide with CPU exceptions

### Shell (`shell/mod.rs`, `shell/input.rs`, `shell/commands/`)

- Non-blocking line editor: `input::poll_once` is called by the scheduler each iteration
- Simple tokenizer — splits on whitespace (or double-quoted strings), up to 8 arguments
- Ring-buffer command history (16 entries, 128 bytes/entry)
- Current working directory (CWD) tracked in a static 128-byte buffer; lazy-initialised to `"/"`
- Commands dispatched by name to individual modules in `shell/commands/`
- `input::read_line` — blocking keyboard/serial line read, used by the `edit` command

**Available commands:**

| Command | Module | Description |
|---|---|---|
| `help` | `help.rs` | List all commands |
| `echo` | `echo.rs` | Print arguments |
| `history` | `history.rs` | Show command history |
| `clear` | `clear.rs` | Clear screen |
| `ls` | `ls.rs` | List files in CWD (via FAT) |
| `cat <file>` | `cat.rs` | Print file contents (CWD-relative); non-UTF-8 files print a one-line binary summary |
| `cd <dir>` | `cd.rs` | Change CWD; validates with `fat_is_dir` |
| `mkdir <dir>` | `mkdir.rs` | Create FAT directory |
| `df` | `df.rs` | Show FAT volume space usage |
| `rm <name>` | `rm.rs` | Remove a file from FAT and in-memory table |
| `write <name> <hex>` | `write.rs` | Write hex-encoded bytes as a new file (immediately to FAT + table) |
| `edit <name>` | `edit.rs` | Line-append editor (`:w` save, `:q` quit) |
| `save` | `save.rs` | Rewrite the whole in-memory table to the FAT volume |
| `info [name]` | `info.rs` | Module section info, or tick count if no name |
| `run <name> [args]` | `run.rs` | Execute a `.wasm` module synchronously |
| `ps` | `ps.rs` | List active WASM instance pool slots |
| `task-run <name> [args...]` | `tasks.rs` | Spawn a module as a background task; numeric args are forwarded to `main`, the raw arg string to `env.args_get` |
| `<name> [args...]` | `shell/mod.rs` | Auto-spawn: if `<name>.wasm` exists on the filesystem, equivalent to `task-run <name>.wasm [args...]` |
| `task-kill <id>` | `tasks.rs` | Kill a task by ID (alias: `kill`) |
| `tasks` | `tasks.rs` | List all tasks with state |
| `mouse [dx dy btn]` | `mouse.rs` | Cursor state; `<dx> <dy> <btn>` injects a PS/2-style packet |
| `ipc [dump]` | `ipc.rs` | Per-slot IPC mailbox + blocked-record table (`ipc dump`) |
| `mem` | `mem.rs` | Heap and JIT-buffer usage against their ceilings, plus the live task count (DE epic, Sprint 5) |

### Filesystem (`fs/`)

The filesystem layer has two parts:

**FAT driver (`fs/fat.rs`)** — wraps `rust-fatfs` (FAT12/16/32):

| Function | Description |
|---|---|
| `mount_virtio(blk)` / `mount_ramdisk(bytes)` | Mount the volume (boot uses `mount_virtio` only) |
| `fat_list(cb)` | Enumerate root-directory files: `cb(name, size)` |
| `fat_list_path(path, cb)` | Enumerate a directory path: `cb(name, size, is_dir)`, skips `.`/`..` |
| `fat_read_file(name)` | Read a root-directory file into a `Vec<u8>` |
| `fat_read_path(path)` | Read a file at an arbitrary path into a `Vec<u8>` |
| `fat_write_file(name, data)` | Write or overwrite a root-directory file |
| `fat_remove_file(name)` | Delete a file |
| `fat_mkdir(name)` | Create a directory |
| `fat_is_dir(name)` | Check if a path is a directory |
| `fat_disk_stats()` | Return `Some((total_bytes, free_bytes))` |

**In-memory file table (`fs/mod.rs`)** — static storage for the `'static` slices required by the WASM engine:

| Pool | Shape | Purpose |
|---|---|---|
| `FILE_TABLE` | 64 entries | Name → `&'static [u8]` registry |
| `FILE_BUF` | 16 MiB bump arena | Files loaded from FAT at boot |
| `WRITE_POOL` | 16 slots × 4 KiB | Files written during the session |

`load_fat_files_to_table()` — called at boot; reads every FAT file into `FILE_BUF` and registers it in `FILE_TABLE`.

### Networking (`drivers/virtio_net.rs`, `drivers/netstack/`)

The network stack is hand-rolled (no third-party crate) and lives entirely in `no_std` Rust.

**virtio-net driver (`drivers/virtio_net.rs`)**

- Detects the virtio-net PCI device via I/O port enumeration (legacy virtio transport, vendor 0x1AF4 / device 0x1000)
- Initialises virtqueue rings (RXQ=0, TXQ=1) at the queue depth the device reports via `QUEUE_NUM` — QEMU 10 reports 1024 (8 pages of ring storage) despite its help text claiming a 256 default
- Static virtqueue storage is 64 pages per buffer (`VIRTQ_BUF_PAGES`, same in `virtio_blk.rs`) so the physically-contiguous-page scan survives ordinary link-layout shifts; the BSS frame mapping is only sparsely contiguous
- `net_send(frame)` — enqueue one descriptor (with a 10-byte virtio net header), kick the TX virtqueue
- `net_recv(buf) -> Result<usize, ()>` — poll the RX used ring, copy data out, refill the descriptor

**Network stack (`drivers/netstack/`)**

The `NetworkStack` struct owns all protocol state and is polled from the scheduler once per loop iteration.

| Module | Responsibility |
|---|---|
| `mod.rs` | `NetworkStack`: ARP cache, TCP/UDP socket tables, `poll()`, `handle_eth()`, `send_ip()` |
| `ethernet.rs` | Ethernet II frame parser and builder; MAC address type |
| `arp.rs` | ARP table (`ip → MAC`); encode/decode ARP request/reply; MAC learning from incoming IPv4 frames |
| `ip.rs` | IPv4 packet parser/builder; `ip_chksum` (one's-complement over the 20-byte header only) |
| `tcp.rs` | TCP segment parser/builder; `TcpSocket` state machine (Closed / Listen / SynSent / SynRecv / Established / FinWait1 / FinWait2 / CloseWait / Closing) |
| `udp.rs` | UDP datagram parser/builder; `UdpSocket` receive queue |
| `dhcp.rs` | DHCP DISCOVER/OFFER/REQUEST/ACK client; binds kernel IP at boot via a spin-poll loop |

**QEMU networking**

QEMU SLiRP (`-netdev user`) provides:
- Guest IP: `10.0.2.15` (assigned via DHCP)
- Gateway/host: `10.0.2.2`
- `hostfwd=tcp::8080-:8080` — forwards host port 8080 to guest port 8080

The kernel seeds its ARP cache from the Ethernet source MAC of every incoming IPv4 frame, so TCP replies to the SLiRP gateway work without waiting for an ARP exchange (SLiRP never sends ARP requests before opening connections).

### Block Devices (`fs/block.rs`, `drivers/virtio_blk.rs`)

- `BlockDevice` trait — `read_block(lba, buf)` / `write_block(lba, buf)` / `block_count()`
- `Ramdisk` — in-memory block device backed by a static 128 KiB array (no boot-path users)
- `VirtioBlk` — legacy virtio PCI transport (vendor 0x1AF4 / device 0x1001); polled virtqueues over the device's I/O BAR, with physical page addresses handed to the device via the page-table walker.  All I/O is synchronous; no interrupt handler is installed.

### WASM Subsystem (`wasm/`)

See [wasm-runtime.md](wasm-runtime.md) for full details.

- **`loader.rs`** — zero-copy WASM binary parser
- **`engine.rs`** — instance pool (`MAX_INSTANCES = 8`), host function registry, `spawn`/`start_task`/`resume_task`/`destroy` API; per-task 2 MiB fiber stacks for cooperative yield/resume (a task-context `spawn` peaks ~1.46 MiB — see DE-epic note in `AGENTS.md`)
- **`interp.rs`** — stack machine interpreter; fixed-size arrays plus heap-boxed call frames
- **`task.rs`** — cooperative task wrapper; integrates with `scheduler.rs`
- **`ipc.rs`** — inter-task RPC mailbox state machine (pure core; § IPC below)
- **`console.rs`** / **`input.rs`** — DE-epic (Sprint 0): per-task console-capture rings and input event queues + focus registry (pure cores + wrappers); keyboard focus routing via a fn-pointer hook
- **`surface.rs`** — DE-epic (Sprint 3): the GUI window-surface pool (§ Window surfaces below); pure `SurfaceState` + `write_frame` core with `static mut` wrappers

### Window surfaces (`wasm/surface.rs`, `vga.rs`)

DE-epic (Sprint 3).  GUI apps (`nes` 256×240, `doom` 640×400, `gb` 160×144)
each render a full frame per tick with `env.fb_blit` and know nothing about
windows.  To window them **without touching the apps**, the kernel gives a
marked task a private pixel buffer and the WM composites it.

```
  WM task (GUI-mode owner, the only fb_* writer)
    │ win_attach(handle, w, h)            ┌─ surface pool: 4 slots × 640×400×4
    ├──────────────────────────────────►  │   (fixed BSS, reusable, no allocator)
    │                                     └─ by_task[pool slot] → surface index
    │  app task: env.fb_blit(ptr, w, h)
    │      └─ host_fb_blit ── attached? ──yes──► copy into the surface, bump version
    │                          └──────no──────► vga::blit_rgb32 (today's path)
    │  WM per dirty frame: win_version(surf) changed?
    │      └─ win_blit(surf, dx, dy, dw, dh) ─► vga::blit_scaled_nearest
    │                                            (nearest-neighbour, clipped,
    │                                             one WRITER lock)
```

- **Redirection is per pool slot and inert by default.**  A task with no
  attached surface takes exactly the pre-Sprint-3 path, so `task-run nes.wasm`
  is byte-identical (golden frame-12 checksum verified in both paths).
- **Version is the only sync.**  `win_version` is bumped on every redirected
  blit; the WM damages a window when it changes.  No locks are held across
  tasks, and no pixel ever crosses into WM memory.
- **Lifetime.**  `engine::destroy` detaches a dying task's surface so the slot
  can be reused.  The WM notices via `task_list` and switches the window to
  its exit-banner state rather than compositing a freed surface.
- **Perf (KVM).**  The redirected blit is a memcpy into BSS and is ~48×
  *cheaper* than `blit_rgb32`'s per-pixel `write_volatile`: 19 µs vs ~910 µs
  per 256×240 frame.  The composite itself is content-independent —
  `blit_scaled_nearest` runs at ~21–22 ns per destination pixel (1370 µs for
  256×240, 5200 µs for 512×480, 11830 µs for 768×720), so a 640×400 DOOM
  window costs ~5.5 ms of the 16 ms budget.
- **An unwindowed app is rejected, not silently destructive (DE Sprint 5).**  An
  app with no surface gets none from `fb_blit`, and GUI mode mutes VGA *text*
  but not `fb_blit` — so it would paint over the desktop.  `host_fb_blit`
  checks `gui_owned_by_another(slot)` and, when another task holds GUI mode,
  rejects the blit instead: one serial line naming the slot
  (`[vga] fb_blit from task N rejected: GUI mode is owned by another task`),
  then nothing more (a one-shot `STOMP_NOTED`, so a 60 fps app cannot spam —
  and so a *second* unwindowed blitter is silent).
- **Declaring a window (E4 Sprint 4).**  ~~`GUI_APPS` is still the manual
  table.~~  The table and `gui_native_size` are **deleted**.  An app declares
  its own window — `win_present()` (is a desktop even running?) then
  `win_open(w, h)` (self-attach) — and the WM's `discover_gui` polls `win_list`
  each frame and *promotes* the task's window once a surface appears.  So
  GUI-ness is a property the **app** declares, not a name the WM looks up, and
  adding a framebuffer app needs no WM source edit.  `nes`, `gb` and `doom` all
  migrated.  The stomp guard's only remaining subject is the `stomp.wasm` test
  fixture, which is unwindowed by construction.
  **Gap:** the WM windows only tasks **it spawns** (`scan_tasks` detects death
  and feeds the task manager; it never opens a window), so `task-run nes.wasm`
  under a running WM attaches a surface nobody composites — invisible, desktop
  intact.

Epic plan: [DE_Agile_plan.md](DE_Agile_plan.md) · work log: [de_work.md](de_work.md).

### Task lifecycle from wasm (DE epic)

A task is not just something the shell starts.  From Sprint 0 on, a running
task can spawn, inspect, kill and watch its siblings through nine `env` host
fns, all keyed by the **engine pool handle** that `task_spawn` returns — the
same currency the IPC mailboxes use, chosen so rings and queues outlive the
task that owned them (an exit banner is drained *after* death).

```
  task (pool slot N)                    kernel                              WM (slot M, GUI owner)
    │ env.task_self() ────────────────► own handle                          │
    │ env.task_spawn(name,…) ─────────► find <name>.wasm on FAT,            │
    │                                  load + JIT + fiber on TASK_STACKS[k] │
    │                                  ◄─ pool handle ≥ 0 (or -1…-10)       │
    │ env.task_list(buf, cap) ────────► read-only snapshot of live slots    │
    │                                  ◄─ (handle, name[32], state,         │
    │                                       uptime_ms, flags) × cap         │
    │ env.console_read(h,…) ──────────► drain slot h's 4 KiB ring           │
    │ env.task_exit_code(h) ──────────► EXIT_CODES[h] (survives death)      │
    │ env.task_kill(h) ───────────────► engine::destroy(h) — the same funnel│
    │                                  as shell `task-kill` / Ctrl+C:       │
    │                                  GUI auto-release, IPC waiter cancel, │
    │                                  surface detach, JIT cleanup          │
    │                                                                       │
    │                          task_list snapshot ───────────────────────► │
    │                          (rows, exit banners, task manager, focus)    │
```

- **One snapshot, many consumers.**  The WM calls `task_list` once per frame
  and feeds the same array to the exit scan, the window-binding column and the
  task manager, so they cannot disagree.  `task_list` is read-only and takes no
  mailbox, so it never contends with IPC.
- **Dead is dead.**  `task_list` reports live slots only; a killed task simply
  stops appearing.  Everything that must outlive it — the console ring, the
  input queue, the exit code, the surface detach — is keyed by handle in a
  per-slot static and cleared only on *slot reuse* by `spawn`.
- **The manager is a system window.**  It has `task: None`, so the Sprint-4
  focus rule (`input_target()`) routes `-1` while it is frontmost: its keys
  never leak to an app and its close box kills nothing.  Exited rows are
  WM-derived (a window whose bound task died), not kernel-reported.
- **Perf (KVM).**  A full 8-task `task_list` poll block costs ~30 µs and a
  full 8-task yield round ~26 µs — negligible against the 16 ms frame budget.
- **Two monotonic resources, one readout.**  The global allocator is a bump
  heap with a no-op `dealloc` (20 MiB) and the JIT code buffer (8 MiB) is never
  rewound, so both only ever grow; the `mem` shell command prints either one
  against its ceiling.  `compile_jit`'s 512 KiB scratch buffer used to be a
  heap `Vec` per module compile and walked the heap forward on every spawn —
  it is now a BSS array (`JIT_SCRATCH`), which is what makes a spawn-heavy
  session survivable.  See `de_work.md`.

### IPC (`wasm/ipc.rs`)

Inter-task RPC — a task calls an exported function of another task by name.
One single-slot mailbox per *callee* plus one blocked record per *caller*;
the kernel only moves messages — it never re-enters another task's
interpreter.  Epic plan: [IPC_Agile_plan.md](IPC_Agile_plan.md).

- **Caller** (`ipc.call`): resolves the callee task by name, validates the
  export against the callee module, copies the request into the callee's
  mailbox, then blocks through the same fiber switch `env.yield` uses.  It
  resumes inside the host fn with the callee's result, or a
  timeout/deadline/error code.
- **Callee** (`ipc.recv` / `argc` / `arg` / `func_name` / `respond`): polls
  its mailbox from its own loop, dispatches via normal internal wasm calls,
  responds.  Identity is the function *name*, not an export index.
- **Scheduler** (`ipc::pump()` each iteration): expires deadlines → `-3`.
- **Lifecycle** (`engine::destroy` → `ipc::cancel_waiters_for`): waiters on
  a dead callee unblock with `-4`; the dead slot's own mailbox and blocked
  record are swept, so slot reuse can never inherit them.
- **Cycle guard** (`IpcState::would_cycle`, checked at block time): a
  blocked-chain walk rejects A→B→A (and longer) wait chains with `-9` — no
  wedge can form regardless of pool size (now `MAX_INSTANCES = 8`).
- **Debug**: the `ipc` shell command (`ipc dump`) prints each slot's
  mailbox + blocked record.

Timeout ≠ cancellation: a timed-out request stays in the callee mailbox
until the callee responds to it (late responses are dropped) or the caller
dies (its destroy sweeps it).  One request per callee; a request queue is
future work.

### JIT (`jit/`)

- **`mod.rs`** — 8 MiB static code buffer (`JIT_BUF`); `make_jit_executable()` clears NX bits over it at boot; runtime dispatch tables (`JIT_FN_TABLE`, `JIT_HOST_FN_TABLE`)
- **`emit.rs`** — byte-level x86-64 emitter (`CodeBuf`) with System V prologue/epilogue and instruction helpers
- **`compile.rs`** — WASM→x86-64 compiler: function bodies, control flow, calls (direct, indirect, host), and memory ops.  WASM operand stack = x86 RSP.  Functions using unsupported opcodes are not compiled; the interpreter runs them as a per-function fallback.  Compilation happens per function inside `spawn`, before any task runs.

### Scheduler (`scheduler.rs`)

- Round-robin cooperative loop: net pump → shell turn → Ctrl+C kill handling → next runnable WASM task → `hlt` when the shell reported no input and no task ran (a branch not currently reached — `poll_once` always reports input)
- Tasks are WASM instances stepped via `task::task_step`; the PIT tick count drives `sleep_ms` wakeups and the preemption watchdog
- Shell input loop (`input::poll_once`) runs as the main (non-task) execution context

---

## Memory Model

- Heap available via a 20 MiB bump allocator (`memory/allocator.rs`, `GlobalAlloc`; dealloc is a no-op)
- WASM linear memory: each instance slot has a dedicated static region (`SLOT_MEM[slot]`);
  `MAX_MEM_PAGES = 512` pages × 64 KiB = **32 MiB per slot**
- `memory.grow` is supported up to the slot limit; new pages are zero-filled
- In-memory FS pools (`FILE_BUF`, `WRITE_POOL`) are static arrays — no heap needed for file data
- The interpreter struct (~110 KiB) lives on the kernel stack inside `engine::spawn`; its call frames are heap-boxed
- The JIT code buffer is a static 8 MiB array, marked executable at boot by clearing NX bits in the page tables

---

## Host Interface

WASM modules interact with the kernel exclusively through imported functions.
There is no implicit access to memory, I/O, or other modules.

All imports are resolved by name at instantiation time via the host function registry.
`spawn` returns `RunError::ImportNotFound` if any import is unregistered.

| Import | Signature | Description |
|---|---|---|
| `"env"."print"` | `(param i32 i32)` | Print UTF-8 string from linear memory (ptr, len) |
| `"env"."print_int"` | `(param i32)` | Print i32 as decimal + newline |
| `"env"."print_i64"` | `(param i64)` | Print i64 as decimal + newline |
| `"env"."print_char"` | `(param i32)` | Print low byte as a single ASCII character |
| `"env"."print_hex"` | `(param i32)` | Print i32 as `0x` + 8 uppercase hex digits + newline |
| `"env"."yield"` | `()` | Yield to the scheduler (switches to the engine fiber stack) |
| `"env"."sleep_ms"` | `(param i32)` | Yield for at least N milliseconds |
| `"env"."uptime_ms"` | `() → i32` | Milliseconds since TSC calibration (sub-ms accurate) |
| `"env"."wasm_opcount"` | `() → i64` | Total WASM opcodes dispatched since boot |
| `"env"."jit_oob_count"` | `() → i64` | JIT out-of-bounds trap fires since the last module spawn |
| `"env"."jit_ci_count"` | `() → i64` | Total `call_indirect` dispatches |
| `"env"."jit_ci_no_jit_count"` | `() → i64` | `call_indirect` dispatches whose callee was not JIT-compiled |
| `"env"."jit_miss_count"` | `() → i64` | Interpreter entries for functions expected to be JIT-compiled since the last spawn (target: 0) |
| `"env"."func_call_count"` | `() → i64` | Total WASM `call` dispatches handled by the interpreter (JIT→JIT calls are not counted) |
| `"env"."exit"` | `(param i32)` | Terminate the module cleanly (exit code consumed, not reported) |
| `"env"."read_char"` | `() → i32` | Non-blocking: raw PS/2 scancode of a pressed key, or 0 if no key is pending |
| `"env"."read_line"` | `(param i32 i32) → i32` | Blocking line read into memory (ptr, cap); echoes input; returns byte count or -1 if out of bounds |
| `"env"."args_get"` | `(param i32 i32) → i32` | Copy the module's NUL-terminated argument string into memory (ptr, cap); returns its byte length (nothing is copied if the buffer is too small or out of bounds) |
| `"env"."fs_read"` | `(param i32 i32 i32 i32) → i32` | Read file into memory (name_ptr, name_len, buf_ptr, buf_cap); returns byte count or -1 |
| `"env"."fs_write"` | `(param i32 i32 i32 i32) → i32` | Write bytes from memory to a file (name_ptr, name_len, buf_ptr, buf_len); returns 0 or -1 |
| `"env"."fs_size"` | `(param i32 i32) → i32` | Return file size in bytes (name_ptr, name_len), or -1 if not found |
| `"env"."fb_set_pixel"` | `(param i32 i32 i32)` | Write one pixel to the framebuffer (x, y, rgb as 0x00RRGGBB); negative coordinates ignored |
| `"env"."fb_present"` | `()` | No-op |
| `"env"."fb_blit"` | `(param i32 i32 i32)` | Blit a packed 0x00RRGGBB pixel buffer from WASM linear memory to the framebuffer (ptr, width, height); blits extending past linear memory are silently ignored |
| `"env"."fb_blit_us"` | `() → i64` | Cumulative microseconds spent inside framebuffer blits (TSC-measured; take deltas for µs/frame) |
| `"env"."fb_blit_calls"` | `() → i64` | Number of `fb_blit` calls since boot |
| `"env"."mouse_state"` | `() → i64` | Packed PS/2 cursor state: bits 0–15 x, 16–31 y, 32–34 button mask (WM epic) |
| `"env"."fb_rect"` | `(param i32 i32 i32 i32 i32)` | Clipped solid rectangle fill (x, y, w, h, rgb) — WM framebuffer fast path |
| `"env"."fb_text"` | `(param i32 i32 i32 i32 i32 i32 i32)` | Draw 8×8-font text from linear memory (x, y, ptr, len, fg, bg, scale) |
| `"env"."fb_dims"` | `() → i64` | Framebuffer dimensions packed into one i64 (width high, height low) |
| `"env"."fb_pixel"` | `(param i32 i32) → i32` | Read back one pixel as 0x00RRGGBB (golden-pixel selftests) |
| `"env"."gui_acquire"` | `() → i32` | Acquire exclusive screen ownership (GUI mode); 0 on success |
| `"env"."gui_release"` | `() → i32` | Release exclusive screen ownership; auto-called on task destroy |

**Network host functions (registered under `"net"`):**

| Import | Signature | Description |
|---|---|---|
| `"net"."listen"` | `(param i32) → i32` | TCP listen on port; returns listen-socket handle or -1 |
| `"net"."connect"` | `(param i32 i32) → i32` | TCP active connect (ip_u32_le, port); returns handle or -1 |
| `"net"."accept"` | `(param i32) → i32` | Accept pending connection (non-blocking); returns conn handle or -1 if none ready |
| `"net"."recv"` | `(param i32 i32 i32) → i32` | Receive into memory (handle, ptr, cap); returns byte count, or -1 if no data is pending or on error |
| `"net"."send"` | `(param i32 i32 i32) → i32` | Send from memory (handle, ptr, len); returns bytes sent or -1 |
| `"net"."close"` | `(param i32) → i32` | Close TCP connection; returns 0 on success, -1 on error |
| `"net"."status"` | `(param i32) → i32` | Socket state: 0=closed/invalid, 1=listen, 2=handshaking (SYN sent/recv), 3=established, 4=teardown |
| `"net"."get_ip"` | `() → i32` | Kernel IP as u32 little-endian (0 if DHCP not yet bound) |
| `"net"."set_ip"` | `(param i32) → i32` | Manually set the kernel IP (ip_u32_le); always returns 0 |
| `"net"."udp_bind"` | `(param i32) → i32` | Bind UDP socket to port; returns handle or -1 |
| `"net"."udp_connect"` | `(param i32 i32 i32) → i32` | Set UDP remote (handle, ip_u32_le, port); returns 0 or -1 |
| `"net"."udp_send"` | `(param i32 i32 i32) → i32` | Send UDP datagram (handle, ptr, len); returns bytes sent or -1 |
| `"net"."udp_recv"` | `(param i32 i32 i32) → i32` | Receive UDP datagram (handle, ptr, cap); returns byte count, or 0 if none pending or on error (non-blocking) |
| `"net"."udp_close"` | `(param i32) → i32` | Close UDP socket; always returns 0 |

**IPC host functions (registered under `"ipc"`):**

Inter-task RPC (see § IPC above).  The caller blocks in a kernel mailbox;
the callee polls and responds from its own loop.

| Import | Signature | Description |
|---|---|---|
| `"ipc"."call"` | `(param i32 i32 i32 i32 i32 i32 i32) → i64` | Blocking RPC `(callee_name_ptr, callee_name_len, func_name_ptr, func_name_len, args_ptr, argc, timeout_ms)`; returns the callee's result, or a negative error code (`-1` no task, `-2` self, `-3` timeout, `-4` callee died, `-5` mailbox busy, `-6` bad ptr, `-7` argc, `-8` not exported, `-9` call cycle, `-10` foreground context); `timeout_ms ≤ 0` blocks forever |
| `"ipc"."status"` | `() → i32` | Last `ipc.call` status for this task: 0 = ok, negative = error code (disambiguates a legitimately-negative result) |
| `"ipc"."recv"` | `() → i32` | 1 if a request is pending for this task, 0 if none (peek, non-blocking) |
| `"ipc"."argc"` | `() → i32` | Arg count of the pending request (0 if none) |
| `"ipc"."arg"` | `(param i32) → i32` | Arg `i` of the pending request (0 if out of range) |
| `"ipc"."func_name"` | `(param i32 i32) → i32` | Copy the pending request's function name into memory (dst, cap); returns bytes copied, -1 if none |
| `"ipc"."respond"` | `(param i64) → i32` | Complete the pending request with `result` and unblock the caller; 0 on success, -1 if no request is pending |

**DE-epic host functions (registered under `"env"`):**

Desktop Environment plumbing (Sprints 0–3 — plan in [DE_Agile_plan.md](DE_Agile_plan.md),
work log in [de_work.md](de_work.md)).  Keyed by the **engine pool handle**
returned by `task_spawn`, not a raw task id (the `win_*` fns excepted — those
are keyed by the **surface index** `win_attach` returns).

| Import | Signature | Description |
|---|---|---|
| `"env"."task_spawn"` | `(param i32 i32 i32 i32 i32) → i32` | `(name_ptr, name_len, args_ptr, argc, flags)` — spawn `<name>.wasm` as a new task; returns pool handle ≥ 0, or -1 no file/spawn failed, -2 pool full, -3 bad name, -4 bad argc, -10 foreground context. `flags` bit0 = console capture |
| `"env"."task_kill"` | `(param i32) → i32` | Kill task by pool handle (the `destroy` funnel); 0 on success, -1 invalid/dead |
| `"env"."task_list"` | `(param i32 i32) → i32` | Copy up to `cap` records `(handle, name[32], state, uptime_ms, flags)`; returns count (read-only snapshot) |
| `"env"."task_self"` | `() → i32` | The calling task's own pool handle |
| `"env"."fs_list"` | `(param i32 i32) → i32` | Copy up to `cap` FAT-root entries `(name[32], size, is_dir, flags)`; returns count (flags bit1 = `*.wasm`) |
| `"env"."console_read"` | `(param i32 i32 i32 i32) → i32` | `(handle, dst, cap, clear)` — drain a task's 4 KiB capture ring; returns bytes, -1 invalid handle. Rings survive task death until slot reuse |
| `"env"."input_focus"` | `(param i32) → i32` | Set keyboard-routing target to a pool handle (-1 = shell keeps keys); auto-clears when the focused task dies |
| `"env"."input_push"` | `(param i32 i32 i32 i32) → i32` | `(handle, kind, a, b)` — inject an event; -1 if dead. kind: 1 key, 2 mouse move, 3 mouse button |
| `"env"."input_next"` | `() → i64` | Pop the caller's next event, packed `(kind << 32) \| (a << 16) \| b`; 0 if none (non-blocking) |
| `"env"."task_exit_code"` | `(param i32) → i32` | *(Sprint 2)* Exit status recorded for the task at pool handle: the `env.exit(code)` argument, or a normal return's value, else -1 (trapped / killed / never run). Survives task death until slot reuse |
| `"env"."win_attach"` | `(param i32 i32 i32) → i32` | *(Sprint 3)* `(handle, w, h)` — claim a surface slot (4 reusable × 640×400×4) and mark the task **surface-redirected**: its `fb_blit` copies into the surface instead of the framebuffer. Returns the surface index ≥ 0, or -1 (bad handle, zero/over-max size, pool full). Auto-detaches on task death |
| `"env"."win_blit"` | `(param i32 i32 i32 i32 i32) → i32` | *(Sprint 3)* `(surf, dx, dy, dw, dh)` — nearest-neighbour scale the surface into the framebuffer rect, clipped, one `WRITER` lock. 0 on success, -1 invalid/detached surface |
| `"env"."win_version"` | `(param i32) → i32` | *(Sprint 3)* The surface's update counter, bumped per redirected blit; 0 when out of range |

The registry capacity is `MAX_HOST_FUNCS = 96`; **67** are registered (46 `env` + 14 `net`
+ 7 `ipc` built-ins).  Additional functions can be registered via `engine::register_host`
before any module is spawned.