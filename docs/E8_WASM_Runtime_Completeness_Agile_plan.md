# Epic E8 — WASM Spec & Runtime Completeness

> **Status:** Proposed (derived from a deferred-work audit, 2026-12-11).
> **Priority:** **P4 — the long tail.**
> **Consolidates deferred work from:** the MVP backlog, the Post-MVP roadmap, and
> the runtime's documented host-function / loader stubs. Source index:
> [Deferred_Work_Index.md](Deferred_Work_Index.md).

---

## Summary

This is the **long tail of WASM-spec coverage, host-function stubs, and runtime
features** that were deferred, left partial, or stubbed "for now." It is the
grab-bag epic: none of these items is urgent on its own, but together they are the
difference between "runs the modules we've tested" and "runs arbitrary
toolchain-produced modules correctly."

A few themes run through it:

- **Opcode coverage gaps** — the JIT rejects a non-empty set (overlaps E1), and
  bulk memory is partial (`memory.init` only with `count == 0`, `data.drop` a
  no-op).
- **Host-function stubs that fail silent or always-succeed** — `fb_present` is a
  no-op; `set_ip`/`udp_close` always return 0; the loader silently skips unknown
  sections; `register_host` is silently dropped when the registry is full;
  `fb_blit` silently ignores out-of-bounds blits. This is the same
  "fail-silent instead of fail-loud" philosophy E1 addresses on the JIT side.
- **Runtime features deferred at MVP** — true preemptive scheduling (what shipped
  is cooperative + a watchdog), and hardware floating point in the interpreter
  (soft-float only; SSE was enabled just for the JIT's codegen).
- **Test-coverage gaps** — only TCP is exercised end-to-end; UDP, DHCP renewal,
  and TCP teardown are untested.

It is P4 because the project already runs its real workloads (the emulators, the
DE, the IPC demos); this epic is about robustness for *arbitrary* input and
closing the remaining spec holes.

---

## Why P4

- The system **already runs its target workloads**; these are edge-case /
  completeness items.
- Several overlap **E1** (JIT opcode coverage) — doing E1 first shrinks this
  epic.
- Some are **deliberate design** (the research-system framing in `CONTRIBUTING.md`),
  so they should be confirmed as worth doing before being scheduled.

---

## Deferred items (the backlog)

### Spec & opcode coverage
| # | Item | Source | What's missing |
|---|------|--------|----------------|
| 8.1 | JIT opcode-coverage gaps | `CONTRIBUTING.md:91`, `:251` | The reject list is non-empty and unknown-at-write-time; "teach the JIT one more opcode" is open contributor work (overlaps E1 item 1.15) |
| 8.2 | Sub-word `i64` load/store ops | `jit_work.md:652` | `0x8B/0x92/0x93/0xBC/0xBD` are rejected (9/470 in `test.wasm`) |
| 8.3 | Bulk memory partial | `README.md:246`, `wasm-runtime.md:346` | `memory.init` only works with `count == 0`; `data.drop` is a no-op |

### Host-function stubs (fail-silent / always-succeed)
| # | Item | Source | What's missing |
|---|------|--------|----------------|
| 8.4 | `fb_present` is a no-op | `README.md:175`, `wasm-runtime.md:89` | The present/page-flip host fn does nothing |
| 8.5 | `set_ip` / `udp_close` always return 0 | `wasm-runtime.md:106`, `:111` | No real success/failure reporting |
| 8.6 | Loader silently skips unknown sections | `wasm-runtime.md:29` | Custom/unknown section IDs are skipped with no validation |
| 8.7 | `register_host` silently dropped when full | `wasm-runtime.md:58` | No error if the registry is full at registration |
| 8.8 | `fb_blit` silently ignores OOB blits | `wasm-runtime.md:90` | Blits past linear memory are dropped, not trapped |

### Runtime features deferred at MVP
| # | Item | Source | What's missing |
|---|------|--------|----------------|
| 8.9 | True preemptive scheduling | `MVP_Agile_plan.md:317`, `README.md:15` | Deferred at MVP; what shipped is cooperative scheduling + a 50 ms preemption watchdog, not true preemption of WASM execution |
| 8.10 | Hardware floating point in the interpreter | `Post_MVP_Agile_plan.md:56` | The interpreter is soft-float only ("simpler but slower"); SSE was enabled only for the JIT's codegen (`enable_sse()`), not for interpreter FP / context-switch |
| 8.11 | XCR0 / extended state (AVX etc.) | `AGENTS.md:143` | Only legacy SSE (CR4.OSFXSR/OSXMMEXCPT) was enabled; XSAVE/extended-state bitmap is not set up |

### Test coverage & hygiene
| # | Item | Source | What's missing |
|---|------|--------|----------------|
| 8.12 | Networking test coverage | (inferred from absence, `AGENTS.md:122`) | Only TCP is exercised E2E (`httpd`); UDP, DHCP renewal, and TCP teardown states are untested. (License is also `TBD`, `README.md:277`.) |

**Note — already resolved:** `memory.grow` was a `-1` stub in the Post-MVP plan
(`Post_MVP_Agile_plan.md:96`), but it is **now implemented** in the interpreter
(`interp.rs:1492`, grows up to `max_pages`). Not listed as open.

---

## Proposed scope

### Sprint 1 — Fail-loud host fns & loader (the philosophy fix)
Adopt E1's "fail loud instead of fail silent" principle on the host-fn/loader
side:
- `register_host` returns an error (or panics in debug) when the registry is full
  (8.7), instead of silently dropping.
- `fb_blit` traps or returns an error on an out-of-bounds blit (8.8), instead of
  silently dropping.
- `set_ip` / `udp_close` return a real status (8.5).
- Decide `fb_present`'s fate (8.4): implement it (if a present/page-flip model is
  wanted) or remove it from the ABI.
