//! E1 Sprint 2 — float coverage, host-side (interpreter half).
//!
//! `userland/test/f32.wat` is the fixture for the JIT's f32 support, which this
//! sprint added: comparisons, unary ops, arithmetic, copysign, the int↔float
//! conversions and the reinterprets.  Before it, the JIT compiled none of f32
//! — only `f32.const`/`load`/`store` existed — so every one of those opcodes
//! fell to the reject arm and, since Sprint 1, trapped loudly at the call site.
//!
//! This test runs the fixture through the **interpreter**; `qemu_test_f32` runs
//! it through the **JIT**.  Both compare against the same table in
//! `common/mod.rs`, whose expected values are written as plain Rust `f32`/`f64`
//! expressions — derived from the language, not from either implementation, so
//! this test can fail on its own.  Interpreter == table and JIT == table
//! together are what make "JIT == interpreter" true, which is the epic's
//! success criterion.
//!
//! Two conventions the fixture depends on, both stated in the `.wat`:
//!   * an `f32` lives in the low half of an 8-byte slot, zero-extended, so every
//!     expected value is a `u32` widened with `as i64`;
//!   * an `f64` fills the slot, so its bit pattern may be negative.

mod common;

use common::{f32_expected, F32_CASES, F32_SRC};
use wasm_test::run_wasm;

#[test]
fn interpreter_matches_float_expectations() {
    let wasm = wat::parse_str(F32_SRC).expect("f32.wat failed to parse");
    let exp = f32_expected();
    assert_eq!(exp.len(), F32_CASES, "the fixture has 46 cases");

    for (idx, desc, want) in &exp {
        let name = format!("c{:02}", idx);
        let got = run_wasm(&wasm, &name, &[])
            .unwrap_or_else(|e| panic!("interpreter failed on {name} ({desc}): {e:?}"))
            .unwrap_or_else(|| panic!("{name} ({desc}) returned no value"));
        assert_eq!(got, *want, "case {idx} ({desc}): interpreter disagrees");
    }
}

#[test]
fn every_case_is_exported() {
    // Guards the table against a typo'd export name silently skipping a case.
    let wasm = wat::parse_str(F32_SRC).expect("f32.wat failed to parse");
    for idx in 0..F32_CASES {
        let name = format!("c{:02}", idx);
        assert!(
            run_wasm(&wasm, &name, &[]).is_ok(),
            "export {name} is missing or failed to run"
        );
    }
}

#[test]
fn expectations_are_self_consistent() {
    // The NaN rules are the subtlest thing in the table, so assert them directly
    // rather than trusting that `!=` on floats does what the comment says.
    let t = f32_expected();
    let get = |i: usize| t.iter().find(|(j, _, _)| *j == i).unwrap().2;
    assert_eq!(get(2), 1, "ne(NaN, NaN) must be 1");
    assert_eq!(get(3), 0, "eq(NaN, NaN) must be 0");
    for i in [4, 5, 6, 7] {
        assert_eq!(get(i), 0, "NaN comparisons other than ne must be 0");
    }
    assert_eq!(get(13), 1, "f64 ne(NaN, NaN) must be 1");
    assert_eq!(get(22), common::z32(2.0f32), "nearest(2.5) rounds half to even");
    assert_eq!(get(21), common::z32(2.0f32), "nearest(1.5) rounds half to even");
    assert_eq!(get(30), common::z32(1.0f32), "1 + 1e-10 is 1 in f32");
    assert_ne!(get(31), common::z32(0.01f32), "0.1 * 0.1 is not 0.01 in f32");
}