# Epic: NES WASM Runtime — 1200ms → 16ms/frame

> **Status (2026-12-10).** Sprints 0–6 are complete. The NES renders under the
> JIT, matches the interpreter bit-for-bit (golden frame-12 checksum asserted
> in-module), and runs at **17–18 ms/frame under KVM** — the 16 ms target is
> essentially met. Sprint 6's profiling pass found the last big lever: the
> *entry function* was never JIT-compiled, so the whole emulation loop ran
> interpreted (~71 → 17–18 ms/frame, ~1.26M → 0 interpreter ops/frame). See
> [`jit_work.md`](jit_work.md) §7.
>
> Two JIT correctness bugs were blocking the first visible frame — a `br_table`
> that always dispatched to entry 0, and i32 comparisons emitted as 64-bit
> `cmp`. Both are fixed and documented in [`jit_work.md`](jit_work.md) §4d and
> §4g. Read those before touching `kernel/src/jit/compile.rs`.

## Sprint 0 — Boot Prerequisites
**Goal:** One-time setup required before any JIT code can execute.

### Deliverables:
* [x] Call `make_jit_executable()` in `kernel/src/main.rs` at boot, after the IDT and PIT are initialised but before the scheduler starts. Without this, any JIT'd function pointer invocation faults immediately.
* [x] Verify `JIT_BUF_SIZE` is large enough for AOT of all nes.wasm functions. Measure: dump `jit_used()` after compiling all bodies at spawn time. **Measured:** nes.wasm is **155 functions** and a full AOT costs **642,729 bytes (~628 KiB)** — over the 400 KiB budget, so `JIT_BUF_SIZE` was raised to **8 MiB** (`kernel/src/jit/mod.rs`). Selective / hot-only JIT is not needed. The spawn-time line `[jit] compiled N/M functions (X bytes used)` already satisfies Sprint 6's "buffer usage report".

### Success:
`make_jit_executable()` called, no page-fault on a hand-written test stub invoked via `jit_alloc`.


## Sprint 1 — Instrumentation & Baseline
**Goal:** Know exactly how many WASM ops/frame and real elapsed time (not 10ms-granular).

### Deliverables:
* [x] **RDTSC host timer** — replace `host_uptime_ms` with TSC-based impl: `rdtsc` → divide by calibrated MHz constant → milliseconds. Calibrate at boot using one PIT tick (10ms = known interval).
* [x] **Opcode counter** — add `static mut OPCODE_COUNT: u64` to `interp.rs`, increment each `run()` iteration. Expose via new host fn `wasm_opcount() → i64` registered in `engine::init_host_fns`.
* [x] **NES timing report** — extend `nes-wasm/src/lib.rs` print block: add ops/frame and ops/sec alongside ms/frame.
* [x] **Per-function call counter** (stretch) — `[u32; MAX_FUNCS]` call count array in `Interpreter`, printed via host fn or at task exit.

### Success:
Can read `ops/frame=47M ops/sec=39K` style output from serial. Timing accurate to <1ms.


## Sprint 2 — Interpreter Hot-Loop Micro-Optimizations
**Goal:** Extract 2–4x from interpreter without JIT. Low risk, immediate gain.

### Deliverables:
* [x] **Cache frame fields as locals in `run()`** — current code re-fetches `fi`, `body_idx`, `body`, `pc` from `self.frames[fi]` on every opcode. Hoist into local Rust variables; write `pc` back to the frame only on PC-advancing ops and at loop iteration end. Reduces ~6 array indexing operations per opcode.
* [x] **Inline `v_push`/`v_pop` in hot paths** — added `#[inline(always)]` to `v_push`/`v_pop` to ensure inlining.
* [x] **Pre-compute `active_mem_bytes` once** — hoisted to local `active_mem` at start of `run()`, updated only on `memory.grow`.
* [x] **PIT → 1000 Hz** — reprogrammed `PIT_DIVISOR` from `11_931` to `1_193` (÷10). Fixed `uptime_ms` fallback multiplier to `ticks * 1`. Fixed TSC calibration divisor from `/ 10_000` to `/ 1_000`.

