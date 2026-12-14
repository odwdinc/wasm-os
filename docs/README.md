# docs/

Design documents, agile plans and work logs.  Index:

## Core references

| Doc | Contents |
|---|---|
| `architecture.md` | Full system architecture: boot, runtime, input path, memory layout |
| `wasm-runtime.md` | WASM runtime spec: opcode table, loader, interpreter, host functions |
| `MVP_Agile_plan.md`, `Post_MVP_Agile_plan.md` | The original MVP (sprints 1–4) and post-MVP (A–E) plans |
| `jit_opcode_coverage.md` | JIT opcode coverage list (compiled / rejected / documented divergence) + full-compile counts |
| `Deferred_Work_Index.md` | Index of every deferred-work thread across the epics |

## JIT

| Doc | Contents |
|---|---|
| `JIT_Agile_plan.md` | Sprint F plan: x86-64 codegen for the interpreter |
| `jit_work.md` | JIT work log (Sprint F through E1 fixes) |
| `E1_JIT_Correctness_Agile_plan.md` | E1 epic: trap-loudly, CPU-capability gate, code reclamation, new-findings log |

## Desktop (WM / IPC / DE)

| Doc | Contents |
|---|---|
| `WM_Agile_plan.md`, `wm_work.md` | Window-manager epic plan + work log |
| `IPC_Agile_plan.md`, `ipc_work.md` | Inter-task RPC epic plan + work log |
| `DE_Agile_plan.md`, `de_work.md` | Desktop Environment epic plan + work log |
| `wm-screenshots/`, `de-screenshots/` | WM and DE screenshot captures |

## Input & audio (E2 / E3)

| Doc | Contents |
|---|---|
| `E2_Input_Playability_Agile_plan.md` | E2 epic plan: gamepad API, NES/DOOM/GB input |
| `E3_Audio_Agile_plan.md`, `E3_Audio_work.md` | E3 audio epic plan + work log (SB16, WAV captures) |
| `E3_sb16_voice_bug_handoff.md` | Handoff note for the SB16 voice bug |

## Window & IPC epics (E4 / E7 — done)

| Doc | Contents |
|---|---|
| `E4_Window_Server_SDK_Agile_plan.md`, `E4_Window_server_protocol.md`, `E4_work.md` | Window protocol (app↔WM): the declare plane's host fns, the surface/frames plane, the event plane, protocol spec + work log.  Sprint 3's shared SDK crate was measured and deferred |
| `E7_IPC_Enhancements_Agile_plan.md`, `E7_IPC_work.md` | IPC & mailbox enhancements: FIFO queue, timeout withdrawal, caller identity, cycle guard E2E + work log.  Sprint 4's module caching was measured and dropped |

## Proposed epics (E5 / E6 / E8)

| Doc | Contents |
|---|---|
| `E5_Robustness_Known_Issues_Agile_plan.md` | Open anomalies and unresolved bugs |
| `E6_Desktop_Completeness_Agile_plan.md` | Desktop completeness (cursor theming, …) |
| `E8_WASM_Runtime_Completeness_Agile_plan.md` | WASM spec & runtime completeness |

## Misc

| Doc | Contents |
|---|---|
| `Epic Framebuffer driver performance (vga.rs).md` | Framebuffer performance epic (vga.rs) notes |