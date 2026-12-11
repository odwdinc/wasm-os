//! Shared fixture data for the integration tests.
//!
//! `f32_expected` is the single source of truth for the 46 cases in
//! `userland/test/f32.wat`.  Two tests read it:
//!
//!   * `f32_ops.rs` — runs each case through the **interpreter** and checks it;
//!   * `qemu.rs`    — runs the same module through the **JIT** in a real guest
//!     and checks the printed lines.
//!
//! Keeping them in one module is the point: the epic's success criterion is
//! "JIT == interpreter", and that only holds if both sides are compared against
//! the *same* numbers, computed here from plain Rust `f32`/`f64` rather than
//! from either implementation.
#![allow(dead_code)]

/// The fixture, read straight from disk so neither test can drift from the
/// module the guest actually runs.
pub const F32_SRC: &str = include_str!("../../../userland/test/f32.wat");

/// Number of cases in the fixture.
pub const F32_CASES: usize = 46;

// ── expectation helpers ──────────────────────────────────────────────────────

/// f32 bit pattern, zero-extended into the i64 slot convention.
pub fn z32(x: f32) -> i64 { x.to_bits() as i64 }
/// f64 bit pattern — the slot holds all 64 bits, so this may be negative.
pub fn z64(x: f64) -> i64 { x.to_bits() as i64 }
/// A WASM comparison result (0 or 1) as i64.
pub fn b(x: bool) -> i64 { x as i64 }

/// `copysign(a, s)` — the magnitude of `a` with the sign of `s`, as a bit
/// pattern.  Done with masks rather than a library call so the expectation is
/// independent of any float library; exact for NaN, ±0 and ±inf.
pub fn copysign32(a: f32, s: f32) -> i64 {
    ((a.to_bits() & 0x7FFF_FFFF) | (s.to_bits() & 0x8000_0000)) as i64
}
pub fn copysign64(a: f64, s: f64) -> i64 {
    ((a.to_bits() & 0x7FFF_FFFF_FFFF_FFFF) | (s.to_bits() & 0x8000_0000_0000_0000)) as i64
}

// ── the table ────────────────────────────────────────────────────────────────

