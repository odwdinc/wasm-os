(module
  ;; ── E1 Sprint 4 (item 1.10): the shadow-mode cross-check fixture ─────────
  ;;
  ;; The `jit_shadow` feature dual-runs every JIT-compiled *callee* through
  ;; the interpreter and prints `[jit_shadow] MISMATCH func N: jit=.. interp=..`
  ;; on disagreement.  The cross-check lives in the interpreter's OP_CALL JIT
  ;; fast path (kernel/src/wasm/interp.rs), so it only fires when the
  ;; *interpreter* is executing and calls a compiled function.
  ;;
  ;; Since the JIT epic's Sprint 6 the *entry* function is JIT-compiled too
  ;; (`Interpreter::call` fast path), so a fully-compiled module never enters
  ;; the interpreter at all and the cross-check is dormant.  This fixture
  ;; forces the interesting shape:
  ;;
  ;;   * `main` uses `f32.min` (0x96), which the JIT rejects — so the entry is
  ;;     interpreted (the pre-Sprint-6 nes.wasm shape);
  ;;   * every helper below is pure integer/float code the JIT compiles;
  ;;   * each `main` → helper call therefore runs the helper under the JIT,
  ;;     re-runs it under the interpreter, and compares — the shadow check;
  ;;   * `main` also self-checks every helper result against the constants
  ;;     below, so a JIT bug that *agrees* with the interpreter but disagrees
  ;;     with the spec is still caught.
  ;;
  ;; Run under tools/shadow_check.sh (the CI gate), which builds the kernel
  ;; with --features jit_shadow and asserts no MISMATCH line plus
  ;; `SHADOW SELFTEST PASS` on serial.  A `[jit] fn abs=.. REJECTED ... op=0x96`
  ;; line for `main` is expected and is the whole point.
  ;;
  ;; Deliberately absent: popcnt (SSE4.2 #UD risk on a TCG base CPU), NaN
  ;; inputs and out-of-range plain trunc (the documented JIT divergences),
  ;; f32/f64 min/max (same), and memory.grow (the fn19 page-count path is its
  ;; own delicate story).  In-range values only.

  (import "env" "print"     (func $print     (param i32 i32)))
  (import "env" "print_int" (func $print_int (param i32)))

  (memory 1)
  (data (i32.const 0)  "SHADOW SELFTEST PASS\n")   ;; 21 bytes
  (data (i32.const 32) "SHADOW SELFTEST FAIL\n")   ;; 21 bytes

  (global $fails (mut i32) (i32.const 0))

  ;; $t (got want): bump $fails when a helper's result is not `want`.
  ;; $t is itself JIT-compiled and shadow-checked; its result is not compared
  ;; (no results), and the global bump it makes under the shadow run is rolled
  ;; back by the snapshot restore, so the count stays exact.
  (func $t (param $got i64) (param $want i64)
    (if (i64.ne (local.get $got) (local.get $want))
      (then (global.set $fails (i32.add (global.get $fails) (i32.const 1))))))

  ;; ── helpers: every one of these is JIT-compiled and shadow-checked ────────
  ;; i32 arithmetic / comparisons.  Results go through i64.extend_i32_u, so
  ;; negative i32 values appear as their zero-extended u32 patterns.
  (func $h00 (result i64) (i64.extend_i32_u (i32.add (i32.const 123) (i32.const -45))))        ;; 78
  (func $h01 (result i64) (i64.extend_i32_u (i32.sub (i32.const -7) (i32.const 9))))           ;; -16
  (func $h02 (result i64) (i64.extend_i32_u (i32.mul (i32.const -6) (i32.const 7))))           ;; -42
  ;; MIN / -1 wraps to MIN per the WASM spec (the emit_div_rem fix).
  (func $h03 (result i64) (i64.extend_i32_u (i32.div_s (i32.const -2147483648) (i32.const -1))))  ;; 0x80000000
  (func $h04 (result i64) (i64.extend_i32_u (i32.rem_s (i32.const -7) (i32.const 3))))         ;; -1
  (func $h05 (result i64) (i64.extend_i32_u (i32.div_s (i32.const -7) (i32.const 3))))         ;; -2  (trunc toward zero)
  (func $h06 (result i64) (i64.extend_i32_u (i32.and (i32.const 0xF0F0) (i32.const 0x0FF0))))  ;; 0x00F0
  (func $h07 (result i64) (i64.extend_i32_u (i32.shr_s (i32.const -8) (i32.const 1))))         ;; -4
  (func $h08 (result i64) (i64.extend_i32_u (i32.rotl (i32.const -2147483648) (i32.const 1)))) ;; 1
  (func $h09 (result i64) (i64.extend_i32_u (i32.eq   (i32.const -1) (i32.const -1))))         ;; 1
  (func $h10 (result i64) (i64.extend_i32_u (i32.lt_u (i32.const -1) (i32.const 1))))          ;; 0
  (func $h11 (result i64) (i64.extend_i32_u (i32.gt_s (i32.const 5) (i32.const -5))))          ;; 1
  ;; i64.
  (func $h12 (result i64) (i64.add (i64.const -1) (i64.const 1)))                              ;; 0
  (func $h13 (result i64) (i64.div_s (i64.const -9223372036854775808) (i64.const -1)))         ;; i64::MIN (wrap)
  (func $h14 (result i64) (i64.rem_s (i64.const -7) (i64.const 3)))                            ;; -1
  (func $h15 (result i64) (i64.shr_s (i64.const -16) (i64.const 2)))                           ;; -4
  ;; f32 — bit patterns, zero-extended (the slot convention).
  (func $h16 (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.add (f32.const 1.5) (f32.const 2.25)))))   ;; 3.75  = 0x40700000
  (func $h17 (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.sub  (f32.const 1.5) (f32.const 2.25)))))   ;; -0.75 = 0xBF400000
  (func $h18 (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.mul  (f32.const 1.5) (f32.const 2.25)))))   ;; 3.375 = 0x40580000
  (func $h19 (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.div  (f32.const 3.0) (f32.const 2.0)))))    ;; 1.5   = 0x3FC00000
  (func $h20 (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.sqrt (f32.const 16.0)))))                 ;; 4.0   = 0x40800000
  (func $h21 (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.abs  (f32.const -1.5)))))                 ;; 1.5   = 0x3FC00000
  (func $h22 (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.copysign (f32.const 1.5) (f32.const -2.0))))) ;; -1.5 = 0xBFC00000
  (func $h23 (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.convert_i32_s (i32.const -7)))))           ;; -7.0 = 0xC0E00000
  (func $h24 (result i64) (i64.extend_i32_u (i32.trunc_f32_s (f32.const 3.75))))                                 ;; 3
  (func $h25 (result i64) (i64.extend_i32_u (i32.reinterpret_f32 (f32.demote_f64 (f64.const 1.5)))))             ;; 1.5 = 0x3FC00000
  ;; Saturating truncation (0xFC sub 0) — the interpreter arm and emit_trunc_sat
  ;; were written independently; these pin them together.
  (func $h26 (result i64) (i64.extend_i32_u (i32.trunc_sat_f32_s (f32.const 1.0e10))))                           ;;  2147483647
  (func $h27 (result i64) (i64.extend_i32_u (i32.trunc_sat_f32_s (f32.const -1.0e10))))                          ;; -2147483648
  ;; f64 — raw 64-bit patterns (negative as i64 where the sign bit is set).
  (func $h28 (result i64) (i64.reinterpret_f64 (f64.add (f64.const 1.5) (f64.const 2.25))))                      ;; 3.75 = 0x400E000000000000
  (func $h29 (result i64) (i64.reinterpret_f64 (f64.div (f64.const 3.0) (f64.const 2.0))))                       ;; 1.5  = 0x3FF8000000000000
  (func $h30 (result i64) (i64.reinterpret_f64 (f64.sqrt (f64.const 16.0))))                                     ;; 4.0  = 0x4010000000000000
  (func $h31 (result i64) (i64.reinterpret_f64 (f64.convert_i64_s (i64.const -7))))                              ;; -7.0 = 0xC01C000000000000
  (func $h32 (result i64) (i64.extend_i32_u (i32.trunc_f64_s (f64.const 3.75))))                                 ;; 3
  (func $h33 (result i64) (i64.reinterpret_f64 (f64.promote_f32 (f32.const 1.5))))                               ;; 1.5  = 0x3FF8000000000000
  ;; Memory: a store+load exercises the shadow snapshot/restore — the JIT
  ;; callee writes linear memory, and the shadow must see the *pre*-JIT bytes.
  (func $h34 (result i64)
    (i32.store (i32.const 2048) (i32.const 0x12345678))
    (i64.extend_i32_u (i32.load (i32.const 2048))))                                                              ;; 0x12345678

  (func (export "main")
    ;; The reject trigger: f32.min (0x96) is JIT-rejected, so *this* function
    ;; is interpreted, and every call below runs through the interpreter's
    ;; OP_CALL JIT fast path — the shadow cross-check's home.
    (drop (f32.min (f32.const 1.5) (f32.const 2.5)))

    (call $t (call $h00) (i64.const 78))
    (call $t (call $h01) (i64.const 4294967280))    ;; -16
    (call $t (call $h02) (i64.const 4294967254))    ;; -42
    (call $t (call $h03) (i64.const 2147483648))    ;; i32::MIN (wrap)
    (call $t (call $h04) (i64.const 4294967295))    ;; -1
    (call $t (call $h05) (i64.const 4294967294))    ;; -2
    (call $t (call $h06) (i64.const 240))           ;; 0x00F0
    (call $t (call $h07) (i64.const 4294967292))    ;; -4
    (call $t (call $h08) (i64.const 1))
    (call $t (call $h09) (i64.const 1))
    (call $t (call $h10) (i64.const 0))
    (call $t (call $h11) (i64.const 1))
    (call $t (call $h12) (i64.const 0))
    (call $t (call $h13) (i64.const -9223372036854775808))  ;; i64::MIN (wrap)
    (call $t (call $h14) (i64.const -1))
    (call $t (call $h15) (i64.const -4))
    (call $t (call $h16) (i64.const 1081081856))    ;; f32 3.75  = 0x40700000
    (call $t (call $h17) (i64.const 3208642560))    ;; f32 -0.75 = 0xBF400000
    (call $t (call $h18) (i64.const 1079508992))    ;; f32 3.375 = 0x40580000
    (call $t (call $h19) (i64.const 1069547520))    ;; f32 1.5   = 0x3FC00000
    (call $t (call $h20) (i64.const 1082130432))    ;; f32 4.0   = 0x40800000
    (call $t (call $h21) (i64.const 1069547520))    ;; f32 1.5   = 0x3FC00000
    (call $t (call $h22) (i64.const 3217031168))    ;; f32 -1.5  = 0xBFC00000
    (call $t (call $h23) (i64.const 3235905536))    ;; f32 -7.0  = 0xC0E00000
    (call $t (call $h24) (i64.const 3))
    (call $t (call $h25) (i64.const 1069547520))    ;; f32 1.5   = 0x3FC00000
    (call $t (call $h26) (i64.const 2147483647))    ;; trunc_sat 1e10
    (call $t (call $h27) (i64.const 2147483648))    ;; trunc_sat -1e10 = i32::MIN
    (call $t (call $h28) (i64.const 4615626668101337088))   ;; f64 3.75 = 0x400E000000000000
    (call $t (call $h29) (i64.const 4609434218613702656))   ;; f64 1.5  = 0x3FF8000000000000
    (call $t (call $h30) (i64.const 4616189618054758400))   ;; f64 4.0  = 0x4010000000000000
    (call $t (call $h31) (i64.const -4603804719079489536))  ;; f64 -7.0 = 0xC01C000000000000
    (call $t (call $h32) (i64.const 3))
    (call $t (call $h33) (i64.const 4609434218613702656))   ;; f64 1.5  = 0x3FF8000000000000
    (call $t (call $h34) (i64.const 305419896))    ;; 0x12345678

    (if (i32.eq (global.get $fails) (i32.const 0))
      (then (call $print (i32.const 0) (i32.const 21)))    ;; "SHADOW SELFTEST PASS\n"
      (else
        (call $print (i32.const 32) (i32.const 21))        ;; "SHADOW SELFTEST FAIL\n"
        (call $print_int (global.get $fails)))))
)