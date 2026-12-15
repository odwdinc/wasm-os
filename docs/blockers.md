# Blockers — re-audit 2026-12-14

> The original list below was written before epics E1 (JIT correctness), E2/E3 (input, audio), E4 (window protocol), E6 (settings/power) and E9 (folders/persistence) landed.  Each claim has been re-verified against the current code; evidence is `file:line`.  Verdicts:
>
> | # | Blocker | Verdict |
> |---|---|---|
> | 1 | No license | **OPEN** — unchanged |
> | 2 | Fail-silent house style | **Mostly resolved** — the worst class (JIT) closed in E1; a narrower stub class remains, tracked by E8 |
> | 3 | Memory model doesn't close | **Partial** — JIT/arena reclamation landed; no-op `dealloc` and guard-less fiber stacks remain |
> | 4 | Cooperative scheduling ceiling | **Mostly stale** — a preemptive watchdog exists; polled virtio + coarse scheduling remain |
> | 5 | Whole disk loads into RAM | **Mostly stale** — FAT lives on virtio-blk and writes persist; an in-RAM mirror + caps remain |
> | 6 | No SDK, ABI unversioned | **Partial** — `GUI_APPS` is gone (apps self-declare windows); versioning/negotiation remain |
>
> Note: this file is untracked in git.

## 1. No license — OPEN

`LICENSE` is still 0 bytes and the README's License section still says "TBD" (`README.md:373-375`).  Nothing has changed here, and it is still the cheapest fix on the list.  If anyone other than yourself is going to build on this, it remains the only *hard* blocker — everything else on this list is engineering, this one is legal.

## 2. Fail-silent is the house style — MOSTLY RESOLVED

Original claim: fb_blit silently drops OOB blits, register_host silently drops when full, the loader skips unknown sections, set_ip/udp_close always return 0, and — the P0 — the JIT's zero-divisor / OOB / NULL-slot paths emit a bogus `return 0` instead of trapping, "the reason DOOM and gb-wasm diverged during bring-up."

**The JIT half is closed.**  E1 (2026-12-11) routed every one of those paths — zero divisor, OOB load/store, NULL JIT slot, the four indirect-dispatch failures, and host fns returning `Err` — through a single trapping stub, `engine::jit_trap` / `trap_fiber` (`kernel/src/wasm/engine.rs:724`), with the interpreter's exact semantics.  A rejected function leaves an empty `JIT_FN_TABLE` slot that traps loudly on call.  That is precisely the class that made DOOM and gb-wasm diverge; it now fails loud by construction, and `qemu_test_jit_traps` + the `userland/test/trap*.wat` fixtures pin it.

**Remaining silent paths, re-verified today:**

- `fb_blit` still drops an out-of-bounds blit with `return Ok(())` (`engine.rs:1299-1302`).  (The GUI-stomp case is no longer silent: an unattached blit while another task owns GUI mode is rejected with a one-shot serial line, `note_unattached_blit`.)
- `register_host` still silently drops when the registry is full (`engine.rs:580-587`) — low stakes now: registration is boot-time only, and the registry is 87/96.
- The loader still silently skips unknown/custom sections and non-function imports (`loader.rs:57,147,226`).
- `set_ip` / `udp_close` still always return 0; `fb_present` is still a no-op.

**Needed:** the E8 epic (Proposed, P4) already tracks exactly this stub sweep plus the opcode long tail.  Not urgent for a demo; for a foundation, convert each remaining path to trap-or-log the way E1 did the JIT's.

## 3. The memory model doesn't close — PARTIAL

Original claims vs. current state:

