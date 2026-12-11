//! E1 Sprint 4 (item 1.10) — host-side half of the shadow-fixture check.
//!
//! `userland/test/shadow.wat` forces the interpreter to dispatch calls into
//! JIT-compiled callees — its `main` uses JIT-rejected `f32.min` (0x96), so the
//! entry is interpreted, which is the only shape in which the `jit_shadow`
//! cross-check (the interpreter's OP_CALL JIT fast path) ever fires.  Each
//! helper is dual-run under a `--features jit_shadow` kernel and compared.
//!
//! This test runs the same module through the **interpreter** host-side and
//! asserts its self-check passes — i.e. the fixture's expected constants are
//! right against the oracle.  `tools/shadow_check.sh` then runs it under the
//! shadow kernel in a real guest, where the JIT's results are compared against
//! the interpreter's.  Interpreter-half here, JIT-half there; the two together
//! are what make "JIT == interpreter" meaningful for this fixture.

use wasm_test::run_app;

#[test]
fn shadow_fixture_self_check_passes_under_the_interpreter() {
    let wat = include_str!("../../userland/test/shadow.wat");
    let wasm = wat::parse_str(wat).expect("shadow.wat failed to parse");
    let out = run_app(&wasm, &[]).expect("shadow.wasm failed to run");
    assert!(
        out.contains("SHADOW SELFTEST PASS"),
        "shadow.wasm self-check failed under the interpreter; output:\n{out}"
    );
    assert!(
        !out.contains("SHADOW SELFTEST FAIL"),
        "shadow.wasm reported a failure; output:\n{out}"
    );
}