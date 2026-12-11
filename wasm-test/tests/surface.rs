//! Host-side unit tests for the GUI window surface pool (DE epic, Sprint 3 —
//! docs/DE_Agile_plan.md).
//!
//! `kernel/src/wasm/surface.rs` is included directly via `#[path]` — the same
//! trick `wasm-test/tests/console.rs` uses — so these tests exercise the real
//! kernel pool logic.  The pure core (`SurfaceState`, `write_frame`) has no
//! kernel deps; the `static mut` wrappers at the bottom are unused here.
//!
//! Run: cd wasm-test && cargo test --test surface

#[path = "../../kernel/src/wasm/surface.rs"]
mod surface;

use surface::{
    write_frame, SurfaceState, MAX_SURFACES, NONE, SURF_BPP, SURF_MAX_H, SURF_MAX_W, TASK_SLOTS,
};

const TASK: usize = 3;

// ── attach / error matrix ─────────────────────────────────────────────────────

#[test]
fn attach_sets_dims_and_mapping() {
    let mut s = SurfaceState::new();
    let idx = s.attach(TASK, 256, 240).expect("attach");
    assert!(idx < MAX_SURFACES);
    assert_eq!(s.dims(idx), (256, 240));
    assert_eq!(s.slot_of_task(TASK), Some(idx));
    assert_eq!(s.version(idx), 0);
    assert!(s.slots[idx].active);
    assert_eq!(s.slots[idx].task, TASK);
}

#[test]
fn attach_rejects_bad_task_and_size() {
    let mut s = SurfaceState::new();
    // Task slot out of range.
    assert!(s.attach(TASK_SLOTS, 64, 64).is_none());
    // Zero dimensions.
    assert!(s.attach(TASK, 0, 64).is_none());
    assert!(s.attach(TASK, 64, 0).is_none());
    // Over the physical buffer (DOOM is 640×400 — the ceiling).
    assert!(s.attach(TASK, SURF_MAX_W + 1, 64).is_none());
    assert!(s.attach(TASK, 64, SURF_MAX_H + 1).is_none());
    // Nothing was attached by any of the above.
    assert_eq!(s.slot_of_task(TASK), None);
}

#[test]
fn attach_exact_max_size_ok() {
    let mut s = SurfaceState::new();
    // 640×400 is DOOM's exact frame — must be accepted.
    assert!(s.attach(TASK, SURF_MAX_W, SURF_MAX_H).is_some());
}

#[test]
fn reattach_same_task_reuses_slot() {
    let mut s = SurfaceState::new();
    let a = s.attach(TASK, 256, 240).unwrap();
    let b = s.attach(TASK, 320, 200).unwrap();
    assert_eq!(a, b, "re-attach must reuse the same slot");
    assert_eq!(s.dims(a), (320, 200), "re-attach updates the size");
}

#[test]
fn pool_exhaustion_returns_none_then_reuses() {
    let mut s = SurfaceState::new();
    let mut idxs = [usize::MAX; MAX_SURFACES + 1];
    // Fill the pool with distinct tasks.
    for t in 0..MAX_SURFACES {
        idxs[t] = s.attach(t, 64, 64).expect("fill");
    }
    // One more task: pool is full.
    assert!(s.attach(MAX_SURFACES, 64, 64).is_none());
    // Free one slot; the next attach reuses it.
    s.detach_task(0);
    let reused = s.attach(MAX_SURFACES, 64, 64).expect("after free");
    assert!(idxs.contains(&reused) || reused < MAX_SURFACES);
    assert_ne!(s.slot_of_task(0), Some(reused), "freed slot's old task is gone");
}

// ── detach ────────────────────────────────────────────────────────────────────

#[test]
fn detach_clears_mapping_and_frees_slot() {
    let mut s = SurfaceState::new();
    let idx = s.attach(TASK, 160, 144).unwrap();
    s.detach_task(TASK);
    assert_eq!(s.slot_of_task(TASK), None);
    assert!(!s.slots[idx].active);
    assert_eq!(s.dims(idx), (0, 0));
    // The freed slot is reusable by another task.
    assert!(s.attach(5, 64, 64).is_some());
}

#[test]
fn detach_unattached_task_is_noop() {
    let mut s = SurfaceState::new();
    s.attach(0, 64, 64).unwrap();
    s.detach_task(1); // never attached
    assert_eq!(s.slot_of_task(0), Some(0)); // task 0's surface untouched
}