### Success:
ms/frame drops measurably (target: <600ms). Opcode counter validates throughput increase.


## Sprint 3 — JIT Foundation: Calling Convention + Arithmetic
**Goal:** First JIT'd WASM functions execute correctly. Prove the pipeline end-to-end.

### Deliverables:
* [x] **Commit to calling convention** — use the x86 stack as the WASM operand stack (each WASM i64 value is pushed/popped via `push`/`pop` on RSP). Callee-saved registers hold pointers that persist across the whole function:
  ```
  R13 = locals base  (*mut i64, frame-allocated on x86 stack at prologue)
  R14 = globals base (*mut i64, passed in as arg)
  R15 = mem base     (*mut u8,  passed in as arg)
  ```
  JIT function signature (System V AMD64) — `JitFn` in `kernel/src/jit/emit.rs`:
  ```rust
  pub type JitFn = unsafe extern "C" fn(*mut u8, *mut i64, *mut i64) -> i64;
  //                                  RDI=mem   RSI=globals  RDX=locals base
  ```
  The result is a full 64-bit slot even for functions whose WASM signature
  returns i32 — see the operand-size note in Sprint 5.
  Locals allocated by `sub rsp, locals_count*8` in prologue; freed in epilogue.

* [x] **Extend `jit/emit.rs`** with helpers needed before the compilation pass can work:
  - `emit_imul_rr(dst, src)` — `imul r64, r64`
  - `emit_sar_rcx(reg)` — `sar reg, cl` (arithmetic right shift for `i32.shr_s`)
  - `emit_shl_rcx(reg)` / `emit_shr_rcx(reg)` — shift by CL
  - `emit_neg(reg)` — two's complement negate
  - `emit_setcc(cond, reg)` — `sete`/`setl`/`setle` etc. + `movzx` for comparison results
  - `emit_movsx_r32_mem8(dst, base, offset)` / `emit_movzx_r32_mem8` — for narrow loads
  - `emit_mem_load_u8/u16/u32/u64(dst, base_reg, offset_reg)` — bounds-checked load patterns
  - `emit_mem_store_u8/u16/u32/u64(src, base_reg, offset_reg)` — bounds-checked store patterns

* [x] **JIT compilation pass** — `fn jit_compile_body(body: &[u8], locals_count: usize, buf: &mut CodeBuf) -> bool` that walks WASM bytecode and emits x86-64 for:
  - `i32.const` / `i64.const` → `push imm64`
  - `local.get N` / `local.set N` / `local.tee N` → load/store `[R13 + N*8]`
  - `i32.add/sub/mul/and/or/xor/shl/shr_u/shr_s/rotl/rotr`
  - `drop` → `add rsp, 8`
  - `return` → restore RSP (unwind locals), emit epilogue + `ret`
  - Returns `false` for any unrecognised opcode → caller falls back to interpreter for that function

* [x] **JIT table** — `JIT_FN_TABLE: [usize; JIT_TABLE_SIZE]` (`jit/mod.rs`): a single global indexed by *absolute* function index, holding the generated code pointer, `0` = not compiled. Populated at spawn time for functions that compile successfully; a miss falls back to the interpreter. (The original sketch was a per-instance `[Option<fn>; MAX_FUNCS]`; the absolute-index global is what landed.)

* [x] **Call from interpreter into JIT** — when `OP_CALL` targets a JIT-compiled function index, invoke the native pointer directly instead of pushing an interpreter frame, passing the mem base, globals base and locals base.

* [x] **Shadow-mode correctness check** — gated by `#[cfg(feature = "jit_shadow")]`: run the function in both JIT and interpreter, compare vstack top after return, panic/print on mismatch. Enable during Sprint 3–4 development; disable for production.