- **"Bump-heap dealloc is a no-op" — still true** (`memory/allocator.rs:4,64`).  Mitigations landed since: spawn-time allocations route into per-slot 512 KiB arenas that reset wholesale on task death (E1 Sprint 3), `compile_jit`'s 512 KiB scratch moved to BSS, and the `mem` shell command gives a heap/JIT readout that didn't exist before.  A task's *runtime* allocations still walk the monotonic global heap — a long-running session still creeps.
- **"8 MiB JIT buffer never rewound, hit 84%" — stale.**  `JIT_BUF` is now 16 MiB (`jit/mod.rs:89`), partitioned into 8 × 1 MiB per-slot code regions + an 8 MiB shared tail: regions reclaim on task death, and the tail reclaims via `jit_tail_reclaim` on death — partially (a spill buried under a live slot's block stays lost).  The old monotonic-forever behaviour is gone; usage goes *down* on task death.
- **"2 MiB fiber stack, ~0.5 MiB headroom, overflow corrupts HOST_COUNT first" — half stale.**  The stack-clash zeroing incident happened at 256 KiB; the stack is 2 MiB now with a measured spawn peak of ~1.46 MiB (DE Sprint 0).  But **there are still no guard pages**: the structural property is unchanged — the fiber stack sits below critical statics, and a stack-clash probe marches through whatever it passes.  The margin is ~3.5× bigger; the failure mode is identical if exceeded.

**Needed:** guard pages (or at minimum canaries + a budget alarm) on fiber stacks, and a runtime allocation strategy — only if this is going to host long-running or third-party modules.  At demo scale the current mitigations hold.

## 4. Cooperative scheduling is a design ceiling — MOSTLY STALE

**"One misbehaving module that never yields owns the machine" is no longer true.**  The preemption watchdog (`QUANTUM_TICKS = 50`, `engine.rs:109`; `note_pit_tick` at `engine.rs:133`) force-suspends a non-yielding fiber past its quantum — an ISR-performed switch with JIT host-call state frozen — and E1 finding #7 hardened it (never suspend a task holding the VGA `WRITER` lock; that was the DOOM shell-livelock).  Real fiber-level preemption, not just a recovery hammer.

**Still true:**

- virtio-blk and virtio-net are fully polled with no interrupt handlers installed — `virtio_blk.rs:7` says so explicitly; netstack's `poll()` is driven by host-fn calls and the boot-time DHCP spin (`main.rs:220-230`).
- Scheduling is coarse: a 50 ms quantum, no priorities, no I/O-driven wakeups — a task only advances when the shell/task loop resumes it.

**Needed:** IRQ-driven virtio + I/O-driven wakeups.  The E5 plan already calls the synchronous drivers "architecturally incomplete"; this is its scheduling half.  The gap to a real kernel is smaller than the original claim implied, but it is still architectural.

## 5. The whole disk loads into RAM at boot — MOSTLY STALE

The RamDisk backend is commented out with no callers (`fs/fat.rs:9-10,133`).  FAT now mounts from **virtio-blk** `disk.img` (`main.rs:205`, `mount_virtio`), and `write`, shell `:w`, and `fs_write` **persist as they go** (`fs/mod.rs:259-265`); `save_to_fat` flushes the table back to the volume.  This is the G epic's "persistent FS" — the "fatal for anything resembling real storage" claim no longer describes the system.

**The remaining constraints are the real ones:**

- Boot walks the FAT into a static in-RAM mirror: a 64-slot `FILE_TABLE` + 16 MiB `FILE_BUF` arena (`fs/mod.rs` header).  This is structural, not laziness — the WASM engine requires `'static [u8]` slices, so every file the engine can touch must live in a static pool.
- `save_to_fat` is a whole-table rewrite; there is no journaling or atomicity.
- The volume defaults to 32 MiB but is configurable (`tools/pack-fs.sh --disk-size`, anything ≥ 2 MiB accepted).

**Needed:** raise or parameterise the 64-file / 16 MiB caps if a real workload appears.  Otherwise this is now a demo-scale storage story that persists.

## 6. No SDK, and the host ABI is unversioned — PARTIAL

**The tell is dead.**  The original claim — "GUI apps attach through a manual `GUI_APPS` table, so adding one framebuffer app is a kernel source edit" — was fixed by E4 Sprint 4: `GUI_APPS`/`gui_native_size` are **gone** from the WM; apps declare their own window at runtime (`win_present` → `win_open` → surface-attached `fb_blit`) and the WM discovers them via `win_list`.  nes, gb and doom all migrated; a new GUI app needs **zero** WM or kernel edits.  The platform is extensible from outside, just minimally.

**Still true:**

- 87 host functions, all flat `(param i32 ...)`, with hand-packed conventions (stdctl bitmasks, `(kind << 32) | (a << 16) | b` events, the packed i64 RTC word).  **No versioning, no negotiation, no feature discovery** — a grep for abi/negotiat/version hooks finds nothing.
- No SDK crate — deliberately deferred after measurement: the shared surface is a 13-line `declare_window()`, and a crate cannot help C apps (doom).  E4's IPC request plane is deferred, and the event plane (`EV_FOCUS`/`EV_RESIZE`/`EV_CLOSE`) is kernel plumbing with no producer and no reader yet.

**Needed:** ABI versioning and a real SDK only if external developers are a goal.  Per this repo's own lesson (three epic premises failed contact with the code — E4 "IPC for events", E7 module caching, E4's SDK crate), measure before building.

## What's needed — summary, in order

1. **License.**  One commit.  The only hard blocker left.
2. **Run E5** (Proposed, P2) — the open anomalies: DOOM's intermittent in-level freeze (not root-caused; repro in `AGENTS.md`), the unproven MCP input-injection path, the once-observed GUI strand, and the synchronous virtio drivers (blocker 4's remaining half).
3. **Run E8** (Proposed, P4) — the fail-silent stub sweep (blocker 2's list) + the WASM opcode long tail.
4. **Fiber-stack guard pages + a runtime allocation budget** (blocker 3's remainder) — only if hosting long-running or third-party modules.
5. **ABI versioning / SDK** (blocker 6's remainder) — only if external developers are a goal; measure first.
6. **Storage caps** (blocker 5's remainder) — only when a workload outgrows 64 files / 16 MiB.

**Bottom line:** the list that used to read "you cannot legally build on it today, and its bugs present as wrong answers rather than crashes" now reads: the trap-loudly foundation landed (E1), the platform is extensible from outside (E4), and storage persists (G/E9).  What remains is a license, the two untouched Proposed epics that already consolidate most of the engineering tail, and three "only if" items (guard pages, ABI versioning, storage caps) that depend on whether this is meant to host anyone else's code.