/// `(case index, description, expected i64)`, in the order `main` prints them.
pub fn f32_expected() -> Vec<(usize, &'static str, i64)> {
    let nan32 = f32::NAN;
    let nan64 = f64::NAN;
    vec![
        // ── f32 comparisons ──────────────────────────────────────────────────
        (0,  "f32.eq(1.5, 1.5)",            b(1.5f32 == 1.5f32)),
        (1,  "f32.ne(1.5, 1.5)",            b(1.5f32 != 1.5f32)),
        // `ne(NaN, NaN)` is 1: WASM's `ne` is the logical negation of `eq`, and
        // Rust's `!=` on floats agrees.  The JIT's f64 arm used to mask `ne`
        // with `setnp` like `eq`/`lt`/`le` and returned 0 — these two cases are
        // what pin that down at both widths.
        (2,  "f32.ne(NaN, NaN)",            b(nan32 != nan32)),
        (3,  "f32.eq(NaN, NaN)",            b(nan32 == nan32)),
        (4,  "f32.lt(NaN, 1.5)",            b(nan32 < 1.5f32)),
        (5,  "f32.le(NaN, NaN)",            b(nan32 <= nan32)),
        (6,  "f32.gt(NaN, NaN)",            b(nan32 > nan32)),
        (7,  "f32.ge(NaN, NaN)",            b(nan32 >= nan32)),
        (8,  "f32.lt(1.5, 2.5)",            b(1.5f32 < 2.5f32)),
        (9,  "f32.gt(1.5, 2.5)",            b(1.5f32 > 2.5f32)),
        (10, "f32.le(2.5, 2.5)",            b(2.5f32 <= 2.5f32)),
        (11, "f32.ge(1.5, 2.5)",            b(1.5f32 >= 2.5f32)),
        // IEEE: -0.0 == +0.0 is true, and -0.0 < +0.0 is false.
        (12, "f32.eq(-0.0, 0.0)",           b(-0.0f32 == 0.0f32)),
        // ── f64 comparisons (same rule, other width) ─────────────────────────
        (13, "f64.ne(NaN, NaN)",            b(nan64 != nan64)),
        (14, "f64.eq(NaN, NaN)",            b(nan64 == nan64)),
        (15, "f64.lt(1.5, 2.5)",            b(1.5f64 < 2.5f64)),

        // ── f32 unary ────────────────────────────────────────────────────────
        (16, "f32.abs(-1.5)",               z32((-1.5f32).abs())),
        (17, "f32.neg(1.5)",                z32(-(1.5f32))),
        (18, "f32.ceil(1.5)",               z32((1.5f32).ceil())),
        (19, "f32.floor(1.5)",              z32((1.5f32).floor())),
        (20, "f32.trunc(-1.5)",             z32((-1.5f32).trunc())),
        // `nearest` is round-half-to-**even** (MXCSR's reset state), so 2.5 → 2.
        (21, "f32.nearest(1.5)",            z32((1.5f32).round_ties_even())),
        (22, "f32.nearest(2.5)",            z32((2.5f32).round_ties_even())),
        (23, "f32.sqrt(2.0)",               z32((2.0f32).sqrt())),
        // Sign-bit handling at the edges.
        (24, "f32.abs(-inf)",               z32((-f32::INFINITY).abs())),
        (25, "f32.neg(0.0)",                z32(-(0.0f32))),

        // ── f32 arithmetic ───────────────────────────────────────────────────
        (26, "f32.add(1.5, 2.25)",          z32(1.5f32 + 2.25f32)),
        (27, "f32.sub(1.5, 2.25)",          z32(1.5f32 - 2.25f32)),
        (28, "f32.mul(1.5, 2.25)",          z32(1.5f32 * 2.25f32)),
        (29, "f32.div(1.5, 2.25)",          z32(1.5f32 / 2.25f32)),
        // These two fail if any double precision leaks into the f32 path:
        // 1 + 1e-10 rounds back to 1.0 in f32, and 0.1*0.1 != 0.01.
        (30, "f32.add(1.0, 1e-10)",         z32(1.0f32 + 1e-10f32)),
        (31, "f32.mul(0.1, 0.1)",           z32(0.1f32 * 0.1f32)),

        // ── copysign ─────────────────────────────────────────────────────────
        (32, "f32.copysign(1.5, -2.0)",     copysign32(1.5f32, -2.0f32)),
        (33, "f32.copysign(-1.5, 2.0)",     copysign32(-1.5f32, 2.0f32)),
        (34, "f64.copysign(1.5, -2.0)",     copysign64(1.5f64, -2.0f64)),

        // ── f32 conversions from int ─────────────────────────────────────────
        // The `_u` forms are the trap: `cvtsi2ss` reads its source as signed,
        // so -1 as u32 is 4294967295 (which rounds up to 2^32 in f32) and -1
        // as u64 is 2^64-1 (which rounds up to 2^64).
        (35, "f32.convert_i32_s(-1)",       z32(-1i32 as f32)),
        (36, "f32.convert_i32_u(-1)",       z32((-1i32) as u32 as f32)),
        (37, "f32.convert_i64_s(-1)",       z32(-1i64 as f32)),
        (38, "f32.convert_i64_u(2^63)",     z32(9223372036854775808u64 as f32)),
        (39, "f32.convert_i64_u(-1 == 2^64-1)", z32((-1i64) as u64 as f32)),

        // ── f32 <-> f64 ──────────────────────────────────────────────────────
        // 1.1 is not representable in either width, so these catch a width mix-up.
        (40, "f32.demote_f64(1.1)",         z32(1.1f64 as f32)),
        (41, "f64.promote_f32(1.1)",        z64(1.1f32 as f64)),

        // ── reinterpret ──────────────────────────────────────────────────────
        (42, "i32.reinterpret_f32(1.0)",    z32(1.0f32)),
        // `f32.reinterpret_i32(-1)` must mask to 0xFFFFFFFF: an i32 from
        // `i32.const` is sign-extended in its slot.
        (43, "i32.reinterpret_f32(f32.reinterpret_i32(-1))",
            ((-1i32) as u32) as i64),
        (44, "i64.reinterpret_f64(1.0)",    z64(1.0f64)),
        // 0x4000000000000000 is 2.0 as f64 bits; demoted to f32 it is 0x40000000.
        (45, "f32.demote(f64.reinterpret_i64(2.0 bits))", z32(2.0f32)),
    ]
}