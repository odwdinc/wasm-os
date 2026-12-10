//! Host-side unit tests for the pure pieces of the PS/2 mouse driver
//! (WM epic, Sprint 0).
//!
//! The driver file is included directly via `#[path]` — the same trick
//! `wasm-test/src/lib.rs` uses for the interpreter — so these tests exercise
//! the real kernel code.  The hardware paths (`pump`, `init`, the I/O-port
//! helpers) are cfg'd out of the `std` context; only the pure packet logic
//! and clamping are tested here.  The full driver path (IRQ12 attribution,
//! demux, injection FIFO) is covered by the QEMU E2E checks.

#[path = "../../kernel/src/drivers/mouse.rs"]
mod mouse;

#[test]
fn header_sync_bit_is_necessary_not_sufficient() {
    // Standard packet headers always carry bit 3.
    assert!(mouse::packet_header_ok(0x08)); // idle packet
    assert!(mouse::packet_header_ok(0x48)); // with overflow-ish flags
    assert!(!mouse::packet_header_ok(0x00));
    assert!(!mouse::packet_header_ok(0x02));
    // …but several set-1 scancodes share the signature (Enter 0x1C,
    // Backspace 0x0E, '0' 0x0B, LShift 0x2A, 'z' 0x2C) — which is exactly
    // why attribution uses IRQ12, not content.  The check only rejects
    // mis-assembled packets (see drivers::mouse module docs).
    assert!(mouse::packet_header_ok(0x1C));
    assert!(mouse::packet_header_ok(0x0E));
}

#[test]
fn decode_idle_packet() {
    let p = mouse::decode_packet([0x08, 0x00, 0x00]);
    assert_eq!(p, mouse::MousePacket { buttons: 0, dx: 0, dy: 0 });
}

#[test]
fn decode_motion_two_s_complement() {
    // 0xFB = -5, 0x05 = +5.  PS/2 Y grows downward, same as the framebuffer.
    let p = mouse::decode_packet([0x48, 0xFB, 0x05]);
    assert_eq!(p, mouse::MousePacket { buttons: 0, dx: -5, dy: 5 });
    let p = mouse::decode_packet([0x08, 0x7F, 0x80]);
    assert_eq!(p, mouse::MousePacket { buttons: 0, dx: 127, dy: -127 });
}

#[test]
fn decode_button_mask() {
    assert_eq!(mouse::decode_packet([0x09, 0, 0]).buttons, 1); // left
    assert_eq!(mouse::decode_packet([0x0A, 0, 0]).buttons, 2); // right
    assert_eq!(mouse::decode_packet([0x0C, 0, 0]).buttons, 4); // middle
    assert_eq!(mouse::decode_packet([0x0F, 0, 0]).buttons, 7); // all
}

#[test]
fn decode_clamps_saturated_delta() {
    // Milestone-1 rule (WM plan): overflow/saturated deltas clamp to ±127 —
    // -128 becomes -127; ordinary deltas pass through untouched.
    assert_eq!(mouse::decode_packet([0x08, 0x80, 0x00]).dx, -127);
    assert_eq!(mouse::decode_packet([0x08, 0x7F, 0x00]).dx, 127);
    assert_eq!(mouse::decode_packet([0x08, 0x00, 0x80]).dy, -127);
    assert_eq!(mouse::decode_packet([0x08, 0x01, 0xFF]).dy, -1);
}

#[test]
fn clamp_pos_screen_edges() {
    assert_eq!(mouse::clamp_pos(-5, -5, 1280, 720), (0, 0));
    assert_eq!(mouse::clamp_pos(1300, 800, 1280, 720), (1279, 719));
    assert_eq!(mouse::clamp_pos(640, 360, 1280, 720), (640, 360));
    // Degenerate dims must not panic or wrap.
    assert_eq!(mouse::clamp_pos(5, 5, 0, 0), (0, 0));
}