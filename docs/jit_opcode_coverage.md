# JIT opcode coverage (E1 Sprint 4, item 1.15)

What `kernel/src/jit/compile.rs` compiles, what it rejects, and how the
boundary is guarded.  A rejected function is not a crash: it leaves an empty
`JIT_FN_TABLE` slot, and since E1 Sprint 1 a call into one **traps loudly**
(`[jit] trap: call to uncompiled function N`) instead of returning 0 — the
silent-hole class that made gb-wasm diverge and DOOM bogus.  But a coverage
module that silently loses functions is still wrong, so
`wasm-test/tests/qemu.rs::qemu_test_jit_coverage` asserts known-good modules
compile `N/N` with zero rejects, and `[jit] reject stats:` (reset per module
since E1 Sprint 2) names any opcode that did reject.

## Compiled

| Class | Opcodes | Notes |
|---|---|---|
| Control | `0x00–0x0E` (`unreachable`..`return`), `br_table` | `unreachable` traps via the engine (`jit_trap_unreachable`) |
| Parametric | `0x1A`..`0x1D` | |
| Reference | `0xD0`..`0xD2` (`ref.null/is_func`..)` | minimal: null funcref handling |
| i32 / i64 arithmetic | `0x6A`–`0x7F`, `0x8C`–`0x9F` | div/rem guarded: zero traps, `MIN / -1` wraps per spec (`emit_div_rem`) |
| i32 / i64 comparisons | `0x45`–`0x5F` | 32-bit-safe encodings for i32 (`emit_test32`/`emit_icmp32`) |
| Bitwise / bitwise-rot | `0x71`–`0x74`, `0x75`–`0x7E` | 32/64-bit encodings; `popcnt` needs SSE4.2 (unchecked CPU capability — see below) |
| Conversions | `0xA7`–`0xC7` | see "compiled with a divergence" for `trunc_f*` |
| f32 / f64 arithmetic | `0x92`–`0x95`, `0x98`–`0xA3`, `0xA6`, `0x8B`–`0x91`, `0x99`–`0xA0` comparisons, `0xB7`/`0xB8` conversions, `0xBC`–`0xBF` reinterprets | E1 Sprint 2 |
| Saturating trunc | `0xFC` sub `0`–`7` | `emit_trunc_sat` |
| Memory | load/store `0x28`–`0x3F`, `memory.size` `0x3F`, `memory.grow` `0x40`, `0xFC` sub `10`/`11` (copy/fill), sub `9` (data.drop) | addresses zero-extended via `emit_zext_addr_rax` |
| Local/global | `0x20`–`0x24` | |

## Rejected (trap loudly if called)

| Opcode | Why |
|---|---|
| `f32.min`/`f32.max` `0x96`/`0x97`, `f64.min`/`f64.max` `0xA4`/`0xA5` | WASM spec, Intel `minss/maxss` and C99 `fminf/fmaxf` can disagree on NaN; a silently-wrong answer is exactly what E1 removes, so they trap |
| `i64.trunc_f32_s/u`, `i64.trunc_f64_s/u` `0xAE`–`0xB1` | the interpreter traps on NaN/out-of-range (`InvalidConversion`); `cvttsi2si` cannot trap — wiring them needs the conversion-trap work |
| `0xFD` (SIMD) | whole prefix unimplemented |
| `0xFC` sub `8`, `12`+ (table ops, `memory.init`, …) | only `0–7` (trunc_sat), `9` (data.drop), `10` (memory.copy), `11` (memory.fill) are decoded |
| any future opcode | the `_ =>` arm counts it in `JIT_REJECT_OPS` and the function rejects |

## Compiled with a documented divergence

- `i32.trunc_f32_s/u`, `i32.trunc_f64_s/u` (`0xA8`–`0xAB`): the JIT does **not**
  trap on NaN/out-of-range like the interpreter; it returns the indefinite
  `0x8000_0000`.  Same class as the `i64.trunc_*` deferral above; recorded
  rather than silently ignored.
- `i32.popcnt` / `i64.popcnt`: emitted as correct SSE4.2 encodings, but the
  kernel enables SSE via CR4 and never CPUID-checks SSE4.1/4.2 — on a CPU
  without it these fault `#UD`.  Recorded as an unchecked CPU-capability
  assumption (E1 finding #1), not reproduced on this host.

## Ground truth

Observed full-compile counts (zero rejects): `hello` 1/1, `fib` 2/2,
`nes` 156/156, `gb` 249/249, `doom` 448/448, `f32` 47/47 (46 cases + `main`;
the two `env` imports are not counted).  The coverage test
pins `n == m` for `hello/fib/f32/div_edge/counter` and absolute counts for
`hello`/`fib`.

## Extending

Add the module to the `qemu_test_jit_coverage` list (and pin the count once
observed); `[jit] reject stats:` in the guest log names any opcode that
rejected, and `docs/jit_work.md` records the historical reject sweeps.