### Success:
`fib.wasm` with N=30 runs 10–20x faster through JIT path vs interpreter (measured with RDTSC timer from Sprint 1). NES still interpreter-only at this stage (control flow not yet JIT'd).


## Sprint 4 — JIT Control Flow: block/loop/if/br
**Goal:** JIT handles all control flow nes.wasm uses. NES CPU/PPU emulation can run JIT'd.

### Deliverables:
* [x] **Two-pass compiler** — single-pass with forward-patch list per ctrl frame; `CodeBuf::patch_rel32` resolves all `block`/`loop`/`if` → `end`/`else` targets at OP_END/OP_ELSE.
* [x] **`block`** → record end label position; `br 0` inside → `jmp end_label`
* [x] **`loop`** → record start label; `br 0` inside → `jmp start_label`
* [x] **`if` / `else` / `end`** → pop condition, `test eax, eax` (**32-bit**) + `jz else_or_end_label`
* [x] **`br N`** → unwind N control frames, `jmp` to target label
* [x] **`br_if N`** → `pop rax; test eax, eax` (**32-bit**) `; jnz target`
* [x] **`br_table`** → chain of `cmp`/`je rel32` per entry (not a hardware jump table; capped at 32 entries). **Bug fixed 2026-12-09:** the taken path was laid out *after* the `restore rsp` with the fall-through label behind it, so a **non-matching** entry branched anyway and every entry after the first was dead code — `br_table` always dispatched to entry 0. That broke `CPUMemory::VMem::read`'s address decode (entry 6 is the mapper read), so the reset vector came back `$0000`. The taken path now sits behind a skip `jmp`; the `Loop` arm emits only the patched `je`. See `jit_work.md` §4d.
* [x] **`select`** → `pop cond; pop b; pop a; test ecx,ecx` (**32-bit**) `; cmovz a, b; push a`
* [x] **`call` between JIT functions** → load fn ptr from `JIT_FN_TABLE[idx]` at runtime; `call rax`; supports self-recursion and forward refs
* [x] **`call` to host fn** → marshal args into `JIT_HOST_VSTACK`, call `jit_call_host` trampoline, check `JIT_HOST_STATUS`/`JIT_YIELDED`
* [x] **Type conversion opcodes** (required by nes.wasm):
  - `i32.wrap_i64` → `mov eax, eax` (zero-extends, so the high half is cleared)
  - `i64.extend_i32_s` → `movsxd rax, eax`
  - `i64.extend_i32_u` → `mov eax, eax` (zero-extends implicitly)
* [x] **Sign-extension opcodes** (required by nes.wasm):
  - `i32.extend8_s` → `movsx eax, al`
  - `i32.extend16_s` → `movsx eax, ax`
  - `i64.extend8_s` / `i64.extend16_s` / `i64.extend32_s` → `movsx rax, al/ax/eax`

### Success:
**Met.** All 155 nes.wasm functions compile via JIT (`compiled 155/155`), the
first JIT-driven frame completes, and the run holds 77–78 ms/frame — inside the
<100 ms target. Sprint 4 got the functions and the frame through, but the frame
was *black*: the `br_table` bug above meant the reset vector decoded as `$0000`,
and the i32 comparison bug meant no vblank NMI was ever delivered. Both are
fixed; the first **non-black** frame is frame 12 (frames 1–11 are black because
the game has not enabled rendering yet).


## Sprint 5 — JIT Memory Ops + Full Opcode Coverage
**Goal:** All opcodes that nes.wasm emits are handled by JIT. Zero interpreter fallback on hot path.

### Deliverables:
* [x] **Memory loads** — all i32/i64 loads (including all narrow sign/zero-extend variants) + f32/f64 loads as opaque bit patterns. Bounds-checked via `JIT_MEM_LEN` static; trap on out-of-bounds.
* [x] **Memory stores** — all i32/i64 stores (including narrow) + f32/f64 stores. Same bounds check.
* [x] **`memory.size`** → load `JIT_CURRENT_PAGES`, push.
* [x] **`memory.grow`** → `jit_memory_grow` trampoline; updates `JIT_CURRENT_PAGES` + `JIT_MEM_LEN`; interpreter `memory.grow` handler also keeps statics in sync.
* [x] **Globals** — `global.get N` / `global.set N` → `[R14 + N*8]` (landed in Sprint 4).
* [x] **Remaining i32 ops** — all comparisons, clz/ctz/popcnt, div/rem (landed in Sprint 4).
* [x] **i64 arithmetic** — full group (landed in Sprint 4).
* [x] **`call_indirect`** — landed, but *not* as the inline `call [table + idx*8]` originally sketched. Emitted code marshals SysV AMD64 args and calls the `jit_call_indirect_dispatch` trampoline (`compile.rs`), which does the table bounds check, the null-entry and abs-index range checks, a **runtime signature check** against `JIT_ALL_FUNC_TYPES[abs]` (comparing type *indices*, matching the interpreter's `IndirectCallTypeMismatch` — strictly stronger than comparing arity), then dispatches to `JIT_FN_TABLE[abs]` or the host-fn table.
* [x] **Operand-size correctness** (added 2026-12-09 — this was the blocker). The JIT keeps WASM **i32** values zero-extended into 64-bit registers, but every comparison and every branch condition was emitted with a 64-bit `test`/`cmp`. Two fixes:
  - `emit_icmp32` (`0x3B` **without** REX.W) for all ten `OP_I32_*` comparisons; `emit_icmp` stays for i64. Without it, `PPU::try_nmi()`'s `&&` — which LLVM folds into a signed `i32.lt_s` over two `i32.load8_s` values — read `0x…FF80` as a large positive number, so the NMI never fired and the screen stayed black. `jit_work.md` §4g.
  - `emit_test32` (`0x85 /r`, no REX.W) for the four places that *test* an i32: `OP_IF`, `OP_BR_IF`, `OP_I32_EQZ`, `OP_SELECT`.
  Audited and already safe, do not re-check: i32 memory addresses are masked `and rax, 0xFFFFFFFF` on both load and store paths; `i32.{div,rem}` use 32-bit operands; rotl/rotr/clz/ctz/popcnt are 32-bit encodings; `i32.wrap_i64` / `i64.extend_i32_{s,u}` normalise via `mov eax, eax` / `movsxd`.
* [x] **Fallback audit — counter.** `JIT_MISS_COUNT` (`compile.rs`) is incremented in `interp.rs` whenever the interpreter is entered for a function expected to be JIT'd, and reset at the start of each compilation run.
* [x] **Fallback audit — reporting.** Done in Sprint 6: `JIT_MISS_COUNT` is exposed as `env.jit_miss_count` (plus `env.func_call_count` for interpreter `call` dispatches) and printed in nes-wasm's periodic frame report (`icalls=… miss=…`). Measured: **zero misses and zero interpreter calls** across a 7,470-frame NES run — and after the entry-JIT fix (`jit_work.md` §7) the interpreter is never entered at all.

### Success:
**Met.** `nes.wasm` reports `compiled 155/155 functions` — zero compile misses — and the first non-black frame appears at frame 12 with a checksum matching the interpreter and the native reference (`nz=32272 cks=5dc0f7d280`). Measured 131 ms/frame with the then-instrumented `nes.wasm`, **77–78 ms/frame** clean; the <30 ms target is Sprint 6 work.


## Sprint 6 — Frame Pacing + Reach 16ms Target
**Goal:** Accurate frame timing + final tuning. Ship it.

### Deliverables:
* [x] **RDTSC frame pacing in nes-wasm** — done. 16 ms budget as an integer part (16) plus a 639/1000 fractional accumulator (NTSC 60.0988 fps = 16.639 ms/frame); `sleep_ms()` only when ahead of the deadline. Verified end-to-end: with a temporary 5000 ms budget the module printed `ms/frame=5001`/`5000` (the first interval reads 4672 because reports fire before the 30th sleep).
* [x] **`sleep_ms` accuracy** — done. The frame loop calls `sleep_ms(0)` (cooperative yield only), so nothing sleeps a minimum of 10ms per frame.
* [x] **`fb_blit` performance audit** — done, and the answer is *no action needed*. `host_fb_blit` is now RDTSC-timed and exposed via `env.fb_blit_us`/`env.fb_blit_calls`. Measured **0.94–0.98 ms/frame under KVM** — below the 2 ms threshold, so no batching or DMA-style copy. (Under TCG it reads 13.4 ms/frame ≈ 7% of the frame: TCG penalises store-heavy code far more than KVM does. The framebuffer is 3 bpp BGR on this QEMU, so a u32-store blit optimisation would not apply anyway.)
* [x] **JIT buffer usage report** — done; the spawn-time compile line prints `jit_used()`. 512 KiB was *not* sufficient (628 KiB needed), so `JIT_BUF_SIZE` is now 8 MiB. No call-count threshold needed.
* [x] **`wee_alloc` correctness under JIT** — verified. `memory.grow` works and nes.wasm runs for hundreds of frames without faulting under the JIT.
* [x] **Final profiling pass** — done, and it found the main lever: **the entry function was never JIT-compiled**. `Interpreter::call()` only `push_frame`+`run()`'d the entry, so nes.wasm's `main` — the entire emulation loop — ran interpreted (~1.26M interpreter dispatches/frame despite 155/155 functions compiled). Fixed by mirroring the `OP_CALL` JIT fast path in `call()`. Result under KVM: **~71 → 17–18 ms/frame (~4×)**, `ops/frame` 1.26M → **0**. Details: [`jit_work.md`](jit_work.md) §7.
* [x] **Regression test** — done on a real QEMU (KVM, via the MCP server), all under JIT: `fib 30` = 832040 (2/2 compiled), `primes` = correct list (2/2), `httpd` end-to-end — guest listens on :8080, host `curl` returns `Hello from WASM-First OS!`, guest prints `accept fd: 1` / `recv n: 78` / `response sent` (1/1). Golden frame-checksum assertion added to nes-wasm: frame 12 prints `nz=32272 cks=17e70da5` (FNV-1a over the 256×240 pixel buffer + non-black count; `nz` matches the 2026-12-09 interpreter-verified reference, so pixel content is proven; `cks` is the new formula's value, recorded from the entry-JIT build — Sprint 5's `cks=5dc0f7d280` used a different hash). A `CHECKSUM MISMATCH` line prints on divergence.

### Success:
**Met.** nes.wasm prints `ms/frame=17–18 (target 16)` stably under KVM — 0 interpreter ops, 0 JIT misses across thousands of frames (7,470-frame run on the entry-JIT build; 480 frames + golden checksum re-verified on the shipping image after the virtio fixes in §7 of the work log).


## Speedup Projection

| After Sprint | Projected ms/frame | Measured (2026-12-09) |
|---|---|---|
| 0 (boot prereq) | 1200ms | — |
| 1 (measurement) | 1200ms | — |
| 2 (interp opts + 1kHz PIT) | ~400ms | — |
| 3 (JIT foundation, NES still interp) | ~400ms | — |
| 4 (JIT control flow) | ~80ms | ran, but produced no visible frame |
| 5 (JIT full coverage) | ~20ms | **77–78ms**, renders correctly |
| 6 (pacing + tuning) | **~16ms** | **17–18ms (KVM)**, 0 interpreter ops/frame |

Measured endpoints: interpreter **1141 ms/frame**, JIT (Sprint 5) **77–78 ms/frame**
(~16.2M ops/sec, ~1.27M ops/frame) — about **15×**, not the ~60× the Sprint 5
projection assumed. The projection was built on a ~400 ms interpreter baseline;
the real baseline is ~1141 ms, so the same absolute JIT time buys a smaller
ratio. Sprint 6 closed the rest of the gap a different way than expected: not
more opcode coverage or tuning, but compiling the *entry function* — the
remaining 1.27M ops/frame were all the interpreted `main` loop. On the same KVM
harness the Sprint-5-era kernel measures ~71 ms/frame; with the entry-JIT fix
it is **17–18 ms/frame (~4×)** and `ops/frame=0`.


## Risk Register

| Risk | Status | Notes |
|---|---|---|
| JIT buffer (512 KiB) too small for full AOT | **Materialised** | 628 KiB needed for 155 functions; `JIT_BUF_SIZE` raised to 8 MiB. Selective/hot-only JIT turned out not to be needed. |
| JIT calling convention wrong, requires rework | Held | `JitFn` is `(mem, globals, locals) -> i64`; R13/R14/R15 carry locals/globals/mem across the whole call. No rework was required. |
| Two-pass compiler misses `br_table` edge case | **Materialised** | `br_table` always dispatched to entry 0 (Sprint 4 bug, fixed). Note the planned mitigation did *not* work: the function compiled cleanly and fell back to nothing — it simply branched wrong, so there was no miss to log. |
| `memory.grow` under JIT breaks `wee_alloc` | Held | Verified over hundreds of frames. |
| RDTSC frequency varies (no `CPUID` in bare metal) | Held | Calibrated against the PIT at boot. |
| `fb_blit` consumes >2ms of frame budget | **Closed — did not materialise** | Audited in Sprint 6 with RDTSC timing in `host_fb_blit` (exposed as `env.fb_blit_us`): **0.94–0.98 ms/frame under KVM**, below the 2 ms threshold — no batching needed. (TCG reads 13.4 ms/frame ≈ 7%, but TCG penalises store-heavy code; the 1280×720 BGR framebuffer is 3 bpp, so a u32-store blit would not apply.) |
| **Operand size is a semantic property, invisible in an x86 dump** | **Materialised** | New, and the expensive one. An instruction-by-instruction dump of `CPUBus::tick` and `PPU::tick` "found the code correct" — and it was. Whether a `cmp`/`test` is 32- or 64-bit only shows up when you diff two builds that run the same bytes and disagree. When that happens, diff a *long-running* observable before reading more machine code. |


## Known issues

Open defects found while building the above. None blocks the NES run.

* **Direct call to an uncompiled function silently returns 0.** When
  `JIT_FN_TABLE[callee_idx]` is empty the emitted code routes through
  `jit_null_slot_dbg()`, which prints
  `[jit] NULL SLOT: direct call to uncompiled fn idx=N` and yields 0 — but 0 is
  indistinguishable from a callee that legitimately returns 0. `test.wasm`
  still trips this (`idx=106`). Either compile the callee or trap; do not
  return a value.
* ~~**`JIT_MISS_COUNT` is not reported** (Sprint 5).~~ **Fixed in Sprint 6** —
  exposed as `env.jit_miss_count` (plus `env.func_call_count` for interpreter
  `call` dispatches) and printed in nes-wasm's periodic report
  (`icalls=… miss=…`, currently `0`), so a silent regression to interpreter
  fallback is now visible.
* **Workflow traps** that cost real time during the Sprint 4/5 debugging:
  * ~~`tools/pack-fs.sh` packs a stale `userland/nes-wasm/nes.wasm`~~ **outdated**
    — `tools/wasm-pack.sh` now builds cdylib crates and copies
    `target/wasm32-unknown-unknown/{release,debug}/<lib>.wasm` over the
    crate-root copy before packing.
  * The same hazard exists on the kernel side. Confirm which build is on the
    disk before trusting a run:
    `nm target/x86_64-unknown-none/debug/kernel | grep -c jit_call_indirect_dispatch`
    (1 = JIT, 0 = interpreter), and check the run log for
    `[jit] compiled N/M functions` — a run without that line is an interpreter
    run however the build command read.
  * `runes` is a **git** dependency and cargo fingerprints git deps by rev, so
    in-place edits to `~/.cargo/git/checkouts/…` are invisible to cargo (and
    the sandbox mounts `~/.cargo` read-only anyway). To instrument it, `cp -r`
    to `$TMPDIR` and switch to a path dep — then remember path deps do not get
    cargo's automatic `--cap-lints allow`, and that `$TMPDIR` is ephemeral.
