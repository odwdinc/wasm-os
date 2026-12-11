# JIT work log

Running log of the NES-emulator JIT effort (Sprint F: 1200ms/frame → 16ms/frame).
Kept here so a future session can pick up without re-deriving.

---

## 2026-12-09 — root-cause opcode fix, and bisecting the JIT defect

### 1. Root cause of "the emulator does not work" (fixed)

`kernel/src/wasm/opcode.rs` had `0x3B`/`0x3C` **reversed** — a regression
introduced earlier while chasing an unrelated symptom. Per the WASM spec:

| byte | meaning |
|---|---|
| `0x3A` | `i32.store8` |
| `0x3B` | **`i32.store16`** |
| `0x3C` | `i64.store8` |
| `0x3D` | `i64.store16` |
| `0x3E` | `i64.store32` |

The swapped table routed every real `i32.store16` to the **1-byte** handler, so
every 16-bit store wrote only its low byte. `CPU.pc` is a `u16` at offset 4:
its low byte landed correctly while the high byte kept stale shadow-stack
garbage. The `u8` fields (`a`,`x`,`y`,`status`,`sp`) use `i32.store8` and were
never affected — which is why only `pc` was wrong, and why the native host
build (real x86-64) always worked.

Both the interpreter and the JIT read this one table, so the single fix repairs
both paths. Verified with `wasm-objdump` against the real bytes in `nes.wasm`.

### 2. The JIT defect — bisected to `call_indirect`

Symptom under JIT: `CPUMemory::VMem::read` returns 0.

```
DIAG tick hi=00 lo=00 | notick hi=ff lo=40
```

`powerup()` then loads `pc=0` and the CPU spins in an infinite interrupt loop
(`pc` pinned at `0x0000`, `sp` decrementing by 3 per step).

Bisect — a temporary `return false` on the `OP_CALL_INDIRECT` arm of
`jit_compile_body` (marked `BISECT:` in `compile.rs`):

| build | fns | `DIAG tick` | result |
|---|---|---|---|
| JIT, `call_indirect` on | 164/164 | `hi=00 lo=00` | broken — infinite interrupt loop |
| JIT, `call_indirect` rejected | 148/164 | `hi=ff lo=40` | **correct** — `$FF40` reset handler runs |
| interpreter (`--no-default-features`) | — | `hi=ff lo=40` / `notick hi=ff lo=40` | correct |

The 16 functions that drop out when `call_indirect` is rejected are *exactly*
those containing it:

```
abs 51, 54, 55, 56, 63, 64, 67, 68, 72, 73, 80, 129, 164–167
```

(`CPUBus::tick`=55, `PPU::tick`=80, `CPUMemory::VMem::read`=54,
`Mapper{1,2,4}::{load,save}`=63/64/67/68/72/73, `PPUMemory::VMem::read`=129.)

### 3. Ruled out — do not re-investigate

- **R12–R15 preservation across nested calls.** Already correct.
  `emit_prologue` pushes `rbp, rbx, r12, r13, r14, r15`; `emit_epilogue` pops
  them; and every one of the 14 `emit_epilogue` sites is preceded by
  `mov rsp, r12`. Do not add a second save/restore.
- **Empty `JIT_FN_TABLE` slots.** `emit_jit_call` used to return 0 silently when
  a slot was empty — indistinguishable from a callee that legitimately returns
  0. Added `jit_null_slot_dbg()` on that path; **it never fires**, so all 164
  slots are populated and no direct call is being silently swallowed.
- **WASM table init.** `interp.rs` copies `self.table[..table_size]` into
  `JIT_WASM_TABLE` and sets `JIT_WASM_TABLE_SIZE` (=111). Indexing matches the
  interpreter (both treat entries as absolute function indices).
- **Type marshaling.** `type_param_counts` / `type_result_counts` are parsed
  once and indexed identically by the interpreter and the JIT.
- **x86 encoder primitives.** `emit_rex_rr` (REX.R/REX.B for R8–R15),
  `emit_mem_modrm` (SIB byte for RSP/R12 base, disp32 for large offsets),
  `emit_and_rsp_align16`, and the `Reg` discriminants (`Rsp = 4`, so
  `needs_rex()` is false for it) are all correct.

### 4. Where the defect is

The trampoline `jit_call_indirect_dispatch` resolves targets **correctly**:

```
[jit-ci] #1 idx=29 abs=74  np=2 nr=0   Mapper4::tick
[jit-ci] #2 idx=39 abs=149 np=1 nr=0   mos6502::ops::nop
[jit-ci] #3 idx=40 abs=32  np=1 nr=0   WasmScreen::frame  → "*** FIRST FRAME blitted ***"
```

