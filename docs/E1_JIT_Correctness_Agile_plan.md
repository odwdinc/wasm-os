# Epic E1 — JIT & Runtime Correctness Hardening

> **Status:** **COMPLETE** (2026-12-11). Sprints 1–4 closed the silent-`return 0`
> class, made f32 JIT-compiled and bit-exact against the interpreter, fixed
> `sleep_ms` pacing under `run`, reclaimed the spawn-time heap (criterion 4,
> `38c3e7c`), fixed the DOOM-render shell livelock (finding #7), and landed the
> shadow-mode CI gate + opcode-coverage hygiene (`9941c00`). The completion pass
> added **finding #1** — a CPUID gate so `roundss`/`roundsd`/`popcnt` *reject*
> (trap loudly / fall back to the libm interpreter) instead of faulting `#UD` on
> a CPU without SSE4.1/4.2 — and **item 1.14** — per-slot JIT code regions so the
> code buffer reclaims on task death — and verified success criteria 2 and 6
> under KVM. **All six success criteria are met.**
> Derived from a deferred-work audit, 2026-12-11.
>
> **Corrections to the audit below** (found while implementing Sprint 1, all
> recorded in `AGENTS.md` § *JIT notes*): item 1.5's opcode list is wrong (those
> bytes are float opcodes, not sub-word `i64` load/store); item 1.8's option (b)
> is not "the less invasive fix" — the interpreter fallback it refers to does not
> exist for calls made *from* JIT code; and a guest-crashing `INT_MIN / -1` #DE
> fault was missing entirely. Two further pre-existing bugs surfaced that the
> audit did not list at all: a JIT `#UD` on `i32.popcnt`, and host-call errors
> returning 0 silently (see *New findings* below).

---

## Sprint 1 — DONE (2026-12-11)

**Policy chosen: trap loudly at the call site.** Not the interpreter fallback
(option b) and not all-or-nothing publication — see the correction above for why
(b) is a sprint-sized job rather than a guard fix.

What changed:

| File | Change |
|---|---|
| `kernel/src/wasm/engine.rs` | `jit_trap_unreachable()` → generalized `jit_trap(code, detail) -> !` with `JIT_TRAP_{UNREACHABLE,DIV_BY_ZERO,MEM_OOB,UNCOMPILED}`; new `trap_fiber(err)` for Rust-side callers that already know the error. Both end the fiber with the matching `InterpError` so `task_step` destroys the task and the shell prints `error: …`. |
| `kernel/src/wasm/interp.rs` | New `InterpError::UncompiledFunction`. Removed the stray `i64.div_s(MIN, -1)` trap so the interpreter matches the i32 arms and the JIT. `Yielded`'s doc no longer claims indirect-call failures route through it. |
| `kernel/src/jit/compile.rs` | New `emit_trap()` and `emit_div_rem()`. All 8 divide sites, the OOB guard, `emit_jit_call`'s empty-slot path, and all 4 `jit_call_indirect_dispatch` failure paths now trap. Removed the dead `jit_null_slot_dbg` / `JIT_NULL_SLOT_COUNT` (the trap prints the same line, and the counter could only reach 1 before the fiber died). |

Two latent bugs fixed while in there, neither in the audit:

- **`INT_MIN / -1` raised #DE** — a guest *crash*, not a trap, on `i32.div_s`,
  `i32.rem_s`, `i64.div_s` and `i64.rem_s`. WASM defines these as wrapping, so
  `emit_div_rem` computes them directly.
- **The rel8 branch displacements silently truncated.** The zero-divisor and OOB
  guards used `jcc rel8` + `patch_byte`; the trap block grew past 127 bytes once
  it started calling a stub, which would have turned a forward jump into a
  backward one. Both are rel32 now.

Verified under KVM via the MCP QEMU (`qemu_test_jit_traps`):

| Module | Result |
|---|---|
| `trap.wasm` | `error: unreachable executed` (pre-existing case unregressed) |
| `trap_div.wasm` / `trap_div_i64.wasm` | `error: integer divide by zero` |
| `trap_oob.wasm` / `trap_oob_store.wasm` | `[jit] trap: memory access out of bounds (ea=0x20000)` + `error: memory access out of bounds` |
| `trap_uncompiled.wasm` | `[jit] fn abs=0 REJECTED … op=0xFC` → `[jit] trap: call to uncompiled fn abs=0` → `error: call to a function the JIT rejected (uncompiled slot)` |
| `trap_indirect.wasm` | `table_size=1`, `in_table=true` → `[jit] indirect call: abs=0 not dispatchable` → same `error:` line. Proves `trap_fiber` works from the Rust trampoline, not only from JIT-emitted code. |
| `div_edge.wasm` | all 8 values exact: `-2147483648`, `0`, `-9223372036854775808`, `0`, `3`, `-1`, `1073741824`, `142857142857` |

