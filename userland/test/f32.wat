(module
  ;; ── E1 Sprint 2: f32 JIT coverage ──────────────────────────────────────────
  ;;
  ;; Before this sprint the JIT compiled *none* of f32: only `f32.const`,
  ;; `f32.load` and `f32.store` existed, so every f32 comparison, arithmetic op,
  ;; conversion and reinterpret fell to the reject arm and (since Sprint 1)
  ;; trapped loudly at the call site.  The interpreter had all of them, which is
  ;; what makes it a usable oracle.
  ;;
  ;; Every case below is an exported function returning **i64**, so:
  ;;   * `main` prints one decimal line per case, in order, for the QEMU test;
  ;;   * the host-side test can `run_wasm(wasm, "cNN", &[])` each one against
  ;;     the interpreter directly and compare to the same table.
  ;; f32 bit patterns come back zero-extended (the slot convention), f64 ones
  ;; are the raw 64-bit pattern and may be negative.
  ;;
  ;;   run f32.wasm
  ;;
  ;; Expected values are in `wasm-test/tests/f32_ops.rs`; they are computed
  ;; independently (Python `struct` for the bit patterns, Rust `f32`/`f64` for
  ;; the arithmetic) so neither the interpreter nor the JIT can define them.

  (import "env" "print_i64" (func $print_i64 (param i64)))
  (import "env" "print"     (func $print     (param i32 i32)))

  ;; Sentinels around the numeric block.  The JIT's `[jit] compiled 48/48`
  ;; banner and the shell prompt both contain digits, so without these the
  ;; QEMU test could not tell a result line from a log line.
  (memory 1)
  (data (i32.const 0) "F32 BEGIN\n")
  (data (i32.const 32) "F32 END\n")

  ;; ── f32 comparisons (0x5B–0x60) ────────────────────────────────────────────
  ;; The NaN rows are the point.  WASM requires every comparison to yield 0 when
  ;; either operand is NaN — except `ne`, which is the logical negation of `eq`
  ;; and so must yield **1** for `ne(NaN, NaN)`.  The f64 arm used to mask `ne`
  ;; with `setnp` like `eq`/`lt`/`le` and returned 0; c02 and c13 pin both
  ;; widths down.
  (func $c00 (export "c00") (result i64) (i64.extend_i32_u (f32.eq  (f32.const 1.5)  (f32.const 1.5))))   ;; 1
  (func $c01 (export "c01") (result i64) (i64.extend_i32_u (f32.ne  (f32.const 1.5)  (f32.const 1.5))))   ;; 0
  (func $c02 (export "c02") (result i64) (i64.extend_i32_u (f32.ne  (f32.const nan)  (f32.const nan))))   ;; 1  <-- the fix
  (func $c03 (export "c03") (result i64) (i64.extend_i32_u (f32.eq  (f32.const nan)  (f32.const nan))))   ;; 0
  (func $c04 (export "c04") (result i64) (i64.extend_i32_u (f32.lt  (f32.const nan)  (f32.const 1.5))))   ;; 0
  (func $c05 (export "c05") (result i64) (i64.extend_i32_u (f32.le  (f32.const nan)  (f32.const nan))))   ;; 0
  (func $c06 (export "c06") (result i64) (i64.extend_i32_u (f32.gt  (f32.const nan)  (f32.const nan))))   ;; 0
  (func $c07 (export "c07") (result i64) (i64.extend_i32_u (f32.ge  (f32.const nan)  (f32.const nan))))   ;; 0
  (func $c08 (export "c08") (result i64) (i64.extend_i32_u (f32.lt  (f32.const 1.5)  (f32.const 2.5))))   ;; 1
  (func $c09 (export "c09") (result i64) (i64.extend_i32_u (f32.gt  (f32.const 1.5)  (f32.const 2.5))))   ;; 0
  (func $c10 (export "c10") (result i64) (i64.extend_i32_u (f32.le  (f32.const 2.5)  (f32.const 2.5))))   ;; 1
  (func $c11 (export "c11") (result i64) (i64.extend_i32_u (f32.ge  (f32.const 1.5)  (f32.const 2.5))))   ;; 0
  ;; Signed zero: -0.0 == +0.0 is true in IEEE, and -0.0 < +0.0 is false.
  (func $c12 (export "c12") (result i64) (i64.extend_i32_u (f32.eq  (f32.const -0.0) (f32.const 0.0))))   ;; 1
  ;; f64 comparisons — same `ne(NaN, NaN)` rule, so the shared emit_fcmp is
  ;; exercised at both widths.
  (func $c13 (export "c13") (result i64) (i64.extend_i32_u (f64.ne  (f64.const nan)  (f64.const nan))))   ;; 1  <-- the fix
  (func $c14 (export "c14") (result i64) (i64.extend_i32_u (f64.eq  (f64.const nan)  (f64.const nan))))   ;; 0
  (func $c15 (export "c15") (result i64) (i64.extend_i32_u (f64.lt  (f64.const 1.5)  (f64.const 2.5))))   ;; 1

  ;; ── f32 unary (0x8B–0x91) ──────────────────────────────────────────────────
  (func $c16 (export "c16") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.abs   (f32.const -1.5)))))  ;; 0x3FC00000
  (func $c17 (export "c17") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.neg   (f32.const 1.5)))))   ;; 0xBFC00000
  (func $c18 (export "c18") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.ceil  (f32.const 1.5)))))   ;; 2.0
  (func $c19 (export "c19") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.floor (f32.const 1.5)))))   ;; 1.0
  (func $c20 (export "c20") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.trunc (f32.const -1.5)))))  ;; -1.0
  ;; nearest is round-half-to-**even** (MXCSR reset state), so 1.5→2 and 2.5→2.
  (func $c21 (export "c21") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.nearest (f32.const 1.5))))) ;; 2.0
  (func $c22 (export "c22") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.nearest (f32.const 2.5))))) ;; 2.0
  (func $c23 (export "c23") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.sqrt   (f32.const 2.0)))))  ;; 1.41421354
  ;; Sign-bit handling at the edges: |−inf| = +inf, and −(+0.0) = −0.0.
  (func $c24 (export "c24") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.abs   (f32.const -inf)))))  ;; 0x7F800000
  (func $c25 (export "c25") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.neg   (f32.const 0.0)))))   ;; 0x80000000

  ;; ── f32 arithmetic (0x92–0x95) ─────────────────────────────────────────────
  (func $c26 (export "c26") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.add (f32.const 1.5) (f32.const 2.25)))))   ;; 3.75
  (func $c27 (export "c27") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.sub (f32.const 1.5) (f32.const 2.25)))))   ;; -0.75
  (func $c28 (export "c28") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.mul (f32.const 1.5) (f32.const 2.25)))))   ;; 3.375
  (func $c29 (export "c29") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.div (f32.const 1.5) (f32.const 2.25)))))   ;; 0.6666667
  ;; Rounding: an f32 cannot hold 1 + 1e-10, and 0.1*0.1 is not 0.01 in f32.
  ;; These fail if the JIT sneaks any double precision into the path.
  (func $c30 (export "c30") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.add (f32.const 1.0) (f32.const 0.0000000001)))))  ;; 1.0
  (func $c31 (export "c31") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.mul (f32.const 0.1) (f32.const 0.1)))))           ;; 0.010000001

  ;; ── copysign (0x98 / 0xA6) ─────────────────────────────────────────────────
  ;; A pure sign-bit move, so it is exact for NaN, ±0 and ±inf too.
  (func $c32 (export "c32") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.copysign (f32.const 1.5) (f32.const -2.0)))))   ;; -1.5
  (func $c33 (export "c33") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.copysign (f32.const -1.5) (f32.const 2.0)))))   ;; 1.5
  (func $c34 (export "c34") (result i64)                 (i64.reinterpret_f64   (f64.copysign (f64.const 1.5) (f64.const -2.0))))   ;; -1.5

  ;; ── f32 conversions from int (0xB2–0xB5) ───────────────────────────────────
  ;; The two `_u` forms are the trap: `cvtsi2ss` reads its source as *signed*,
  ;; so an unsigned i32/i64 has to be zero-extended (i32) or halve-and-doubled
  ;; (i64) before converting.  -1 as u32 is 4294967295, which rounds up to 2^32
  ;; in f32; -1 as u64 is 2^64-1, which rounds up to 2^64.
  (func $c35 (export "c35") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.convert_i32_s (i32.const -1)))))          ;; -1.0
  (func $c36 (export "c36") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.convert_i32_u (i32.const -1)))))          ;; 2^32
  (func $c37 (export "c37") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.convert_i64_s (i64.const -1)))))          ;; -1.0
  (func $c38 (export "c38") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.convert_i64_u (i64.const 9223372036854775808)))))   ;; 2^63
  (func $c39 (export "c39") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.convert_i64_u (i64.const -1)))))          ;; 2^64

  ;; ── f32 <-> f64 (0xB6 / 0xBB) ──────────────────────────────────────────────
  ;; 1.1 is not representable in either width, so demote/promote are the
  ;; clearest place to catch a width mix-up.
  (func $c40 (export "c40") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.demote_f64 (f64.const 1.1)))))   ;; f32 1.1
  (func $c41 (export "c41") (result i64)                   (i64.reinterpret_f64 (f64.promote_f32 (f32.const 1.1))))   ;; exact widening

  ;; ── reinterpret (0xBC–0xBF) ────────────────────────────────────────────────
  ;; A reinterpret changes the slot's type, not its bits.  c43 is the one that
  ;; needs care: an i32 from `i32.const` is *sign*-extended in its slot, so
  ;; `f32.reinterpret_i32(-1)` must mask to 0xFFFFFFFF (a NaN), not leave the
  ;; upper half set.  The interpreter used to be a bare no-op here.
  (func $c42 (export "c42") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.const 1.0))))            ;; 0x3F800000
  (func $c43 (export "c43") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.reinterpret_i32 (i32.const -1)))))  ;; 0xFFFFFFFF
  (func $c44 (export "c44") (result i64)                   (i64.reinterpret_f64 (f64.const 1.0)))             ;; 0x3FF0000000000000
  ;; `f64.reinterpret_i64` produces an f64, so to get an i64 back out and still
  ;; prove the reinterpret worked, demote the result: 0x4000000000000000 is
  ;; 2.0 as f64 bits, and 2.0 demoted to f32 is 0x40000000.
  (func $c45 (export "c45") (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.demote_f64 (f64.reinterpret_i64 (i64.const 4611686018427387904))))))  ;; 0x40000000

  ;; ── driver ─────────────────────────────────────────────────────────────────
  (func (export "main")
    (call $print (i32.const 0) (i32.const 10))   ;; "F32 BEGIN\n"
    (call $print_i64 (call $c00)) (call $print_i64 (call $c01))
    (call $print_i64 (call $c02)) (call $print_i64 (call $c03))
    (call $print_i64 (call $c04)) (call $print_i64 (call $c05))
    (call $print_i64 (call $c06)) (call $print_i64 (call $c07))
    (call $print_i64 (call $c08)) (call $print_i64 (call $c09))
    (call $print_i64 (call $c10)) (call $print_i64 (call $c11))
    (call $print_i64 (call $c12)) (call $print_i64 (call $c13))
    (call $print_i64 (call $c14)) (call $print_i64 (call $c15))
    (call $print_i64 (call $c16)) (call $print_i64 (call $c17))
    (call $print_i64 (call $c18)) (call $print_i64 (call $c19))
    (call $print_i64 (call $c20)) (call $print_i64 (call $c21))
    (call $print_i64 (call $c22)) (call $print_i64 (call $c23))
    (call $print_i64 (call $c24)) (call $print_i64 (call $c25))
    (call $print_i64 (call $c26)) (call $print_i64 (call $c27))
    (call $print_i64 (call $c28)) (call $print_i64 (call $c29))
    (call $print_i64 (call $c30)) (call $print_i64 (call $c31))
    (call $print_i64 (call $c32)) (call $print_i64 (call $c33))
    (call $print_i64 (call $c34)) (call $print_i64 (call $c35))
    (call $print_i64 (call $c36)) (call $print_i64 (call $c37))
    (call $print_i64 (call $c38)) (call $print_i64 (call $c39))
    (call $print_i64 (call $c40)) (call $print_i64 (call $c41))
    (call $print_i64 (call $c42)) (call $print_i64 (call $c43))
    (call $print_i64 (call $c44)) (call $print_i64 (call $c45))
    (call $print (i32.const 32) (i32.const 8))    ;; "F32 END\n"
  )
)