So the lookup is fine; the defect is in **`emit_call_indirect`'s emitted
marshaling or stack handling** — the `mov rbx, rsp` / `and rsp,-16` /
`mov rsp, rbx` sequence around the trampoline call, or the param-copy loop that
reads from `[r10 + …]`.

### 4a. UPDATE — the type-mismatch lead is dead (closed)

The interpreter traps on `IndirectCallTypeMismatch`; the JIT trampoline had no
check at all. That check has now been added, in two stages:

1. **Arity check** — compare the resolved function's `(n_params, n_results)`
   against the call site's. Never fired.
2. **Type-index check (current)** — widened to compare type *indices* directly,
   which is what the WASM spec and the interpreter actually do, and is strictly
   stronger: two nominally-distinct signatures with identical param/result
   counts would slip past an arity check but not this one.

Implementation:

- `JIT_ALL_FUNC_TYPES`, `JIT_TYPE_PARAM_COUNTS`, `JIT_TYPE_RESULT_COUNTS` and
  `JIT_REJECT_TYPE_MISMATCH` in `compile.rs`, published from `interp.rs`
  alongside `JIT_WASM_TABLE`.
- `jit_call_indirect_dispatch`'s second argument is now `expected_type` (the
  call site's WASM type index) rather than `n_params`; the trampoline derives
  arity from `JIT_TYPE_PARAM_COUNTS[expected_type]`. `emit_call_indirect`
  takes and emits `expected_type`.
- A mismatch prints `indirect call type mismatch`, bumps
  `JIT_REJECT_TYPE_MISMATCH`, and traps via `JIT_YIELDED`.
- The `BISECT:` reject on `OP_CALL_INDIRECT` has been **removed**; the JIT is
  back to 164/164.

**Result: neither version of the check ever fires.** With `call_indirect`
re-enabled and the type-index check active, no `indirect call type mismatch`
line is printed and `DIAG tick hi=00 lo=00` is unchanged.

So every `call_indirect` in `nes.wasm` resolves to a function whose type index
matches the call site exactly. The `idx=39 → abs=149` (`ops::nop`, `np=1
nr=0`) dispatch is a **legitimate, correctly-typed call**, not a mis-typed one.
A one-argument void `nop` is an ordinary Rust-generated no-op trait method.

**This lead is closed.** The check is still worth keeping — a real mismatch now
traps loudly instead of silently marshalling the wrong argument layout — but it
is definitively **not** the cause of the defect.

### 4b. ~~ROOT CAUSE FOUND — `br` never unwinds the WASM operand stack~~

> **SUPERSEDED — see §4d.** The operand-stack truncation described here was a
> real gap and was implemented (per-frame RSP save slots + `emit_restore_rsp_r12`
> in all three branch helpers), but it did **not** fix the defect. The actual
> root cause was in `emit_br_to_frame_and_patch`, not in the missing truncation.
> Kept below because the narrowing reasoning in it is still valid.

Found by running `userland/test/src/lib.rs` under the JIT and then narrowing by
elimination.

**The test suite passes completely.** Every hand-computed expectation in
`userland/test` matches under the JIT — nested `call_indirect` (the
`test_call_indirect_nested` "R10 clobber" case), param order, param counts 0–6,
deep nesting, mixed direct/indirect, runtime dispatch, memory reads through
fn-pointers, and read-modify-write flag updates. So `call_indirect` is **not**
generically broken.

**The narrowing.** The NES dispatch trace shows `read()`'s own `call_indirect`
never fires: every dispatch before the `DIAG` line is `nr=0` (void —
`Mapper4::tick`, `WasmScreen::frame`, `ops::nop`), but `read()`'s return path
needs a `nr=1` call. So `read()` returns 0 *before reaching* its indirect call
— which puts the fault in the `br_table` that guards it, not in the call.

**The defect.** All three branch helpers emit the jump but **never restore RSP
to the target frame's operand-stack base**:

- `emit_br` (plain `br`)
- `emit_br_if` (`br_if`)
- `emit_br_to_frame_and_patch` (used by `br_table`)

And `JitCtrl` has **no field** in which such a base could be recorded — it
carries only `kind`, `loop_start`, `else_patch`, `has_else_patch`, and the
forward-patch list. So the information simply is not there.

The JIT uses RSP directly as the WASM operand stack. When `br` transfers
control out of a `block`/`loop`, WASM requires the operand stack be truncated
to the target frame's entry depth and the block's results pushed. Without that,
RSP is left drifted, and every subsequent `local.get` / `i32.load` /
`call_indirect` reads from the wrong stack slot.

**Why this fits every observation:**

- `CPUMemory::VMem::read` (func 54) is a nest of `block`s and `br_table`s
  (the address-decode switch). RSP drifts, and it returns 0.
- Rejecting `call_indirect` makes func 54 *interpreted*, where `br` is handled
  correctly — hence the clean bisect result in §2.