- Loader: decide whether unknown sections should be skipped silently (lenient) or
  reported (8.6); at minimum, count them for a diagnostic.

### Sprint 2 — Spec coverage
- Implement the remaining **bulk-memory** ops properly: `memory.init` with a
  nonzero count, and a real `data.drop` (8.3).
- Implement the **sub-word `i64` load/store** ops the JIT rejects (8.2), so
  `test.wasm` compiles 470/470 (coordinate with E1's module-rejection policy).
- Close the **JIT reject list** (8.1) — commit the list and teach the JIT each
  remaining opcode (this is E1 item 1.15's follow-through).

### Sprint 3 — Runtime features (confirm before scheduling)
- **True preemptive scheduling (8.9):** scope interrupting a running WASM task
  mid-instruction (vs the current yield + watchdog model). Confirm it's worth it
  for a research OS before investing.
- **Hardware FP / XCR0 (8.10, 8.11):** decide whether the interpreter should use
  hardware FP (and whether AVX/extended state is ever needed). The JIT already
  uses SSE; the interpreter's soft-float may be fine. Confirm before building.

### Sprint 4 — Test coverage
- Add E2E tests for **UDP**, **DHCP renewal**, and **TCP teardown** (8.12) — the
  networking stack is hand-rolled and only TCP is proven.
- Choose a **license** (8.12) — currently `TBD`.

---

## Success criteria

1. Host fns and the loader fail loud (error/trap) instead of silently dropping or
   always succeeding, where the silent path is a real gap.
2. Bulk memory (`memory.init` count>0, `data.drop`) and the sub-word `i64` ops
   are implemented; `test.wasm` has no rejected functions.
3. The JIT reject list is empty or documented, with a regression test.
4. UDP / DHCP / TCP-teardown paths have at least one E2E test each.
5. A license is chosen.

---

## Dependencies & risks

- **Overlaps E1 heavily** (JIT opcode coverage, fail-loud philosophy). Doing E1
  first makes this epic smaller and its remaining stubs easier to reason about.
- **Risk — deliberate design.** Several items (soft-float, single-slot-ish host
  registry, lenient loader) are consistent with the "research system, not
  production OS" framing (`CONTRIBUTING.md:11`, `:273`). Confirm each is worth
  doing before scheduling — don't productionize for its own sake.
- **Risk — true preemption (8.9) is large.** Interrupting arbitrary WASM
  execution is a significant scheduler/ABI change; scope it carefully or defer.

---

## Out of scope (for this epic)

- The JIT silent-0 correctness class (E1) — this epic covers the *remaining*
  spec/stub gaps, not the trap-path fixes.
- Desktop/window features (E4/E6), input (E2), audio (E3).