# AGENTS.md — WASM-First OS

> Bare-metal Rust kernel, WebAssembly as the system ABI.  Epics complete: JIT (F/E1), input & playability (E2), audio (E3), WM/IPC/DE, window protocol (E4), settings & power (E6), IPC enhancements (E7), folders & terminal (E9).  Current state: **NES** playable at 17–18 ms/frame under KVM (~65× vs interpreter); **Game Boy** renders video + plays APU audio, joypad-wired; **DOOM** 562/562 JIT-compiled and playable (intermittent in-level freeze on the WM-window path — see Known issues); **WM/DE** desktop with windows, task manager, file manager, folders, terminal.
>
> **This file holds rules and orientation only.**  Every epic's plan and work log lives in `docs/` (indexed by `docs/README.md`); host-function details live in `docs/wasm-runtime.md` and the code's doc comments.  Do not re-add epic history here.

## Working rules

- **Test the guest only through the MCP QEMU server** (`tools/mcp-qemu/`, tools `mcp__qemu__*`).  A shell-launched QEMU never sees `/dev/kvm` and silently drops to TCG (~10× slower), which makes every timing / golden-checksum claim meaningless.  `qemu_start` boots the **debug** image only; `qemu_stop` before any other QEMU touches the image files.  MCP also gives persistent breakpoints and PS/2 input injection.  Details: `tools/mcp-qemu/README.md`.
- **Commit directly to `main`** — this repo does not use feature branches.
- **Never inspect state with destructive git** (`git checkout -- .` has destroyed uncommitted work here); use `status`/`diff`.
- **Build:** `cargo build --package kernel`, plus the `runner` crate (regenerates `kernel-bios.img`, leaves `disk.img` alone).  The root `.cargo/config.toml` leaks `build.target` into `runner/` — build it with `--target x86_64-unknown-linux-gnu`.
- **`task-run` vs `run`:** `run <app>` is a synchronous foreground context — `env.task_spawn` and `ipc.call` return **-10** there, and `win_open` returns -3.  Launch the WM with `task-run wm.wasm`, or icon clicks can never spawn anything.  `task-run` also gives full scheduler interleaving between tasks (sleep pacing is inert under `run`).
- **Measure before building a deferred item** — three epic-plan premises were already wrong on contact with the code (E4 "IPC for events", E7 module caching, E4's shared SDK crate).  Measure the claimed win first.

## Capacity & layout constants

Re-check these before touching anything that grows them; each has a story in the work logs:

| Constant | Value | Why it is that size |
|---|---|---|
| `MAX_INSTANCES` | 8 | DE epic; per-slot statics (stacks, rings, queues, mailboxes) are asserted `== MAX_INSTANCES` |
| `TASK_STACK_SIZE` | 2 MiB | A task-context `spawn` peaks ~1.46 MiB (stack-local `Interpreter` + move temporary); at 256 KiB the stack-clash probe zeroed BSS below the fiber |
| `MAX_MEM_PAGES` | 512 (32 MiB/slot) | |
| `MAX_HOST_FUNCS` | 96 | 87 registered: 54 `env` + 14 `net` + 8 `ipc` + 6 `audio` + 5 `sys` |
| `MAX_FN_BYTES` | 1 MiB | Per-function CodeBuf overflow valve — the E6 WM's `main` crossed the old 512 KiB cap and fell back to the interpreter |
| JIT buffer | 16 MiB = 8 × 1 MiB per-slot regions + 8 MiB shared tail | Regions reclaim on task death; tail spills reclaim only partially (a spill buried under a live slot's block stays lost) |
| `MAX_JIT_CTRL` / `MAX_PATCHES` / `br_table` entries | 512 | gb-wasm: `Cpu::decode` nests 495 control frames; a 257-label `br_table` puts 371 forward-branch patches on one block |
| Surface pool | 4 × 640×400×4 (~3.9 MiB BSS) | DOOM blits 640×400; a bump arena cannot reclaim on task death |
| BSS total | ~319 MiB | QEMU needs `-m 1G` (`tools/run-qemu.sh`, MCP server) |

## Known open issues

- **DOOM intermittent in-level freeze** (WM-window path only): on one clean boot DOOM plays inside a window for minutes; on another it freezes at the first in-level frame — doom stops blitting while the WM keeps compositing the stale surface.  Not root-caused (spinning-vs-never-resumed unclassified).  Repro: clean boot → `task-run wm.wasm` → icon-click doom → Enter×4 → hold forward.  `task-run doom.wasm keyboard` works.
- **MCP live input-injection path is unproven**: two attempts fell at the rig, not the mappings — host tests + builds are what the gb/nes/doom input wiring rests on.
- **DOOM needs a WAD on the FAT disk** (`data/doom.wad`, registered v1.9, untracked — a fresh clone must supply one before `tools/pack-fs.sh`).  Its demo lumps are v109 vs the engine's `VERSION = 110`, so vanilla skips every demo.
- **Rejected by design (trap loudly, per the E1 philosophy):** `f32/f64.min/max` and `i64.trunc_f*_{s,u}` (NaN/overflow semantics where spec, CPU and interpreter can disagree).  `lzcnt`/`tzcnt` are *not* CPUID-gated (ABM feature bit unconfirmed) — same #UD class as the gated `popcnt`/`roundss`.
- **There is no JIT→interpreter fallback** for calls from JIT code: a rejected function leaves an empty `JIT_FN_TABLE` slot and `emit_jit_call` traps loudly.  The interpreter's `OP_CALL` fast path only falls back when the *interpreter* is dispatching.  A true fallback (re-entrant `Interpreter::run()` from native code) is its own sprint.
- **The WM only windows tasks it spawns**: `task-run nes.wasm` while the WM runs attaches a surface nobody composites (invisible; desktop intact).  Closing this needs a WM-side design decision (SDK sprint).

## Host functions

Registry: `init_host_fns()` in `kernel/src/wasm/engine.rs` — **87 of 96** slots, grouped under `env` (incl. gamepad, DE/window plumbing), `net`, `ipc`, `audio`, `sys`.  Signature + behaviour tables: [`docs/wasm-runtime.md` § Host functions](docs/wasm-runtime.md); per-function detail in the `host_*` doc comments in `engine.rs`.  An unregistered import fails at instantiation (`ImportNotFound`) before any code runs.

## Testing

- `wasm-test/tests/qemu.rs` — live QEMU sessions: hello/arith/collatz/counter/fib/primes, `httpd` (TCP end-to-end + `curl`), `qemu_test_de` (WM golden selftests, kill → relaunch, GUI-stomp guard), `qemu_test_jit_coverage` (N/N zero-reject pins — a lost function fails here instead of surfacing as behaviour change), `qemu_test_jit_traps`, `qemu_test_f32`, `qemu_test_ipc`.
- `wasm-test/tests/userland.rs` — host-side `run_app` (hello/greet/fib).
- `wasm-test/tests/{console,input,keyboard_routing,shadow_fixture,gb_padmap,audio,sys}.rs` — host-side unit tests that `#[path]`-include the kernel/userland modules under test.
- `userland/test/*.wat` — guest fixtures: `de_probe`, `win_probe`, `stomp` (deliberately unwindowed — keep it that way; it is the stomp-guard subject), `trap`/`trap_div`/`trap_div_i64`/`trap_oob`/`trap_oob_store`/`trap_uncompiled`/`trap_indirect`, `div_edge`, `popcnt`/`popcnt2`, `f32`, `shadow`, `pattern`, `kbdtest`, `gamepad_live`.
- `tools/shadow_check.sh` — the JIT shadow cross-check gate: builds `--features jit_shadow` into `target-shadow/` and drives `userland/test/shadow.wat` (a JIT-rejected entry forces interpreter dispatch, the only shape that fires the cross-check).  The one place a shell-launched QEMU is acceptable (correctness, not timing), and it needs `-cpu max` under TCG because the base model lacks SSE4.1.

## Doc map

| Area | Plan | Log / reference |
|---|---|---|
| JIT (F, E1) | `docs/JIT_Agile_plan.md`, `docs/E1_JIT_Correctness_Agile_plan.md` | `docs/jit_work.md`, `docs/jit_opcode_coverage.md` |
| Input & playability (E2) | `docs/E2_Input_Playability_Agile_plan.md` | — |
| Audio (E3) | `docs/E3_Audio_Agile_plan.md` | `docs/E3_Audio_work.md` |
| Window manager | `docs/WM_Agile_plan.md` | `docs/wm_work.md` |
| IPC (S0–2, E7) | `docs/IPC_Agile_plan.md`, `docs/E7_IPC_Enhancements_Agile_plan.md` | `docs/ipc_work.md`, `docs/E7_IPC_work.md` |
| Desktop Environment | `docs/DE_Agile_plan.md` | `docs/de_work.md` |
| Window protocol (E4) | `docs/E4_Window_Server_SDK_Agile_plan.md` | `docs/E4_Window_server_protocol.md`, `docs/E4_work.md` |
| Settings & power (E6) | `docs/E6_Desktop_Completeness_Agile_plan.md` | `docs/E6_work.md` |
| Folders & terminal (E9) | `docs/E9_Folders_Desktop_Terminal_Agile_plan.md` | `docs/E9_work.md` |
| Robustness (E5) | `docs/E5_Robustness_Known_Issues_Agile_plan.md` | — |

Architecture: `docs/architecture.md` (boot, runtime, full input path).  Runtime spec: `docs/wasm-runtime.md`.  Deferred-work threads: `docs/Deferred_Work_Index.md`.  Full index: `docs/README.md`.