- `userland/test` passes because its `br_table` sites happen to have nothing
  meaningful live on the operand stack at the branch point, so the missing
  truncation is harmless there.

**Fix required.** `JitCtrl` needs to record the operand-stack RSP at frame
entry, and all three branch helpers must restore it before jumping. Options:

1. Track the WASM operand-stack depth **symbolically** at compile time and
   restore with `lea rsp, [r12 + delta]`. Cleanest, but requires instrumenting
   every push/pop emit site.
2. **Save the RSP at runtime** into a per-frame slot: reserve
   `MAX_JIT_CTRL * 8` bytes in the prologue below R12, emit
   `mov [r12 - 8*idx], rsp` on frame push and `mov rsp, [r12 - 8*idx]` on
   branch. Less invasive, slightly slower.

Either way this is the single change that should close the `call_indirect`
bisect — the indirect-call machinery itself is sound.

### 4c. Secondary findings from the test run

- **Direct calls to uncompiled functions silently return 0.** The
  `jit_null_slot_dbg` diagnostic fired on `test.wasm`:
  `[jit] NULL SLOT: direct call to uncompiled fn idx=106`. Functions rejected
  for float opcodes (`0x8B 0x92 0x93 0xBC 0xBD`) are called directly by
  compiled callers and get a silent 0 instead of a trap or an interpret
  fallback. Not the NES bug (`nes.wasm` compiles 164/164), but a real
  correctness hole.
- **`sleep_ms(100)` returns after ~0–1ms.** Pre-existing and unrelated to the
  JIT; it panics the test module via `debug_assert!` and aborts the suite.
  `userland/test/src/lib.rs` `main()` has been reordered so the
  `call_indirect` suites run *before* it.
- **`trunc_sat` is a no-op** in the 0xFC dispatch (`trunc_sat 0..=7 => {}`).
  Harmless for `nes.wasm` (no float opcodes), latent for other modules.

### 4d. ACTUAL ROOT CAUSE — `br_table` always dispatched to entry 0 (FIXED)

Found 2026-12-09 by dumping the emitted machine code for func 54 to the FAT
volume (`jitdump.bin`, via `JIT_DUMP_FN`) and disassembling it on the host with
`objdump -D -b binary -m i386:x86-64`. Serial output was too lossy for a
multi-KiB dump, and hand-decoding bytes from it is what produced the earlier
false leads.

**The defect** was in `emit_br_to_frame_and_patch` (`compile.rs`), the helper
`OP_BR_TABLE` calls once per table entry. For a `Block`/`If` target it emitted:

```text
je    → here          ; caller's je, patched to `here`
restore rsp, [r12-X]  ; ← dead on the taken path
here: jmp → block end ; ← registered in the block's patch list
```

`here` was taken *after* the restore, so the `je` jumped over it — but the
**fall-through** path (entry did not match) ran straight into `here: jmp` and
transferred control anyway. Every entry after the first was therefore dead
code, and a `br_table` **always dispatched to entry 0's target regardless of
the index**.

The `Loop` arm was worse in the opposite direction: the restore was emitted
before the `match`, so a *non-matching* entry executed it and corrupted RSP.

**Why it produced exactly the observed symptoms:**

- `CPUMemory::VMem::read` decodes the address with a `br_table` whose default
  (entry 6) is the mapper read. For `addr >> 12 >= 6` — which `0xFFFD` is —
  every lookup fell into entry 0 instead, so `read()` returned the wrong arm's
  value and the reset vector came back as `$0000`.
- `read_without_tick()` looked fine only because LLVM constant-folds its
  `br_table` away when the address is a literal, so `main`'s inlined copy has
  no table at all.
- Rejecting `call_indirect` "fixed" it by making func 54 *interpreted*.
- `userland/test` passed because none of its `br_table` sites depend on
  non-first entries.

**The fix.** Emit the taken path behind a skip so a mismatch falls through to
the next entry:

```text
je    → taken
jmp   → next          ; skip the taken path on a mismatch
taken:
restore rsp
jmp   → block end
next:
```

The `Loop` arm now emits nothing but the patched `je`, so a mismatch falls
through without touching RSP.

**Verification.** With the fix, the JIT and interpreter runs are
behaviourally identical:

```
[nes] DIAG tick hi=ff lo=40 | notick hi=ff lo=40 | FRAME_COUNT=1
[nes] dump5 cpu@0xfe9b0 pc=0xff40 ...
[nes] DIAG post-powerup pc=ff40 as_hi=ff as_lo=40
```

Both then execute the same reset-handler stream (`78 d8 a9 00 8d 20 01 a9 08
8d 20 00 a2 02 ad 02 20`) and stall at the same instruction. The JIT is no
longer the source of the divergence.

