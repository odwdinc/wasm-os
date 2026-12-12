//! Host-side tests for the E2-epic Game Boy joypad mapping (Sprint 3 —
//! docs/E2_Input_Playability_Agile_plan.md).
//!
//! `userland/gb-wasm/src/padmap.rs` is the pure half of the joypad path: it
//! translates the kernel's `stdctl`-shaped gamepad mask onto `rgy`'s bit
//! indices.  Including it here (it has no kernel or wasm dependencies) covers
//! the mapping that `poll_input` now sources from `env.gamepad_state()` — the
//! path had never been tested before Sprint 3.
//!
//! Run: cd wasm-test && cargo test --test gb_padmap

#[path = "../../userland/gb-wasm/src/padmap.rs"]
mod padmap;

use padmap::{ctl_bit, pad_held, to_gb_held,
             BIT_RIGHT, BIT_DOWN, BIT_LEFT, BIT_UP, BIT_A, BIT_B, BIT_SELECT,
             BIT_START};

// The kernel's canonical stdctl layout (kernel/src/wasm/gamepad.rs).
const CTL_A: u32 = 1 << 0;
const CTL_B: u32 = 1 << 1;
const CTL_SELECT: u32 = 1 << 2;
const CTL_START: u32 = 1 << 3;
const CTL_UP: u32 = 1 << 4;
const CTL_DOWN: u32 = 1 << 5;
const CTL_LEFT: u32 = 1 << 6;
const CTL_RIGHT: u32 = 1 << 7;

#[test]
fn ctl_bits_match_the_kernel_stdctl_layout() {
    assert_eq!(ctl_bit(BIT_A), Some(CTL_A));
    assert_eq!(ctl_bit(BIT_B), Some(CTL_B));
    assert_eq!(ctl_bit(BIT_SELECT), Some(CTL_SELECT));
    assert_eq!(ctl_bit(BIT_START), Some(CTL_START));
    assert_eq!(ctl_bit(BIT_UP), Some(CTL_UP));
    assert_eq!(ctl_bit(BIT_DOWN), Some(CTL_DOWN));
    assert_eq!(ctl_bit(BIT_LEFT), Some(CTL_LEFT));
    assert_eq!(ctl_bit(BIT_RIGHT), Some(CTL_RIGHT));
    // All eight gb bits map to eight distinct stdctl bits (a bijection).
    let mut seen = 0u32;
    for bit in 0..8u8 {
        let c = ctl_bit(bit).expect("in-range bit");
        assert_eq!(seen & c, 0, "bit {} collides with an earlier mapping", bit);
        seen |= c;
    }
    assert_eq!(seen, 0xFF);
}

#[test]
fn out_of_range_bit_is_false_not_a_wrong_bit() {
    assert_eq!(ctl_bit(8), None);
    assert!(!pad_held(0xFF, 8));
    assert!(!pad_held(0xFF, 200));
}

#[test]
fn single_bits_translate_one_to_one() {
    assert!(pad_held(CTL_RIGHT, BIT_RIGHT));
    assert!(pad_held(CTL_DOWN, BIT_DOWN));
    assert!(pad_held(CTL_LEFT, BIT_LEFT));
    assert!(pad_held(CTL_UP, BIT_UP));
    assert!(pad_held(CTL_A, BIT_A));
    assert!(pad_held(CTL_B, BIT_B));
    assert!(pad_held(CTL_SELECT, BIT_SELECT));
    assert!(pad_held(CTL_START, BIT_START));
    // …and nothing else leaks through.
    assert!(!pad_held(CTL_RIGHT, BIT_DOWN));
    assert!(!pad_held(CTL_A, BIT_START));
}

#[test]
fn whole_mask_translates_to_the_gb_bitmask() {
    // A full controller press: every stdctl bit set → every gb bit set.
    assert_eq!(to_gb_held(0xFF), 0xFF);
    // Empty controller.
    assert_eq!(to_gb_held(0), 0);
    // The NES/gamepad "all eight" probe shape lands on the gb layout exactly.
    let mask = CTL_A | CTL_B | CTL_START | CTL_UP | CTL_RIGHT;
    let gb = to_gb_held(mask);
    assert_eq!(gb, (1 << BIT_A) | (1 << BIT_B) | (1 << BIT_START)
                   | (1 << BIT_UP) | (1 << BIT_RIGHT));
    // Distinct stdctl bits stay distinct after translation (no aliasing).
    assert_eq!(to_gb_held(CTL_A) & to_gb_held(CTL_B), 0);
}