No regressions: NES golden frame-12 checksum exact (`nz=32272 cks=17e70da5`),
156/156 functions, `ops/frame=0`, 19–20 ms/frame; gb-wasm 249/249 rendering
`POKEMON RED`; `fib 10`→55, `fib 20`→6765; primes/collatz/arith/hello unchanged.
Kernel warning count unchanged (49).

**Not yet runtime-verified:** items 1.9–1.15 are untouched by design (Sprint 3/4).

---

## Sprint 2 — DONE (2026-12-11)

**Scope was narrower than the audit claimed, and wider in one place.** Item 1.6
said "f32/f64 arithmetic never JIT-compiled"; in fact the JIT already had *all*
of f64 (`OP_F64_*`), and the interpreter had complete f32 *and* f64 — it
dispatches on raw byte literals, so grepping it for `OP_F32_*` finds nothing. The
real gap was **f32 only**: `opcode.rs` defined just `OP_F32_CONST`/`LOAD`/`STORE`,
so every f32 comparison, unary op, arithmetic op, conversion and reinterpret fell
to the reject arm. Item 1.7 (`trunc_sat` is a no-op stub) was already wrong and is
untouched here — `emit_trunc_sat` is a complete IEEE-754 implementation.

What landed:

| File | Change |
|---|---|
| `kernel/src/wasm/opcode.rs` | The missing f32 constants (`0x5B`–`0x60`, `0x8B`–`0x98`), `f64.min/max/copysign` (`0xA4`–`0xA6`), `f32.convert_*`/`demote` (`0xB2`–`0xB6`), `f64.promote_f32` (`0xBB`) and the four reinterprets (`0xBC`–`0xBF`). The deferred ones are declared `#[allow(dead_code)]` so the map stays complete without a warning. |
| `kernel/src/jit/compile.rs` | Shared `emit_fcmp` (both widths), XMM scratch helpers, and arms for f32 comparisons/unary/binary, `copysign` at both widths, `f32.convert_i32/i64_{s,u}`, `f32.demote_f64`, `f64.promote_f32`, reinterprets. |
| `kernel/src/wasm/interp.rs` | `f32.reinterpret_i32` now masks to the low 32 bits (was a no-op, leaving sign-extension garbage in the slot); `i32.reinterpret_f32`'s obfuscated byte-fold rewritten to the equivalent. |
| `userland/test/f32.wat` | 46-case fixture; each case an exported function returning i64, plus `main` printing them between sentinels. |
| `wasm-test/tests/common/mod.rs` | The expected-value table, **once**, as plain Rust `f32`/`f64` expressions — not derived from either implementation. |
| `wasm-test/tests/f32_ops.rs` | Interpreter vs the table, host-side. |
| `wasm-test/tests/qemu.rs` | `qemu_test_f32` — JIT vs the same table, in the guest. |
| `wasm-test/src/lib.rs` | `run_wasm` now counts function imports (was hardcoded 0 — see finding #6). |

Two pre-existing bugs fixed on the way, both in the float-comparison path:

- **`f64.ne(NaN, NaN)` returned 0** where WASM and the interpreter say 1. `ne` is
  the negation of `eq`, so unordered must yield 1 — the opposite of `eq`/`lt`/`le`,
  which the old arm masked identically. Now `setne` **OR** `setp`, and both widths
  share `emit_fcmp` so they cannot drift.
- **`f32.reinterpret_i32` left the slot's upper half set** for a sign-extended
  i32 input.

**Deliberately deferred** (they fall to the reject arm and trap loudly, which is
the safe failure mode Sprint 1 bought): `f32/f64.min`/`max` (`0x96`/`0x97`,
`0xA4`/`0xA5`) — NaN semantics where the spec, Intel's `minss`/`maxss` and C99
`fminf`/`fmaxf` can disagree — and `i64.trunc_f32/f64_{s,u}` (`0xAE`–`0xB1`),
where the interpreter traps on NaN/out-of-range and `cvttsi2si` cannot. The
*existing* `i32.trunc_f32/f64_{s,u}` arms share that divergence and were left
alone rather than half-fixed.

**Verified under KVM:** 47/47 functions compiled, zero rejects, all 46 cases
bit-exact against the table — checked twice, once host-side against the
interpreter and once in the guest against the JIT, so "JIT == interpreter" holds
by transitivity. No regressions: NES golden frame-12 checksum exact
(`nz=32272 cks=17e70da5`, `ops/frame=0`, 18–20 ms/frame), gb-wasm 249/249 with
frame checksums identical across boots, `fib 20`→6765, `div_edge` and `trap_div`
unregressed. All 191 host-side tests pass. Kernel warning count unchanged (49).

---

## New findings (not in the audit)

1. **JIT `#UD` on `i32.popcnt` — NOT REPRODUCIBLE on the current kernel
   (re-checked 2026-12-11).** The recorded repro (`main` =
   `(drop (i32.popcnt (i32.const 7)))`) faulted with `vec=6`, rip inside the
   JIT buffer. Three fixtures added as regression proof all run clean under
   the JIT on KVM: `userland/test/popcnt.wat` (prints 3) and `popcnt2.wat`
   (the exact `drop` shape as a called function, an `i32.popcnt` amid locals
   and an add, and the REX.W `i64.popcnt` form; prints 1/11/8). The encodings
   are correct (`F3 0F B8 C0`; REX after the legacy `F3`), so a #UD on a
   correctly-encoded `popcnt` means the **CPU** lacks SSE4.2 — the kernel
   enables SSE via CR4 but never CPUID-checks SSE4.1/4.2. KVM on this host
   has it (the f32 `roundss` arms work); TCG's base CPU does not. Recorded as
   an unchecked CPU-capability assumption, not a JIT bug.
   **Resolved 2026-12-11 (completion pass, *Sprint 5* below):** `check_cpu_features`
   CPUID-probes SSE4.1/4.2 at boot and the `roundss`/`roundsd`/`popcnt` arms
   *reject* (trap loudly on a JIT→JIT call, or fall back to the libm interpreter)
   when the feature is absent, instead of faulting `#UD`. See `AGENTS.md` § JIT notes.
2. **Host-call errors return 0 silently — fixed 2026-12-11.** `emit_host_call_check`
   mapped `JIT_HOST_STATUS == 2` — which covered *both* `InterpError::Exited` and
   any other host error — to "set `JIT_YIELDED`, return 0", so a failing host call
   was indistinguishable from one that returned 0. Both host trampolines
   (`jit_call_host`, and the host path of `jit_call_indirect_dispatch`) now call
   `trap_fiber(e)` for a non-`Exited`/non-`Yielded` error, the Rust-side half of
   Sprint 1's trap stub, so the shell prints the interpreter's own message.
   `Exited` keeps its existing unwind-and-record path untouched. **This is
   defensive hardening, not a live-bug fix:** every `Err` a host fn returns today
   is a `StackUnderflow`/`StackOverflow`, which valid wasm under correct JIT stack
   bookkeeping cannot produce, so no fixture triggers it. Verified unregressed:
   `de_probe` PASS (incl. `exitcode = 3`), `counter` paced, `trap_uncompiled`
   traps, gb 249/249.
3. **`JIT_REJECT_OPS` is never reset between modules — fixed 2026-12-11.** The
   `[jit] reject stats:` line after a later compile used to report *stale*
   counts from earlier ones (observed: NES and gb both reporting `0xFC(2)` left
   over from a trap test). `compile_jit` now zeroes the array in its fresh-
   publish block, so each module's stats line is its own.
4. **Rejected functions are re-compiled on every pass — fixed 2026-12-11.**
   `compile_jit`'s multi-pass loop retried a rejected function on every pass,
   printing its `REJECTED` line once per pass (observed twice for a single
   function) and inflating the reject counters. A rejection is a property of
   the body and the static limits, not of the pass count, so the loop now
   remembers rejects in a local `rejected[]` and skips them. Safe with respect
   to the loop's forward-reference retry: `emit_jit_call` loads the callee
   pointer from `JIT_FN_TABLE` at *runtime*, so a forward caller compiles in
   pass 1 and never fails for that reason.
5. **DOOM no longer runs — RESOLVED 2026-12-11; the bug was in the JIT, not DOOM.**
   DOOM still compiles 448/448 with zero rejects, but on the Sprint-1 kernel the
   task died at startup with
   `[jit] trap: memory access out of bounds (ea=0xffffffff005e1320)`. The lead was
   right: the `ea`'s all-ones high half is inconsistent with every load/store path,
   each of which *claims* to do `and rax, 0xFFFFFFFF` before the guard. It didn't.
   The emitted mask was `48 81 E0 FF FF FF FF` — `AND r/m64, imm32` — and the imm32
   `0xFFFFFFFF` is **sign-extended** to the 64-bit operand size, so it computed
   `and rax, -1`: a no-op. Both encodings were executed on the host against
   `0xFFFFFFFF005E1320` to settle it; the REX.W form returned it unchanged. The 14
   load/store sites now share `emit_zext_addr_rax` (no REX.W: a 32-bit write
   zero-extends RAX). With the mask working DOOM's address was in bounds all along
   (`0x005E1320` = 6.1 MiB into a 26.5 MiB linear memory) and it renders
   `TITLEPIC → CREDIT` again. **DOOM was never out of bounds** — its address slot
   carried a dirty high half that pre-Sprint-1 the guard silently answered with a
   fabricated `0`, i.e. DOOM had been reading zeros for real data. Same class fixed
   alongside: `jit_memory_copy`/`fill` bounds-checked raw 64-bit operands and now
   narrow to `u32`. No `.wat` fixture reproduces it (a dirty high half with a valid
   low 32 bits cannot arise from valid i32 wasm); the guards are the helper's doc
   comment and the render. See `AGENTS.md` § DOOM port.
6. **`wasm-test`'s `run_wasm` ran the wrong function for any module with
   imports.** It hardcoded `Interpreter::new(..., import_count = 0, ...)`, but
   `find_export` returns an *absolute* index and `Interpreter::call` subtracts
   `import_count` — so with one import present, export `c00` (absolute 1) landed
   on body index 1, i.e. `c01`. Found because the f32 fixture reported
   `f32.ne(1.5, 1.5)` as the answer to `f32.eq(1.5, 1.5)`. `run_app` already
   counted imports correctly. **Fixed in Sprint 2.** Any earlier host-side test
   that used a module with imports and passed for the wrong reason should be
   re-checked; `i32_ops.rs` and friends have no imports, so they were unaffected.
7. **Shell livelocks while DOOM renders — RESOLVED 2026-12-11; the preemption
   watchdog could suspend a task holding the VGA spinlock.** Repro:
   `task-run doom.wasm`, let the title render, then type a command: the
   shell's echo stopped mid-line and the guest went silent. Intermittent
   (~half of attempts — a 3-char `mem` and a 24-char command sometimes
   slipped through), and the identical sequence killed `nes.wasm` cleanly.
   **Bisected against the Sprint-3 reclamation work and cleared**: it
   reproduces identically on plain HEAD (`597ce11`, arena work stashed) and
   with arena routing disabled, which also rules out the arenas' 4 MiB BSS
   addition as a latent-OOB victim. **Root cause:** the watchdog force-
   switches a task that runs past its 50 ms quantum — and it could fire while
   DOOM's fiber was *inside* `vga::blit_rgb32` holding the `WRITER` spinlock
   (DOOM's attract-mode page-load step is one such long step). The stub
   switches to the engine, but the main loop's next shell echo takes the same
   lock and spin-waits for it — and that spin **blocks the scheduler that
   would have resumed the holder to release the lock**: deadlock by
   construction, every waiter frozen behind a holder that can never run.
   **Fix:** `note_pit_tick` returns early when `vga::writer_held()` — the
   watchdog never suspends a task holding the lock. Lock holds are ~1 ms and
   every frame ends in a yield, so deferring the quantum by a few ticks costs
   nothing and the watchdog still wedges a task that never yields. Verified:
   8+ input bursts and two `task-kill 0`s with DOOM rendering, zero hangs;
   NES golden checksum exact; DOOM renders and kills clean. Two latent bugs
   the hunt exposed are fixed alongside: the **panic handler printed through
   `println!`, i.e. through `WRITER`** — any panic inside a locked section
   re-entered the spinlock and hung silently; it now writes the message to the
   serial port raw first. And the VGA lock sites are named (`lock_or_die`)
   with a holder record and a bounded-spin report, so the next lock surprise
   identifies itself on serial instead of going quiet.

---
> **Consolidates deferred work from:** the JIT epic (`JIT_Agile_plan.md`,
> `jit_work.md`), the gb-wasm / DOOM bring-ups, DE Sprints 0 & 5, and the MVP
> backlog. Source index: [Deferred_Work_Index.md](Deferred_Work_Index.md).

---

## Summary

The JIT's **"silent `return 0`" bug class is only half-fixed.** Sprint-F's
`OP_UNREACHABLE` path was converted to a proper trap (`engine::jit_trap_unreachable`),
but its three siblings were deliberately left with the old shape: the
**zero-divisor guard**, the **out-of-bounds guard**, and **`emit_jit_call`'s
NULL-slot path**. A WASM function that is *rejected* at compile time (for an
unsupported opcode or a capacity limit) leaves an empty `JIT_FN_TABLE` slot, and
any call into that slot — direct or indirect — silently yields `0` instead of
trapping or failing the module.

This is the single most-repeated open defect in the repository. It is flagged in
**five** places, and it is the mechanism behind two real bring-up failures:
gb-wasm diverged because four rejected functions returned bogus values, and DOOM
at `-O0` had 212 of 617 functions rejected into silent-0 slots. The hand-written
test modules and nes-wasm never stress it, which is precisely why it survived.

Until this lands, **every LLVM-compiled userland module is one unsupported opcode
away from silent corruption.** That is why this epic is P0 and why E2/E3/E4 all
sit behind it.

---

## Why P0

- It is a **correctness** defect, not a feature gap: the system can compute wrong
  answers with no error and no log line.
- It is the **enabler** for everything else. The emulators and games (E2, E3) are
  LLVM-compiled Rust/C; a single rejected opcode in any of them is a silent
  divergence.
- The fix is **well-understood** — the `unreachable` trap already establishes the
  pattern; the remaining guards just need the same treatment (or a fail-the-module
  policy).

---

## Deferred items (the backlog)

| # | Item | Source | What's missing | Why it was deferred |
|---|------|--------|----------------|---------------------|
| 1.1 | Zero-divisor JIT guard emits silent `return 0` | `AGENTS.md:135`, `jit_work.md:671` | Division-by-zero should trap like the interpreter, not return 0 | Only `OP_UNREACHABLE` was converted; sibling guards "want the same trap-stub treatment" |
| 1.2 | Out-of-bounds memory JIT guard emits silent `return 0` | `AGENTS.md:135`, `jit_work.md:671` | OOB load/store should trap, not return 0 | Same as 1.1 |
| 1.3 | `emit_jit_call` NULL-slot path returns 0 | `jit_work.md:621`, `JIT_Agile_plan.md:212` | A direct call into an empty slot should trap or interpret-fallback, not yield a bogus 0 | Diagnostic (`jit_null_slot_dbg`) added, but the behavior only verified safe for nes.wasm's 164 slots |
| 1.4 | Indirect calls into a NULL slot are "quieter still" | `jit_work.md:621` | No diagnostic fires at all for indirect calls into a hole | Noted but not instrumented |
| 1.5 | `test.wasm` rejects 9/470 functions | `jit_work.md:652` | Sub-word `i64` load/store ops `0x8B/0x92/0x93/0xBC/0xBD` are not compiled; fn idx=106 trips the NULL-slot path | "Pre-existing, unrelated to capacity" |
| 1.6 | f32/f64 arithmetic never JIT-compiled | `jit_work.md:207`, `JIT_Agile_plan.md:137` | Float ops are rejected; load/store handled only as opaque bit patterns, never as float math (the interpreter *does* support full float) | NES/gb are integer-only; the gap was harmless until DOOM |
| 1.7 | `trunc_sat` is an empty no-op stub | `jit_work.md:215` | `0xFC` sub 0–7 (`i32/i64.trunc_sat_f32/f64_s/u`) compile to `{}` — they do nothing | "Harmless for nes.wasm (no float opcodes)" |
| 1.8 | Module rejection leaves a hole instead of failing | `jit_work.md:675`, `AGENTS.md:135` | A module with any rejected function should either trap on call or refuse to publish — not run with a silent-0 hole | Two candidate fixes named, neither implemented |
| 1.9 | Operand-size hardening left "deliberately" incomplete — **resolved 2026-12-11** | `jit_work.md:455` | `OP_I64_EQZ`, the four `OP_I64_{DIV,REM}_{S,U}` guards, the `JIT_YIELDED` check, and the null-slot check were not converted to 32-bit-safe encodings | **Verified + documented (Sprint 4)**, no code change: the `emit_test32` doc comment now records site-by-site why each remaining plain 64-bit `test` is safe — those operands are genuinely 64-bit (an i64 slot is canonical because every i64-producing op writes the whole slot; a function pointer is 64-bit), so the i32 dirty-high-half hazard cannot arise; every i32 variant goes through `emit_test32`/`emit_icmp32`. The `JIT_YIELDED`/null-slot checks are not value comparisons at all |
| 1.10 | Shadow-mode cross-check skipped for the entry function — **resolved 2026-12-11** | `jit_work.md:526` | The `jit_shadow` dual-run (JIT vs interpreter) is not applied to the entry path | **Done (Sprint 4)** — the entry stays unshadowed by design (hot path; covered end-to-end by nes-wasm's golden checksum), but the callee-side cross-check is now a CI gate: `tools/shadow_check.sh` builds `--features jit_shadow` and fails on any `[jit_shadow] MISMATCH`. The cross-check lives in the interpreter's OP_CALL path and the entry has been JIT-compiled since Sprint 6, so a fully-compiled module never fires it — the gate drives `userland/test/shadow.wat`, whose `main` uses JIT-rejected `f32.min`, forcing the entry to be interpreted so every helper call is dual-run and compared |
| 1.11 | `sleep_ms(100)` returns after ~0–1 ms — **fixed 2026-12-11** | `jit_work.md:211` | Same root cause as 1.12: under `run` the sleep was never waited out. `run.rs` now waits it on the PIT counter and the guest's `debug_assert!`s pass unmodified (`Sleep elapsed: ~101ms`) | Misread as a JIT/timer bug; it is the synchronous run loop ignoring `sleep_ms` |
| 1.12 | Frame pacing inert under synchronous `run` — **fixed 2026-12-11** | `AGENTS.md:137`, `jit_work.md:686` | `commands/run.rs` treated a yield as a no-op and never consulted the pending sleep. It now consumes `take_pending_sleep_ms()` and waits it out (Ctrl+C polled inside), so `run counter.wasm` paces ~1 s instead of ~0 | Chose "honor `Sleeping`" over "document as unpaced", per criterion 5 |
| 1.13 | Bump heap never frees | `de_work.md:742`, `architecture.md:392` | `dealloc` is a no-op; module bytes, wasm linear memory, and task `Vec`s are reclaimed only at guest reboot | **Fixed 2026-12-11 (`38c3e7c`)** — per-slot bounded arenas (8 × 512 KiB BSS); spawn-time allocations carve from the owner slot's arena and `destroy` resets it wholesale; overflow falls through to the global heap. See *Sprint 3* |
| 1.14 | JIT code buffer never rewound — **fixed 2026-12-11** | `de_work.md:692`, `architecture.md:392` | The 8 MiB JIT buffer only grows; already reached 84% in one spawn-heavy session | **Fixed in the completion pass** — `JIT_BUF` grown to 16 MiB and partitioned into 8 × 1 MiB per-slot code regions + an 8 MiB shared tail, mirroring the 1.13 arenas (owner guard, overflow fall-through, reset on death *and* spawn-start). Small-module churn fully reclaims; a module > 1 MiB spills to the monotonic tail (partial reclaim). See *Sprint 5* |
| 1.15 | JIT opcode coverage + regression tests open — **resolved 2026-12-11** | `CONTRIBUTING.md:91`, `:94`, `:251` | The reject list is non-empty and unknown-at-write-time; "teach the JIT one more opcode" is framed as open contributor work; JIT regression tests listed as a starting point | **Done (Sprint 4)** — `docs/jit_opcode_coverage.md` is the committed coverage list (compiled / rejected / compiled-with-a-documented-divergence, with ground-truth full-compile counts); `wasm-test/tests/qemu.rs::qemu_test_jit_coverage` asserts known-good modules compile N/N with zero rejects; `wasm-test/tests/shadow_fixture.rs` checks the shadow fixture's constants host-side against the interpreter |

**Perf footnote (soft):** the NES 16 ms/frame target is "essentially met" at
**17–18 ms under KVM** (`JIT_Agile_plan.md:3`, `README.md:24`) — a 1–2 ms overshoot
the docs never flag. Not a defect, but recorded here so the target is not
silently forgotten.

---

## Proposed scope

### Sprint 1 — Close the silent-0 class (the core fix)
- Convert the **zero-divisor** and **out-of-bounds** JIT guards to the
  `jit_trap_unreachable` pattern (mark the fiber failed, switch back to the
  engine) so they trap with the interpreter's exact semantics.
- Rework **`emit_jit_call`'s NULL-slot path** to trap (or fall back to the
  interpreter for that call) instead of returning 0; add the same diagnostic to
  the **indirect** path so a hole is never silent.
- Decide and implement the **module-rejection policy**: either (a) refuse to
  publish a module when any function is rejected (fail loud at load), or (b) keep
  per-function interpreter fallback but make the fallback *actually run the
  interpreter* rather than return 0. Option (b) matches
  `architecture.md:434` ("the interpreter runs them as a per-function fallback")
  and is the less invasive fix.
- Regression: extend `userland/test/trap.wat` and add modules that divide by
  zero, read out of bounds, and call a rejected function — each must print the
  matching `error: …` line and **not** return 0.

### Sprint 2 — Float JIT coverage
- Implement **f32/f64 arithmetic** in `jit/compile.rs` (the interpreter already
  supports it — `wasm-runtime.md:336`). SSE is already enabled (`enable_sse()`),
  so the hardware path exists.
- Replace the **`trunc_sat` no-op** with real saturating-truncation codegen.
- Verify with a float-heavy module (DOOM's `FixedDiv` is the natural fixture) and
  assert bit-exact agreement with the interpreter via the shadow-mode cross-check.

### Sprint 3 — Runtime stability
- **Memory reclamation:** **DONE 2026-12-11 (`38c3e7c`)** — per-slot bounded
  arenas, not a free list: while an `ArenaOwnerGuard` names a slot, `alloc`
  carves from that slot's fixed 512 KiB BSS arena and `destroy` resets it
  wholesale, so a task's whole spawn span (module parse + interpreter Vecs) is
  reclaimed on death. Overflow falls through to the global bump heap (partial
  reclaim, never a wrong address); only *spawn-time* allocations are routed — a
  running task's allocations stay on the global heap. The obvious alternative, a
  global bump-pointer rewind gated on "was I the last allocator", was prototyped
  and dropped: measured, a task's own completion path allocates ~272 B after
  `spawn` returns, so the equality gate never fires. Verified under KVM: boot
  heap 6995 KiB, two spawn/destroy cycles end at 6998 KiB with the arena at 0
  (each spawn used to cost a permanent ~137 KiB); `mem` gained an arena line.
  The JIT buffer (1.14) still never rewinds — monitored, not fixed.
- **`sleep_ms` timing:** **DONE 2026-12-11.** The root cause was not a JIT or
  timer bug: the synchronous `run` loop never waited out a sleep (see 1.12).
  `run.rs` now consumes the pending duration and waits it on the PIT counter;
  the guest's `debug_assert!`-gated scheduler tests pass unmodified
  (`Sleep elapsed: ~101ms`, sleep variants `25`/`55`/`16`).
- **Pacing under `run`:** **DONE 2026-12-11** — chose "honor `Sleeping`" over
  "document as unpaced". `run` paces; `task-run` remains for interleaving.

### Sprint 4 — Coverage & hygiene  — **DONE 2026-12-11**
- Close the **operand-size hardening** items (1.9) or document why each is safe.
  **Done** — verified site-by-site and documented in the `emit_test32` doc
  comment (`kernel/src/jit/compile.rs`): the remaining plain 64-bit `test`s are
  genuinely 64-bit operands with canonical slots, so the i32 dirty-high-half
  hazard cannot arise; every i32 variant goes through `emit_test32`/`emit_icmp32`.
  No code change. See deferred item 1.9.
- Commit a **JIT opcode-coverage list** (which opcodes are rejected, if any) and
  a **JIT regression test** that asserts a known module compiles N/N with zero
  rejects. **Done** — `docs/jit_opcode_coverage.md` (compiled / rejected /
  compiled-with-a-documented-divergence, plus ground-truth full-compile counts)
  and `wasm-test/tests/qemu.rs::qemu_test_jit_coverage` (pins `n == m` for
  hello/fib/f32/div_edge/counter and the absolute counts for hello/fib).
- Re-enable the **shadow-mode cross-check** in CI (not the hot entry path) as a
  correctness gate. **Done** — `tools/shadow_check.sh` builds the kernel with
  `--features jit_shadow` into `target-shadow/`, boots it headless, drives
  `userland/test/shadow.wat` (whose JIT-rejected `f32.min` entry forces the
  interpreter to dispatch — the only shape that fires the cross-check, since the
  entry has been JIT-compiled since Sprint 6) plus hello/f32 as sanity checks,
  and fails on any `[jit_shadow] MISMATCH` or a missing `SHADOW SELFTEST PASS`.
  `wasm-test/tests/shadow_fixture.rs` checks the fixture's constants host-side
  against the interpreter. TCG is acceptable for this gate (it asserts
  correctness, not timing), so it is the one place a shell-launched QEMU is fine.

### Sprint 5 — Completion: finding #1 + 1.14  — **DONE 2026-12-11**

Two items closed plus criteria 2 and 6 verified, finishing the epic.

**Finding #1 — CPU-capability gate.** `check_cpu_features` (`kernel/src/jit/mod.rs`)
CPUID-probes leaf 1 at boot (`ECX[19]` = SSE4.1, `ECX[20]` = SSE4.2) into
`CPU_SSE41`/`CPU_SSE42` and prints `[jit] cpu: sse4.1=… sse4.2=…`; called from
`kernel_main` right after `enable_sse()`. The JIT's `roundss`/`roundsd`
(f32/f64 ceil/floor/trunc/nearest) and `popcnt` arms now *reject* when the
feature is absent (`reject_no_cpu_feature` → empty `JIT_FN_TABLE` slot → traps
loudly on a JIT→JIT call, or falls back to the libm interpreter when
interpreter-dispatched) instead of faulting `#UD`. The interpreter is unchanged
and stays the oracle (it uses `libm` software float). **Known limitation, not
gated:** `lzcnt`/`tzcnt` (clz/ctz) are the same `#UD` class, but their ABM/BMI
CPUID bit could not be confirmed against the SDM, so they are recorded in
`docs/jit_opcode_coverage.md` rather than gated on a guessed bit.

**Harness fix it forced.** The MCP QEMU ran KVM with no `-cpu` flag, so QEMU
defaulted to a restricted model whose CPUID *under-reports* SSE4.1 even though
KVM executes it on the host — which made the gate falsely reject f32.wasm's
rounding ops (42/47, then trap). `tools/mcp-qemu/server.js` now passes
`-cpu host` under KVM (and `-cpu max` under TCG, matching `shadow_check.sh`), so
the guest's CPUID reflects real capabilities. This is the accurate-CPUID
configuration the gate (and any future CPUID-based logic) needs.

**1.14 — per-slot JIT code regions.** `JIT_BUF` grown 8 MiB → **16 MiB** and
partitioned into 8 × 1 MiB per-slot regions + an 8 MiB shared tail, mirroring
the 1.13 spawn arenas: a `JitRegionGuard` (RAII, keyed on the *local* slot —
not `CURRENT_TASK_SLOT`, which at `compile_jit` is the caller's) names the owner
for the spawn; `jit_alloc` carves from the owner's region and falls through to
the monotonic tail on overflow (never a wrong address); `destroy` resets the
region *after* the instance is dropped. `make_jit_executable` is unchanged
(carving stays within the one static, so the boot-time NX walk still covers
everything). nes (~684 KiB) and wm (~912 KiB) fit a region and reclaim; a module
> 1 MiB (test.wasm ~2.35 MiB, doom ~1.8 MiB) spills to the tail (partial
reclaim). `mem` now reports regions + tail and the reclamation is visible.

**Verified under KVM (MCP QEMU, `-cpu host`):** f32.wasm 47/47 (gate does not
false-fire), popcnt 1/1; `run test.wasm` **470/470** + full suite PASS + clean
exit (criterion 2); NES golden frame-12 exact (`nz=32272 cks=17e70da5`, 156/156,
`ops/frame=0`, ~19 ms/frame); fib/primes/collatz/arith/counter/hello correct;
`DE_PROBE PASS`; WM renders + kill → relaunch with GUI re-acquire; and `mem`
confirms JIT regions back to 0 after f32/popcnt/hello/fib churn and a `de_probe`
spawn/kill cycle (only test.wasm's 1377 KiB tail spill persists). Host-side
`cargo test` unit suite green (104 tests). The 16 MiB buffer boots clean under
`-m 1G`.

**Still deferred (trap loudly, criterion 1):** `f32/f64.min`/`max`
(`0x96`/`0x97`, `0xA4`/`0xA5` — NaN semantics) and `i64.trunc_f32/f64_{s,u}`
(`0xAE`–`0xB1` — `cvttsi2si` cannot trap); `i32.trunc_f*` compiles but returns
the indefinite value on out-of-range rather than trapping. Recorded in
`docs/jit_opcode_coverage.md`.

---

## Success criteria

1. A module that divides by zero, reads/writes out of bounds, or calls a rejected
   function **traps with a printed error** — it never silently returns 0.
2. `test.wasm` either compiles 470/470 (if the 9 sub-word ops are implemented) or
   its rejections trap/fallback correctly — no silent-0 slot is reachable.
   **Met 2026-12-11 (completion pass):** `run test.wasm` compiles **470/470**
   (zero rejects, ~2.35 MiB of code — which spills past a 1 MiB region into the
   tail and still runs), the whole call-indirect / read-modify-write / output /
   scheduler suite PASSes, and it exits cleanly. No silent-0 slot is reachable.
3. f32/f64 arithmetic and `trunc_sat` are JIT-compiled and bit-exact vs the
   interpreter on a float fixture. **Met (Sprint 2):** f32.wasm 47/47, 46 cases
   bit-exact; re-verified under KVM in the completion pass.
4. A spawn-heavy session reclaims memory (heap/JIT usage does not monotonically
   climb to the ceiling); `mem` shows reclamation. **Met 2026-12-11 (`38c3e7c`)**
   for the heap (per-slot spawn arenas), and **Met in the completion pass (1.14)**
   for the JIT buffer: per-slot code regions reclaim on task death. Verified
   under KVM — `run`/`task-run` of f32/popcnt/hello/fib and a `de_probe`
   spawn/kill churn all end with `mem` showing the JIT *regions* back to 0
   (only a one-shot > 1 MiB module's tail spill persists); the old monotonic
   buffer reached 62% on the DE sequence.
5. `sleep_ms(100)` sleeps ~100 ms under both `run` and `task-run`. **Met
   2026-12-11**: `run` measured ~101 ms from the guest's own `test.wasm`
   asserts; `task-run` via the scheduler's `Sleeping` state.
6. Regression sweep green (NES golden checksum, fib/primes/collatz, httpd,
   `qemu_test_de`). **Met 2026-12-11 (completion pass), verified under KVM via
   the MCP QEMU:** NES golden frame-12 exact (`nz=32272 cks=17e70da5`, 156/156,
   `ops/frame=0`, ~19 ms/frame); fib/primes/collatz/arith/counter/hello correct;
   f32 bit-exact; `DE_PROBE PASS` (every DE host fn incl. spawn/kill); WM renders
   and survives kill → relaunch with GUI re-acquire. (`httpd`/`qemu_test_de` are
   the project's KVM-env `qemu.rs` suite; the guest behaviour they assert was
   reproduced through MCP — the suite spawns its own TCG QEMU, which the MCP-only
   rule keeps out of this verification.)

---

## Dependencies & risks

- **Depends on:** nothing — this is the foundation. E2/E3/E4 benefit from it but
  do not block on every sprint here.
- **Risk — operand size is a semantic property, invisible in an x86 dump.** The
  §4g lesson (`JIT_Agile_plan.md:205`): diff a *long-running observable* (a frame
  checksum, a float result) before reading more machine code.
- **Risk — the interpreter fallback must be real.** If Sprint 1 chooses option
  (b), the fallback path must actually execute the interpreted function; verify
  it is not another silent-0 shape.
- **Risk — float bit-exactness.** f32/f64 results must match the interpreter
  exactly; use the shadow-mode cross-check, not eyeballing.

---

## Out of scope (for this epic)

- New WASM *features* beyond closing existing gaps (that is E8).
- Performance tuning beyond the soft 16 ms target (that is E6's desktop-perf and
  a possible future perf epic).
- The desktop/WM repaint budget (E6).