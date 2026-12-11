# Epic E5 — Robustness & Known Issues

> **Status:** Proposed (derived from a deferred-work audit, 2026-12-11).
> **Priority:** **P2 — fix the open anomalies.**
> **Consolidates deferred work from:** WM Sprints 0–3, DE Sprints 0 & 4, and
> `architecture.md`. Source index:
> [Deferred_Work_Index.md](Deferred_Work_Index.md).

---

## Summary

This epic is the collection of **open anomalies and unresolved bugs** the work
logs explicitly left on the table — the ones marked *"observed once, not
reproduced"*, *"worth a look"*, *"not chased"*, or *"left open (non-blocking)"*
and never taken to a root cause. None of these are feature gaps; they are
correctness/robustness threads that were deprioritized during feature work and
never closed.

Some are real and occasionally reproducible (the GUI-mode strand, the mouse
detection timeout); others are dead code or synchronous drivers that work but are
architecturally incomplete. The common theme: **each was documented, then set
aside.** This epic gives them a dedicated pass so the "known open items" lists in
the work logs can be drained.

---

## Why P2

- These are **correctness/robustness** threads, but none is on the critical path
  for a headline feature (unlike E1's silent-0 class or E2's playability).
- Several are **non-deterministic or environmental**, so they resist quick fixes —
  they deserve a focused investigation rather than being scattered across feature
  sprints.
- Draining them lets the work logs' "Known open items (non-blocking)" sections be
  retired honestly.

---

## Deferred items (the backlog)

| # | Item | Source | What's missing | Why it was deferred |
|---|------|--------|----------------|---------------------|
| 5.1 | GUI-mode strand after `task-kill` | `AGENTS.md:105`, `de_work.md:507` | A non-deterministic strand: after killing a running WM, later `wm …` calls return at `gui_acquire` (−1) and print nothing. Root cause unknown; a pre-existing kernel path (`GUI_TASK_SLOT`) | "Observed once, not reproduced"; re-verified non-reproducible across three clean boots; only the *opacity* (silent failure) was fixed, not the cause |
| 5.2 | `[mouse] not detected (no aux device / no ack)` at boot | `de_work.md:148` | The PS/2 mouse aux device is not detected at every boot (though QMP/`mouse`-command injection works) — no clean root cause | "Looks like a QEMU-config / boot-timing quirk … predates a clean answer and is worth a look" |
| 5.3 | Residual i8042 demux race | `WM_Agile_plan.md:579`, `wm_work.md:84` | A stale keyboard byte can be read as a mouse packet start; a mouse byte arriving during `drain_keyboard` can be eaten as a scancode. Bounded + self-healing, not fixed | Accepted as bounded by header validation + per-packet resync |
| 5.4 | QMP `mouse_move repeat=5` mislanding | `wm_work.md:378`, `:444` | A batched `mouse_move` lands as clamped/extra packets (wrong final position); the link to the reentrancy bug is unverified | "Not chased — the injection path is the E2E source of record" |
| 5.5 | Mouse overflow deltas only clamped | `wm_work.md:92` | Header bits 6/7 not interpreted; deltas unconditionally clamped to ±127 (affects saturated −128 values) | "Meaning varies across mouse variants" |
| 5.6 | Scheduler idle `hlt` branch is dead code | `architecture.md:438` | The "no input and no task ran → `hlt`" branch is never reached because `poll_once` always reports input | Noted as "(a branch not currently reached)" |
| 5.7 | `Ramdisk` block device has no boot-path users | `architecture.md:287` | The in-memory Ramdisk device exists but is unused on any boot path (boot uses virtio-blk only) | Deliberate — no ramdisk fallback at boot |
| 5.8 | virtio-blk / virtio-net are synchronous | `architecture.md:288` | No interrupt handlers installed; all I/O is polled/synchronous | Not previously scoped as a limitation |
| 5.9 | Fiber-stack budget re-check | `AGENTS.md:93`, `de_work.md:90` | The 2 MiB task fiber stack has ~0.5 MiB headroom over the ~1.46 MiB spawn peak; critical statics sit *below* `TASK_STACKS[0]`, so an overflow corrupts `HOST_COUNT` first. Must re-check if `MAX_FUNCS`/`JUMP_SLOTS`/`Interpreter` layout grow | Documented as a "watch this" re-check, not a fix |
| 5.10 | `test.wasm` stray artifact on disk | `de_work.md:203` | A stray 935 KB `test.wasm` build artifact packs onto the disk and shows as a desktop icon | "Deliberately not committed [to git] … harmless" |