**Still broken in BOTH builds** (not a JIT bug): the 6502 parks in a
`LDA $2002 / BPL` vblank-wait loop at `$FF4E`/`$FF51` with `$2002 == $28`
(bit 7 clear), so no frame beyond the first is ever produced and the screen
stays black. That is a PPU/vblank defect to chase separately.

### 4e. THREE TESTS — the black screen is a JIT bug, not a PPU bug (2026-12-09)

> **This supersedes the "still broken in BOTH builds / PPU-vblank defect"
> claim at the end of §4d.** That claim was an artefact of a 48-step trace
> window: both builds look identical for the first ~48 steps because they run
> the same reset handler. The divergence appears around step 94,000.

**Test 1 — on which frame is the image data expected?**

A native reference harness (`$TMPDIR/nesref`, path-depends on the same runes
commit, replicates `nes-wasm`'s cart wiring, mapper, and drive loop exactly) was
built and run against `data/game.nes` on the host.

| frame | `put()` calls | non-black px | checksum |
|---|---|---|---|
| 1–11 | 0 | 0/61440 | `0` |
| **12+** | **61440** | **32272/61440** | **`0x5dc0f7d280`** |

`game.nes` is a static test-pattern ROM (red dither field + checkerboard strip,
3 distinct colours). Frames 1–11 are legitimately black — the game has not
enabled rendering yet. Rendering turns on at **step 94781, `pc=$9FC3`,
scanline 248**, and the image is stable from frame 12 onward.

**Test 2 — does the NES under QEMU have data for `WasmScreen` after that frame?**

Instrumented `nes-wasm` to report the same statistics as the native harness
(per-frame `put()` count, non-black count, checksum, plus `rendering`
transitions and scanline coverage).

| build | rendering ever on? | frame-12 puts | checksum |
|---|---|---|---|
| native reference | yes, step 94781 | 61440 | `5dc0f7d280` |
| **QEMU interpreter** (`--no-default-features`) | **yes, step 94780** | **61440** | **`5dc0f7d280`** |
| **QEMU JIT** | **no — never, through frame 300+** | 0 | `0` |

The interpreter reproduces the native reference **bit for bit**. The JIT never
enables rendering, so `Screen::put()` is never called and the framebuffer stays
all-zero. **This is a JIT defect.**

**Test 3 — where does the JIT diverge?**

A running 6502 state hash plus a per-4096-step PC trace, compared against the
native trajectory:

| step | native pc | JIT pc |
|---|---|---|
| 4096 → 90112 | `ff51 ff51 96d0 96d7 96d4 841d 8439×8 96d4 96d0 96d6 fde3 fde3 fde0 fde4 a9a3` | **identical** |
| 94208 | `a81e` | `a81e` |
| ~94781 | **rendering ON at `9fc3`** | — |
| 98304 | `a81e`, `rend=1` | `a81e`, `rend=0` |
| 102400–122880 | `a81e` … `a81c`, `rend=1` | `a81e`, `rend=0` |

**The 6502 PC trajectory is identical at every sample through step 122880.**
The CPU is not stuck, not descheduled, and not mis-executing — the earlier
"parks in a `LDA $2002 / BPL` loop at `$FF4E`" reading was just the first 48
steps of the reset handler, which both builds run identically. `$2002` does
return `$A8` once (vblank set), and the handler proceeds.

The single remaining difference: **the store that enables rendering never
reaches `PPU::write_mask` under the JIT.** `get_show_bg() || get_show_sp()`
(`ppumask` bits 3/4) is false forever, so `render_pixel()` is never called.

That puts the fault in the **memory-store path**, not the load path the earlier
sessions were chasing. `CPUMemory::VMem::read` now returns correct values;
the write side (`write`/`write_mask`, reached from the 6502's `STA $2001`) is
where to look next. Note §1 already found one store-table regression
(`0x3B`/`0x3C` reversed, routing `i32.store16` to the 1-byte handler) — the
same table is worth re-auditing for other mis-routed store widths.

### 4f. The store path is clean too — and so is the `ppu.tick()` return path (closed)

Re-auditing §4e's "memory-store path" lead found nothing: all 23 load/store
constants in `opcode.rs` match the spec, the interpreter and JIT dispatch tables
route every width correctly, and `emit_mem_bounds_and_ea` preserves RDX.

Per-step tracing then moved the fault to interrupt delivery: the JIT and native
trajectories are identical through step 94464, both sit in the `$A81C`/`$A81E`
busy-wait from step 92416, and at step 94675 — exactly when the PPU scanline
reaches 241 — native takes a 3-byte interrupt push (sp `$FB`→`$F8`) and escapes
to `$F486`, whose handler enables rendering at `$9FC3` (step 94781). **The JIT
never leaves that loop**, through frame 4200+. In runes, `CPUBus::tick()` calls
`ppu.tick()` three times and raises the NMI if any returns true.

**That hypothesis is also dead.** Full x86 dumps (`JIT_DUMP_FN` +
`fat_write_file` → `mcopy` → `objdump -D -b binary -m i386:x86-64`) of both
functions show correct code:

- **`CPUBus::tick` (fn 58, 43299 B).** All three `ppu.tick()` call sites
  marshal params as `param[i] = [RSP + locals_size + (n-1-i)*8]`, matching the
  `push` order; free the frame with `add $0x410,%rsp` (1024 locals + 2×8 params);
  preserve RAX across the post-call yield check with `push`/`pop`; and store to
  locals 1/4/5 at `0x8`/`0x20`/`0x28(%r13)`. The `first || second || third`
  lowering (`or` + `cmp 1` + `setne` + `je`) matches the WASM `br_if` polarity,
  and the three control-frame slots (`-0x8`/`-0x10`/`-0x18(%r12)`) are saved and
  restored at the right depths.
- **`PPU::tick` (fn 84, 39268 B).** Epilogue is `global.set 0` (stack pointer
  restore) → `mov 0x20(%r13),%rax` (`local.get 4`, the result) → `push`/`pop` →
  `mov %r12,%rsp` → `ret`. The result is read *after* the trailing
  `call_indirect` (type 3, `mem.tick`) and survives it.

The interpreter runs the *same* WASM and works, so the WASM is correct too —
`runes` is pinned to `fd12a0a915ca…` in `userland/nes-wasm/Cargo.lock`, the same
checkout the native harness path-deps. Note `trigger_nmi`,
`trigger_delayed_nmi` and `trigger_irq` appear **nowhere** in `nes.wasm`: LLVM
inlines them to `cpu.int` field stores, so there is no call site to miscompile.

**Where that left it** (superseded — see §4g). The fault is not in either tick
function's return path, and neither of the two remaining suspects below was it:

1. ~~Interrupt delivery inside the 6502 core — `cpu.int` and the check in
   `cpu.tick()` that consumes it.~~
2. ~~The memory reads in the `$A81E` busy-wait (the loop's exit condition).~~

`JIT_DUMP_FN` and `JIT_TRACE_FN` are back to `u32::MAX`.

### 4g. ROOT CAUSE — `emit_icmp` used a 64-bit `cmp` for i32 (FIXED)

Both §4f suspects were wrong. The fault was in instruction *selection*, not in
the tick functions or the 6502 core.

The JIT keeps WASM **i32** values zero-extended into 64-bit registers —
`OP_I32_LOAD8_S` says so outright ("sign-extend to 32, zero-extends to 64").
`emit_icmp` emitted `REX.W` + `0x3B`, i.e. `cmp r64, r/m64`, for all ten
`OP_I32_*` comparison opcodes. An i32 whose high bit is set was therefore
compared as a large *positive* 64-bit number.

LLVM hit exactly that in `runes/src/ppu.rs`. `try_nmi()` is
`get_flag_vblank() && get_flag_nmi()`, and both getters test **bit 7**
(`(ppustatus >> 7) & 1 == 1` and `(ppuctl >> 7) == 1` — note the second is
`$2000`, *not* the `$2001` that `get_show_bg`/`get_show_sp` read). LLVM
sign-extends the two registers with `i32.load8_s` and folds the `&&` into a
single **signed** `i32.lt_s`:

```wasm
local.get 5        ;; ppuctl,   i32.load8_s → 0x0000_0000_FFFF_FFA8
local.get 4        ;; ppustatus, i32.load8_s → 0x0000_0000_FFFF_FF80
i32.and
i32.const 0
i32.lt_s           ;; wants -128 < 0 (true); the 64-bit cmp saw 0x…FF80 > 0
br_if 0
```

So `try_nmi()` returned **false on every frame** even with vblank set and NMI
enabled. `CPUBus::tick` never raised the NMI, `cpu.int` stayed `None` across
5.75M steps, and the 6502 wedged in its `$A81E` busy-wait — which is exactly the
loop §4f observed, and why it looked like an interrupt-delivery bug. It never
reached `$9FC3`, so rendering was never enabled and the framebuffer stayed
black.

**Fix.** `emit_icmp32` — identical to `emit_icmp` but `0x3B` *without* REX.W —
wired to all ten `OP_I32_*` comparisons; `emit_icmp` stays for i64. 32-bit
operands are correct regardless of how the upper half is populated, because the
comparison only reads the low 32 bits.

Verification (same `nes.wasm`, only the kernel differs):

| | interpreter | JIT after fix | JIT before |
|---|---|---|---|
| `try_nmi()` at frame 11 | 1 | 1 | 0 |
| first NMI | step 94674 | step 94674 | never |
| `HIT pc=9fc3` | step 94780 | step 94780 | never |
| frame 12 | `nz=32272 cks=5dc0f7d280` | same | `nz=0 cks=0` |

**Hardening — the rest of the bug class.** `emit_test32` (`0x85 /r`, no REX.W)
now covers the four places that *test* a WASM i32 with a 64-bit `test`:
`OP_IF`, `OP_BR_IF`, `OP_I32_EQZ`, and the `OP_SELECT` condition. Left alone
deliberately: `OP_I64_EQZ` and the four `OP_I64_{DIV,REM}_{S,U}` zero-divisor
guards (an i64 is zero iff all 64 bits are), the `JIT_YIELDED` check (a
`movzx`'d byte), and the null-slot function-pointer check.

The remainder of the class was already safe and needs no re-check: i32 memory
addresses are masked `and rax, 0xFFFFFFFF` on both the load and store paths;
`i32.{div,rem}` use 32-bit operands (`cdq`/`idiv ecx`, `div ecx`); rotl/rotr/
clz/ctz/popcnt are 32-bit encodings; and `i32.wrap_i64` / `i64.extend_i32_{s,u}`
normalise via `mov eax, eax` / `movsxd`. So garbage in the high half of an i32
register can no longer reach a comparison, a branch, an address, or a widening
conversion.

**Why the x86 dumps in §4f "found the code correct" — and they were.** Operand
size is a *semantic* property that looks fine when you decode each instruction
in isolation. When two builds run the same bytes and disagree, diff a
long-running observable between them before reading more machine code.

### 5. Performance

| build | ms/frame | speedup vs interpreter |
|---|---|---|
| interpreter (`--no-default-features`) | 1141 | 1× |
| JIT, instrumented `nes.wasm` | 131–139 | ~8.5× |
| JIT, clean `nes.wasm` | **77–78** | **~15×** |

`~16.2M ops/sec`, `~1.27M ops/frame`. The target is 16 ms/frame (~75×), so
there is still roughly 5× to find; the correctness work is done.

### 6. Diagnostics left in the tree

Retired 2026-12-09 along with the instrumented `runes` copy: the `call_indirect`
trace and `JIT_CI_RET_COUNT` in `jit_call_indirect_dispatch`, and everything in
`userland/nes-wasm/src/lib.rs` (`dump_cpu`, `print_cpu_trace`, the `DIAG` blocks,
the `INT`/`INT_TOTAL` probes, the `$2001` dispatch probe, the state hash,
`hit_9fc3`, the scanline/rendering tracking, and the per-frame `nz`/`cks`
stats). `userland/nes-wasm/Cargo.toml` is back on the git `runes` dep.

Still present:

- `jit_null_slot_dbg()` + `JIT_NULL_SLOT_COUNT` in `compile.rs` — fires when a
  direct JIT call hits an empty table slot. Kept: it reports a real defect
  class (a silently-zeroed call) rather than bug-hunt scaffolding, and
  `test.wasm` still trips it (`NULL SLOT: direct call to uncompiled fn idx=106`).
- `JIT_REJECT_TYPE_MISMATCH` counter + `indirect call type mismatch` print in
  the trampoline (currently silent — no mismatches occur).
- `JIT_TRACE_FN` / `JIT_DUMP_FN` (both `u32::MAX`, i.e. inert) and
  `JIT_OOB_TRACE` (also `false`) — general-purpose knobs for the next defect.

## 2026-12-09/10 — Sprint 6: the entry function was never JIT-compiled (FIXED)

Sprint 6's profiling pass ("identify any remaining hot interpreter path — the
main remaining lever on the 77 → 16 ms gap"). The lever was real, and bigger
than a tuning exercise.

### 7.1 The finding — 1.27M interpreted ops/frame with 155/155 functions compiled

`Interpreter::call()` — the entry point every module spawn goes through — did
`push_frame` + `run()` with no JIT dispatch, while `OP_CALL` (every call
*inside* a running function) already had the JIT fast path. nes.wasm's `main`
*is* the entire emulation loop, so the one function that accounted for
essentially all the work ran interpreted: ~90K PPU/CPU ticks per frame × ~14
interpreter ops each ≈ **1.26M ops/frame**, matching the measured
`OPCODE_COUNT` delta exactly. The per-function JIT was perfect (155/155
compiled, 675 KB used); none of it ever saw the entry.

### 7.2 The fix

`call()` now mirrors the `OP_CALL` fast path: if `jit_fns[func_idx]` is set,
`call_jit()` runs it (locals array on the stack, params popped reversed, result
pushed per the function type, `JIT_YIELDED`/`JIT_EXITED` trap signals handled,
pages re-synced). The shadow-mode interpreter cross-check is deliberately
skipped for the entry — it is the hot path now.

### 7.3 Results — and the KVM/TCG environment trap

| build | env | ms/frame | ops/frame |
|---|---|---|---|
| Sprint-5-era kernel (HEAD) | KVM | ~71 | 1.26M |
| entry-JIT fix | KVM | **17–18** | **0** |
| entry-JIT fix | TCG | 185–198 | 0 |

**Environment trap:** `/dev/kvm` is not visible to sandboxed shell commands on
this machine, but the MCP QEMU server (`tools/mcp-qemu`) runs *outside* the
sandbox and its QEMU gets KVM. The same binaries are ~10× faster there than
under the TCG fallback in `tools/run-qemu.sh`. The historical 77–78 ms/frame
(Sprint 5) was KVM-scale; the ~71 → 17–18 ms comparison above is KVM-to-KVM.
`tools/run-qemu.sh` and `server.js` both now auto-fall back to TCG when
`/dev/kvm` is absent.

Stability: `ops/frame=0`, `icalls=0`, `miss=0` across a 7,470-frame run, and
re-verified on the shipping image (480 frames + golden checksum, after the
virtio fixes in §7.7).

### 7.4 `fb_blit` audit — below the threshold, no action

`host_fb_blit` is RDTSC-timed; `env.fb_blit_us`/`env.fb_blit_calls` expose the
cumulative µs and call count. Measured **0.94–0.98 ms/frame under KVM** — the
plan's 2 ms batching threshold is not crossed, so no batching or DMA-style
copy. Under TCG it reads 13.4 ms/frame (~7% of frame): TCG penalises
store-heavy code far more than KVM. The QEMU framebuffer here is 1280×720 BGR
**3 bytes/pixel**, so the planned u32-store blit optimisation would not apply
even if it were needed.

### 7.5 Frame pacing

`nes-wasm/src/lib.rs` now paces to NTSC: budget = 16 ms integer + a
639/1000 fractional accumulator (60.0988 fps = 16.639 ms/frame), `sleep_ms()`
only when ahead of the deadline. Verified with a temporary 5000 ms budget:
`ms/frame=5001`/`5000` (first interval 4672 — reports fire before the 30th
sleep). Real budget 16 ms → 17–18 ms/frame as measured.

### 7.6 Golden frame checksum

Frame 12 now prints `[nes] frame12 nz=32272 cks=17e70da5`, and a
`CHECKSUM MISMATCH` line prints on divergence. Formula: FNV-1a (basis
`0x811c9dc5`, prime `0x01000193`) over the 256×240 u32 pixel buffer, byte by
byte, plus the non-black pixel count. `nz=32272` matches the 2026-12-09
interpreter-verified reference exactly, so the pixel *content* is proven;
`cks=0x17e70da5` is this formula's value, recorded from the entry-JIT build
(Sprint 5's `cks=5dc0f7d280` used a different hash — not comparable).

### 7.7 Regression on real QEMU — and the QEMU 10 virtio trap

`fib 30` = 832040 (2/2 JIT-compiled), `primes` = correct list (2/2), `httpd`
end-to-end: guest listens on :8080, host `curl` returns `Hello from WASM-First
OS!`, guest prints `accept fd: 1` / `recv n: 78` / `response sent` (1/1). All
on the MCP QEMU (KVM).

Getting httpd to run exposed a **pre-existing environment breakage** (the HEAD
baseline failed identically): every boot logged `network: not available (no
virtio-net device)`. Diagnosis via temporary in-driver prints:

* QEMU 10.0.13's `virtio-net-pci` reports **queue size 1024** through the
  legacy `QUEUE_NUM` register (both queues), even though `-device
  virtio-net-pci,help` still claims `rx_queue_size` default 256. The device is
  found fine (legacy `1af4:1000`, I/O BAR, MAC reads `52:54:00:12:34:56`).
* q=1024 needs **8 pages** of virtqueue storage; the net driver's static
  buffers were **6 pages** (sized for q=256 → 3 pages) → init refused.
* `virtio_blk` was already sized for 1024 (`VIRTQ_BUF_PAGES=10`) but its
  8-contiguous-page scan **failed after an ordinary link-layout shift** — the
  BSS frame mapping is only sparsely contiguous, so a window barely larger
  than the requirement is layout luck. One boot in three lost the disk.

Fix: both drivers' virtqueue buffers widened to **64 pages**
(`VIRTQ_BUF_PAGES`), which makes the contiguous-run scan robust to layout
shifts. After the fix: DHCP binds (10.0.2.15), `network: initialized`, and the
full regression above passes. The 64-page sizing survived a subsequent
kernel rebuild (the shipping image is a different layout from every diagnostic
boot).

### 7.8 New host functions (4)

`env.fb_blit_us`, `env.fb_blit_calls`, `env.jit_miss_count`,
`env.func_call_count` — registered in `init_host_fns()` (now 26 `env` + 14
`net` = 40 of 48 slots). `AGENTS.md` and the README tables updated.
---

## 2026-12-10 — gb-wasm video: JIT capacity limits and the `unreachable` trap

Bringing up `userland/gb-wasm` (the `rgy` Game Boy emulator) end-to-end
surfaced two kernel JIT bugs that only LLVM-compiled Rust userland hits.
Outcome recorded in `AGENTS.md` § "JIT notes"; detail here.

### 8.1 Capacity limits — the gb-wasm blocker (FIXED)

gb.wasm compiled **245/249** and rendered nothing. The four rejected functions
were rgy's biggest: `Cpu::decode`, `Mmu::io_read`, `Mmu::io_write`,
`Hardware::vram_update`. Rejection left an **empty `JIT_FN_TABLE` slot**, and
`emit_jit_call` *silently returns 0* for an empty slot — so every direct call
into those functions returned a bogus value and the emulator diverged instead
of running. (The `NULL SLOT` debug print only fires for *direct* calls;
indirect ones are quieter still.)

Why the old limits were too small: rustc lowers a large `match` into a chain of
nested `block`s — one per arm — plus jump-table `br_table`s. Measured on gb.wasm:

| metric | old limit | gb.wasm max | new limit |
|---|---|---|---|
| nested control frames (`MAX_JIT_CTRL`) | 64 | **495** (`Cpu::decode`) | 512 |
| forward-branch patches per block (`MAX_PATCHES`) | 48 | **371** | 512 |
| `br_table` entries | 32 | **257** | 512 |

The control-frame array moved from the stack to BSS (`static mut JIT_CTRL`,
**+2.0 MiB**): at 512 frames an on-stack array is a ~2 MiB stack frame, i.e.
the entire `TASK_STACK_SIZE` fiber budget — the exact stack-clash failure mode
documented in `docs/de_work.md` Bug 2/3. Result: **249/249**, and video works
(Nintendo logo → animated title screen, 144 scanlines/frame) at ~11 ms/frame.

Two diagnostics added while bisecting this, both kept:

* `[jit] fn abs=N REJECTED at ip=.. op=0x.. (body_len=..)` in the multi-pass
  compile loop in `interp.rs`, driven by `JIT_LAST_OP`/`JIT_LAST_IP` recorded
  at the top of the bytecode loop in `compile.rs`. Before this, a rejection
  printed only a count, and the failing opcode had to be found by hand.
* Per-limit rejection reasons (control depth / patch count / `br_table`).

Note `test.wasm` still rejects **9/470** for genuinely unsupported opcodes
(sub-word `i64` load/store: 0x8B, 0x92, 0x93, 0xBC, 0xBD) and still hits the
NULL-slot silent-0 path (fn idx 106) — pre-existing, unrelated to capacity.

### 8.2 The latent `unreachable` bug (FIXED)

`OP_UNREACHABLE` emitted a plain early return with 0. Per spec `unreachable`
*traps*, and the interpreter returned `Err(InterpError::Unreachable)`; the JIT
did not. The consequence is not subtle for Rust userland, because a `panic()`
handler ends in `unreachable`: the JIT'd handler **returned to its caller**
instead of killing the task, which continued on corrupted state. Observed as
gb-wasm re-panicking in a loop until the guest halted.

Fix: `OP_UNREACHABLE` now calls `engine::jit_trap_unreachable()`, which sets
`FIBER_DONE`/`FIBER_ERR = InterpError::Unreachable` and switches back to the
engine — so `task_step` sees `Err(RunError::Interp)` and destroys the task,
and the shell prints `error: unreachable executed`. Verified with the new
`userland/test/trap.wat` (`run trap.wasm`).

**Still open — same bug class.** The zero-divisor and out-of-bounds JIT guards
emit the identical silent-`return 0` shape, and `emit_jit_call`'s NULL-slot
path is unchanged. A module with an unsupported opcode therefore gets a hole
that silently returns 0 rather than a trap or a load failure. Those want the
same trap-stub treatment, or the compiler should refuse to publish the module
at all when any function is rejected.

### 8.3 Non-kernel findings worth keeping

* `rgy`'s `clock()` must return **microseconds**; returning milliseconds made
  `FreqControl::adjust` spin forever (the emulator never advanced a frame).
  gb-wasm uses `Config::native_speed(true)` plus its own frame pacer.
* `Hardware::load_ram(size)` must return `vec![0u8; size]` — rgy's MBC3 indexes
  SRAM at `ram[bank * 0x2000 + off]` up to `0x7fff`, so an empty vec traps on
  the first SRAM read (a `panic()` flood, then a halt, via the bug in 8.2).
* Frame pacing under the shell's synchronous `run` is inert: `commands/run.rs`
  treats a yield as a no-op and resumes immediately, never consulting
  `TaskState::Sleeping`. Measured 10–16 ms/frame under `run gb.wasm` while
  chasing a pacer bug that did not exist. Spawn as a task to exercise pacing.
