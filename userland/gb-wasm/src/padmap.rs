//! E2 Sprint 3 — the pure half of the Game Boy joypad input path.
//!
//! The kernel's gamepad API publishes one held-button bitmask in the canonical
//! `stdctl` layout (`kernel/src/wasm/gamepad.rs`: A=1<<0, B=1<<1,
//! SELECT=1<<2, START=1<<3, UP=1<<4, DOWN=1<<5, LEFT=1<<6, RIGHT=1<<7).
//! `rgy`'s joypad wants its own bit indices (`BIT_*` below).  This module is
//! the only place the two layouts meet, so it is pure and host-side
//! unit-testable (`wasm-test/tests/gb_padmap.rs` `#[path]`-includes it) — the
//! emulator frame loop never has to be booted to check the mapping.

/// `rgy` joypad bit indices (the order `joypad_pressed` reports them in).
pub const BIT_RIGHT: u8 = 0;
pub const BIT_DOWN: u8 = 1;
pub const BIT_LEFT: u8 = 2;
pub const BIT_UP: u8 = 3;
pub const BIT_A: u8 = 4;
pub const BIT_B: u8 = 5;
pub const BIT_SELECT: u8 = 6;
pub const BIT_START: u8 = 7;

/// The kernel's `stdctl` bit for a given gb joypad bit index.
///
/// Returns `None` for an out-of-range index (fail loud at the call site
/// rather than silently reading a wrong bit).
pub fn ctl_bit(bit: u8) -> Option<u32> {
    Some(match bit {
        BIT_RIGHT  => 1 << 7,
        BIT_DOWN   => 1 << 5,
        BIT_LEFT   => 1 << 6,
        BIT_UP     => 1 << 4,
        BIT_A      => 1 << 0,
        BIT_B      => 1 << 1,
        BIT_SELECT => 1 << 2,
        BIT_START  => 1 << 3,
        _ => return None,
    })
}

/// Is gb joypad bit `bit` held in a `stdctl`-shaped `mask`?
pub fn pad_held(mask: u32, bit: u8) -> bool {
    match ctl_bit(bit) {
        Some(ctl) => mask & ctl != 0,
        None      => false,
    }
}

/// Translate a whole `stdctl` mask into the gb `held` bitmask.
pub fn to_gb_held(mask: u32) -> u8 {
    let mut held = 0u8;
    for bit in 0..8u8 {
        if pad_held(mask, bit) {
            held |= 1u8 << bit;
        }
    }
    held
}