---

## Proposed scope

### Sprint 1 — Chase the two real anomalies
- **GUI-mode strand (5.1):** build a stress harness that repeatedly
  spawn→kill→relaunch the WM under load to force the strand; if reproduced,
  root-cause it in `GUI_TASK_SLOT` / `engine::destroy` / the `gui_acquire`
  auto-release path. If it stays non-reproducible, at least harden the
  auto-release so a stranded `GUI_TASK_SLOT` is *always* cleared (the Sprint-5
  diagnostic already prints; make it also self-heal).
- **Mouse detection timeout (5.2):** instrument the aux-device enable/ID sequence
  in `drivers/mouse.rs`; determine whether it is a QEMU boot-timing quirk (and if
  so, make detection retry/tolerate it) or a real driver bug.

### Sprint 2 — Input-path hardening
- **Demux race (5.3):** evaluate whether the residual race can be eliminated
  (e.g. drain the 8042 fully under `cli`/`sti` with a tighter sequence) or whether
  the bound is genuinely acceptable; document the conclusion.
- **Overflow deltas (5.5):** decide whether to interpret header bits 6/7 (and
  accumulate overflow) or keep the ±127 clamp; document.
- **QMP repeat mislanding (5.4):** re-test against QEMU's `input-send-event`
  semantics now that the MCP server exists; root-cause or close.

### Sprint 3 — Dead code & synchronous drivers
- **Scheduler `hlt` branch (5.6):** either make `poll_once` able to report "no
  input" (so idle actually halts) or remove the dead branch; document.
- **Ramdisk (5.7):** decide — wire it as a boot fallback (useful when virtio-blk
  is absent) or delete it; it is currently unused surface area.
- **virtio interrupts (5.8):** scope adding interrupt-driven virtio-blk/net (vs
  today's polling). This is a real perf/latency improvement but larger; mark
  optional.

### Sprint 4 — Structural guards & hygiene
- **Fiber-stack budget (5.9):** add a compile-time or boot-time assertion that the
  spawn peak stays under `TASK_STACK_SIZE` with margin; consider moving critical
  statics *above* the fiber stacks so an overflow can't corrupt them.
- **`test.wasm` artifact (5.10):** exclude it from `pack-fs.sh` or clean it, so it
  stops appearing as a desktop icon.

---

## Success criteria

1. The GUI-mode strand is either root-caused and fixed, or hardened to
   self-heal, with a stress test that exercises kill→relaunch.
2. The mouse-detection timeout is explained and either fixed or documented as a
   benign QEMU quirk with a tolerant detection path.
3. The demux race and overflow-delta questions have documented conclusions.
4. Dead code (scheduler `hlt` branch, Ramdisk) is resolved (wired or removed).
5. A guard exists so a fiber-stack overflow can't silently corrupt `HOST_COUNT`.
6. `test.wasm` no longer appears as a desktop icon.

---

## Dependencies & risks

- **Depends on:** nothing blocking. Independent of E1–E4.
- **Risk — non-determinism.** The strand anomaly (5.1) and the mouse timeout
  (5.2) may not reproduce on demand; budget investigation time, and accept
  "hardened + documented" as a valid outcome for the non-reproducible ones.
- **Risk — environment vs code.** Several items (5.2, and the NES frame-timing
  discrepancy noted in `de_work.md:154`) may be QEMU/accelerator artifacts, not
  kernel bugs. Confirm the accelerator (KVM vs TCG) before concluding — the
  sandbox can't see `/dev/kvm`.
- **Risk — virtio interrupts (5.8) is large.** Keep it optional; polling works.

---

## Out of scope (for this epic)

- New features (E2/E3/E4/E6).
- The JIT silent-0 class (E1) — these are driver/scheduler/input issues.
- Performance tuning (E6 / a future perf epic).