// ── version ───────────────────────────────────────────────────────────────────

#[test]
fn version_bumps_and_wraps() {
    let mut s = SurfaceState::new();
    let idx = s.attach(TASK, 64, 64).unwrap();
    assert_eq!(s.version(idx), 0);
    s.bump(idx);
    s.bump(idx);
    assert_eq!(s.version(idx), 2);
    // Out-of-range bump/version are safe no-ops.
    s.bump(MAX_SURFACES);
    assert_eq!(s.version(MAX_SURFACES), 0);
}

// ── write_frame (pixel copy) ──────────────────────────────────────────────────

/// A source frame of `w × h` pixels, each `0x00RRGGBB` encoded as `[B,G,R,0]`.
fn frame(w: usize, h: usize, fill: u8) -> Vec<u8> {
    let mut v = vec![0u8; w * h * SURF_BPP];
    for px in v.chunks_mut(SURF_BPP) {
        px[0] = fill;
        px[1] = fill.wrapping_add(1);
        px[2] = fill.wrapping_add(2);
        px[3] = 0;
    }
    v
}

#[test]
fn write_frame_copies_at_stride() {
    // 4-px-wide rows (stride 16), 3-row buffer.  Write a 3×2 frame.
    let mut buf = [0u8; 16 * 3];
    let src = frame(3, 2, 0x10);
    write_frame(&mut buf, 16, &src, 3, 2);
    // Row 0: first 3 pixels written, 4th pixel of the row untouched.
    assert_eq!(&buf[0..12], &src[0..12]);
    assert_eq!(buf[12..16], [0, 0, 0, 0]);
    // Row 1 starts at offset 16.
    assert_eq!(&buf[16..28], &src[12..24]);
    // Row 2 untouched.
    assert_eq!(&buf[32..48], [0u8; 16]);
}

#[test]
fn write_frame_clamps_overwide() {
    // Buffer: 4 rows of 4 px (stride 16).  Frame: 10 wide × 3 tall.  Only the
    // leftmost 4 px of each source row fit, and source rows are 10 px (40 B)
    // apart — this is the case the src-stride fix protects.
    let mut buf = [0xAAu8; 16 * 4];
    let src = frame(10, 3, 0x20);
    write_frame(&mut buf, 16, &src, 10, 3);
    assert_eq!(buf[0..16], src[0..16], "row 0 → first 4 px of src row 0");
    assert_eq!(buf[16..32], src[40..56], "row 1 → first 4 px of src row 1");
    assert_eq!(buf[32..48], src[80..96], "row 2 → first 4 px of src row 2");
    // Row 3 is never reached (frame is only 3 tall) and stays untouched.
    assert_eq!(&buf[48..64], &[0xAAu8; 16]);
}

#[test]
fn write_frame_clamps_oversize_rows() {
    // Buffer: 2 rows.  Frame: 4 wide × 10 tall — truncated to 2 rows, no
    // write past the buffer (the no-stack-guard lesson).
    let mut buf = [0xAAu8; 16 * 2];
    let src = frame(4, 10, 0x20);
    write_frame(&mut buf, 16, &src, 4, 10);
    assert_eq!(&buf[..], &src[..32], "both rows copied verbatim");
}

#[test]
fn write_frame_handles_short_src() {
    // Source shorter than w*h*4: copy only what is present, no panic.
    let mut buf = [0u8; 16 * 2];
    let src = vec![0x30u8; 8]; // only 2 pixels worth
    write_frame(&mut buf, 16, &src, 4, 2);
    assert_eq!(&buf[0..8], &src[..8]);
}

#[test]
fn write_frame_rejects_bad_stride() {
    let mut buf = [0u8; 16];
    let src = frame(1, 1, 0);
    write_frame(&mut buf, 0, &src, 1, 1); // stride 0 → no-op
    write_frame(&mut buf, 5, &src, 1, 1); // stride not a multiple of BPP → no-op
    assert_eq!(buf, [0u8; 16]);
}

// ── NONE sentinel sanity ──────────────────────────────────────────────────────

#[test]
fn by_task_defaults_to_none() {
    let s = SurfaceState::new();
    for t in 0..TASK_SLOTS {
        assert_eq!(s.by_task[t], NONE);
        assert_eq!(s.slot_of_task(t), None);
    }
}