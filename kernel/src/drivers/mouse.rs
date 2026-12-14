//! PS/2 mouse driver (i8042 aux port) — polled data path with IRQ12
//! attribution, and the single-reader demux of the shared 0x60 buffer.
//!
//! # Why IRQ attribution (deviation from the WM plan's content demux)
//!
//! The plan's original design classified each byte read from port 0x60 by its
//! *content* ("parity-valid 3-byte sequence → mouse, else → keyboard").  That
//! cannot work, for two reasons:
//!
//! 1. **Parity is not observable.**  The i8042 strips the frame's parity bit;
//!    the 8-bit data read from 0x60 has odd popcount only ~50% of the time
//!    (whenever the transmitted parity bit happened to be 0).  A popcount
//!    check would reject ~87% of well-formed 3-byte packets.
//! 2. **Set-1 scancodes collide with packet headers.**  Enter (`0x1C`),
//!    Backspace (`0x0E`), `'0'` (`0x0B`), Left Shift (`0x2A`) and `'z'`
//!    (`0x2C`) all have bit 3 set — the same bit that marks a standard mouse
//!    packet header.  A content-based demux would deterministically eat Enter
//!    and Backspace, breaking the shell (the plan's own success criterion:
//!    "typing in the shell still works exactly as before").
//!
//! The plan's risk register pre-approves the fallback — "IRQ12 (vector 0x2C)
//! ISR for the mouse, which makes attribution unambiguous" — and it bites on
//! the first Backspace, so this driver implements it: the ISR only acks the
//! cascaded PIC and flags that a mouse packet is in flight; the *bytes* are
//! still polled by [`pump`], the sole reader of 0x60.  Bytes read while the
//! mouse flag is set (or while a packet is mid-assembly) belong to the mouse;
//! everything else goes to [`crate::drivers::keyboard::feed`].
//!
//! Residual race (accepted, bounded, self-healing): a keyboard byte left in
//! the 8042 buffer when a mouse IRQ lands is read as the first byte of a
//! mouse packet.  [`process_packet`]'s bit-3 validation rejects most such
//! mis-assemblies (counted in `bad`); the stream resyncs on the next packet.
//! The window is one pump cycle wide because `pump` runs every scheduler
//! iteration.
#![allow(dead_code)] // host-test (`std`) context cfg's out the I/O paths

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

// ── Ports & commands ──────────────────────────────────────────────────────────

const DATA_PORT: u16 = 0x60;
const STATUS_PORT: u16 = 0x64;
const CMD_PORT: u16 = 0x64; // same physical port as STATUS for writes

const STATUS_OBF: u8 = 0x01; // output buffer full (data ready to read)
const STATUS_IBF: u8 = 0x02; // input buffer full (cannot write yet)

const CMD_ENABLE_AUX: u8 = 0xA8;   // enable the aux (mouse) port
const CMD_ROUTE_TO_AUX: u8 = 0xD4; // next 0x60 write goes to the aux device
const CMD_ENABLE_REPORTING: u8 = 0xF4; // mouse: enable packet reporting
const CMD_QUERY_ID: u8 = 0xF2;         // mouse: query device ID
const CMD_WRITE_MODE: u8 = 0x60;       // controller: write mode register
const ACK: u8 = 0xFA;

// Controller mode register (written as a 0x60 *command*, then the mode byte
// to 0x60).  Bit 1 (MOUSE_INT) gates the IRQ12 *line*: without it the
// controller never asserts IRQ12 even while mouse packets stream into the
// output buffer — the device-side 0xF4 only enables packet generation.
//   0x42 = MOUSE_INT (bit 1) | translate (bit 6).
// KBD_INT (bit 0) stays clear: IRQ1 is masked at the PIC and the keyboard is
// polled; translate stays on so the keyboard keeps emitting set-1 scancodes
// that `keyboard::feed` decodes.
const MODE_MOUSE_INT: u8 = 0x02;
const MODE_TRANSLATE: u8 = 0x40;
const MODE_VALUE: u8 = MODE_MOUSE_INT | MODE_TRANSLATE;

const PIC1_CMD: u16 = 0x20; // master
const PIC2_CMD: u16 = 0xA0; // slave (IRQ8–15; mouse is IRQ12 → bit 4)

#[inline]
unsafe fn inb(port: u16) -> u8 {
    let val: u8;
    core::arch::asm!(
        "in al, dx",
        out("al") val,
        in("dx") port,
        options(nomem, nostack, preserves_flags)
    );
    val
}

#[inline]
unsafe fn outb(port: u16, val: u8) {
    core::arch::asm!(
        "out dx, al",
        in("dx") port,
        in("al") val,
        options(nomem, nostack, preserves_flags)
    );
}

// ── IRQ12 attribution ─────────────────────────────────────────────────────────

/// Set by [`mouse_irq`] when a mouse packet is in flight; cleared by
/// [`drain_mouse`] when it starts servicing the byte stream.  Atomic: written
/// from ISR context, read/written from the kernel thread.
static MOUSE_MODE: AtomicBool = AtomicBool::new(false);

/// Total IRQ12 count since boot (debug/diagnostic).
static MOUSE_IRQ_TOTAL: AtomicU64 = AtomicU64::new(0);

/// IRQ12 ISR body (vector 0x2C).  Acks the cascaded PIC (slave first, then
/// master) and flags the in-flight packet.  The byte payload stays in the
/// 8042 output buffer for [`pump`] to poll.  `#[no_mangle]` so the assembly
/// stub in `interrupts::handlers` can reference it by name.
#[no_mangle]
pub extern "C" fn mouse_irq() {
    unsafe {
        outb(PIC2_CMD, 0x20); // EOI slave (IRQ12 lives here)
        outb(PIC1_CMD, 0x20); // EOI master (cascade path)
    }
    MOUSE_MODE.store(true, Ordering::Relaxed);
    MOUSE_IRQ_TOTAL.fetch_add(1, Ordering::Relaxed);
}

// ── Pure packet logic (host-testable; no I/O, no global state) ───────────────

/// A decoded standard 3-byte mouse packet.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MousePacket {
    /// Button mask: bit0 left, bit1 right, bit2 middle.
    pub buttons: u8,
    /// Relative X movement (pixels, +right).
    pub dx: i8,
    /// Relative Y movement in **wire convention: +dy = mouse moved UP**
    /// (the PS/2 protocol predates screen-oriented UIs; QEMU's `ps2_mouse_event`
    /// negates the screen-space Y delta when building packets, and Linux's
    /// psmouse negates it again on the way back).  [`process_packet`] flips it
    /// to the framebuffer's +down axis on apply; callers must not.
    pub dy: i8,
}

/// Header sync check: byte 1 of a standard packet always has bit 3 set.
///
/// Necessary but *not* sufficient for attribution — several set-1 scancodes
/// share the bit-3-set signature (see module docs), which is exactly why
/// classification uses IRQ12 rather than content.  Used here to reject
/// mis-assembled packets (a stale keyboard byte read as packet byte 1).
pub fn packet_header_ok(b0: u8) -> bool {
    b0 & 0x08 != 0
}

/// Decode a 3-byte packet assumed to pass [`packet_header_ok`].
///
/// Deltas are two's-complement i8, clamped to ±127 (the i8 range's usable
/// span) per the WM plan's milestone-1 rule: "overflow bytes: clamp deltas".
/// The clamp only affects saturated -128 values; header overflow-flag bits
/// (6–7, whose exact meaning varies across mouse variants) are deliberately
/// not interpreted.  True overflow accumulation is a later-epic item.
pub fn decode_packet(pkt: [u8; 3]) -> MousePacket {
    MousePacket {
        buttons: pkt[0] & 0x07,
        dx: (pkt[1] as i8).clamp(-127, 127),
        dy: (pkt[2] as i8).clamp(-127, 127),
    }
}

/// Clamp a cursor position into `[0, w-1] × [0, h-1]`.
pub fn clamp_pos(x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    let xmax = w.saturating_sub(1).max(0);
    let ymax = h.saturating_sub(1).max(0);
    (x.clamp(0, xmax), y.clamp(0, ymax))
}

/// Cursor-speed bounds (percent) — the settings window steps by 25 inside
/// these, and `sys.mouse_speed` clamps to them.
pub const MOUSE_SPEED_MIN: i32 = 25;
pub const MOUSE_SPEED_MAX: i32 = 400;
pub const MOUSE_SPEED_DEFAULT: i32 = 100;

/// Set the cursor movement scale (percent, clamped to
/// [`MOUSE_SPEED_MIN`]..=[`MOUSE_SPEED_MAX`]).
pub fn set_speed(pct: i32) {
    unsafe {
        MOUSE_SPEED = pct.clamp(MOUSE_SPEED_MIN, MOUSE_SPEED_MAX);
    }
}

/// The current cursor movement scale (percent).
pub fn speed() -> i32 {
    unsafe { MOUSE_SPEED }
}

// ── Driver state (kernel context only) ───────────────────────────────────────

/// Cursor position in absolute framebuffer pixels, clamped to the screen.
static mut CURSOR_X: i32 = 0;
static mut CURSOR_Y: i32 = 0;
/// Cursor movement speed, percent (E6 epic): packet deltas are scaled by
/// this in [`process_packet`].  100 = wire speed; the settings window drives
/// it through `sys.mouse_speed`.
static mut MOUSE_SPEED: i32 = MOUSE_SPEED_DEFAULT;
/// Button mask from the newest packet (bit0 L, bit1 R, bit2 M).
static mut BUTTONS: u8 = 0;
/// Valid packets applied since boot.
static mut PACKET_COUNT: u32 = 0;
/// Packets rejected by header validation (mis-attribution counter).
static mut BAD_PACKETS: u32 = 0;
/// Injections dropped because the FIFO was full.
static mut INJECT_DROPPED: u32 = 0;

// Synthetic-injection FIFO — drained by `pump` through the same
// `process_packet` path as hardware packets, so injected and hardware input
// are indistinguishable downstream.
const INJECT_CAP: usize = 16;
static mut INJECT: [[u8; 3]; INJECT_CAP] = [[0; 3]; INJECT_CAP];
static mut INJECT_HEAD: usize = 0;
static mut INJECT_LEN: usize = 0;

// Packet assembler — a partial packet survives across `pump` calls while the
// device's remaining bytes are still in transit (~1 ms per byte on the wire).
static mut PARTIAL: [u8; 3] = [0; 3];
static mut PARTIAL_LEN: u8 = 0;
/// PIT tick (ms) at which the current partial packet started — a partial
/// older than [`PARTIAL_STALE_TICKS`] is discarded so a glitch can never
/// wedge the stream out of alignment permanently.
static mut PARTIAL_TICK: u64 = 0;
const PARTIAL_STALE_TICKS: u64 = 16;

// ── Init ──────────────────────────────────────────────────────────────────────

/// Initialise the mouse: enable the aux port, route the next write to it,
/// enable reporting, consume the ACK, then query the device ID.
///
/// Returns `Some(id)` on success (`0x00` standard QEMU mouse, `0x03`
/// IntelliMouse-style), `None` if the controller or device did not respond
/// (no ps2-mouse on this machine).  Call after `vga::init` (cursor is centred
/// using the framebuffer dims) and after `interrupts::init` (the IRQ12 gate
/// must be live before the device can raise it).
pub fn init() -> Option<u8> {
    unsafe {
        // Centre the cursor now that the framebuffer dims are known.
        let (w, h) = screen_dims();
        CURSOR_X = w / 2;
        CURSOR_Y = h / 2;

        if !wait_cmd_ready() { return None; }
        outb(CMD_PORT, CMD_ENABLE_AUX);        // 0xA8 — enable aux port
        if !wait_cmd_ready() { return None; }
        outb(CMD_PORT, CMD_ROUTE_TO_AUX);      // 0xD4 — next 0x60 write → mouse
        if !wait_cmd_ready() { return None; }
        outb(DATA_PORT, CMD_ENABLE_REPORTING); // 0xF4 — enable reporting
        if wait_and_read() != Some(ACK) { return None; }

        // Controller mode register: without MOUSE_INT (bit 1) the controller
        // never asserts IRQ12, no matter that packets now stream — this is the
        // step that makes the attribution ISR above fire at all.
        if !wait_cmd_ready() { return None; }
        outb(CMD_PORT, CMD_WRITE_MODE);        // 0x60 — write mode register
        if !wait_cmd_ready() { return None; }
        outb(DATA_PORT, MODE_VALUE);           // MOUSE_INT | translate
        if wait_and_read() != Some(ACK) { return None; }

        // Device-ID query (optional per the plan): 0xD4 route, 0xF2, ACK, ID.
        if !wait_cmd_ready() { return None; }
        outb(CMD_PORT, CMD_ROUTE_TO_AUX);
        if !wait_cmd_ready() { return None; }
        outb(DATA_PORT, CMD_QUERY_ID);
        if wait_and_read() != Some(ACK) { return None; }
        wait_and_read()
    }
}

/// Wait until the controller accepts a command write (input buffer empty).
unsafe fn wait_cmd_ready() -> bool {
    let mut spins = 0u32;
    while inb(STATUS_PORT) & STATUS_IBF != 0 {
        spins += 1;
        if spins > 100_000 { return false; }
    }
    true
}

/// Wait until a byte is available to read, then read it.
unsafe fn wait_and_read() -> Option<u8> {
    let mut spins = 0u32;
    while inb(STATUS_PORT) & STATUS_OBF == 0 {
        spins += 1;
        if spins > 100_000 { return None; }
    }
    Some(inb(DATA_PORT))
}

// ── Pump: the single reader of port 0x60 ──────────────────────────────────────
//
// Gated out of the host-test (`std`) context: these touch the kernel's
// keyboard/pit modules and the I/O ports.  Pure logic and accessors above
// compile unchanged for the host tests; the E2E QEMU checks cover the full
// driver path.

/// Poll mouse and keyboard input.  **Must be called every scheduler
/// iteration** — this is the sole reader of the i8042 output buffer.
///
/// Order: (1) drain the synthetic-injection FIFO, (2) drain IRQ12-attributed
/// hardware bytes into the packet assembler, (3) feed everything left in the
/// buffer to the keyboard decode path.
// Preemption gate for the driver critical sections below.  `pump` and
// `inject` run from two contexts (the scheduler loop and the `mouse_state`
// host fn), and a PIT switch between them used to interleave two drains over
// the same FIFO head/len and packet assembler — losing or reordering packets
// (seen headless as press edges landing at stale cursor positions, so a
// window never grabbed).  IRQs are off for the drain's duration (µs); the
// 8042 output buffer holds bytes while they are.  No-ops in host-test builds.
#[cfg(not(feature = "std"))]
#[inline(always)]
unsafe fn irq_off() {
    core::arch::asm!("cli", options(nomem, nostack));
}
#[cfg(not(feature = "std"))]
#[inline(always)]
unsafe fn irq_on() {
    core::arch::asm!("sti", options(nomem, nostack));
}
#[cfg(feature = "std")]
#[inline(always)]
unsafe fn irq_off() {}
#[cfg(feature = "std")]
#[inline(always)]
unsafe fn irq_on() {}

#[cfg(not(feature = "std"))]
pub fn pump() {
    unsafe {
        // IRQs off over the racing sections only (FIFO + mouse assembler):
        // `pump` and `inject` run from two contexts, and a PIT switch between
        // them used to interleave two drains over the same FIFO head/len and
        // packet state, losing or reordering packets.
        irq_off();
        // 1. Synthetic injection (headless E2E input source).
        while INJECT_LEN > 0 {
            let pkt = INJECT[INJECT_HEAD];
            INJECT_HEAD = (INJECT_HEAD + 1) % INJECT_CAP;
            INJECT_LEN -= 1;
            process_packet(pkt);
        }

        // 2. Hardware mouse bytes.
        drain_mouse();

        // 3. Stale-partial guard: discard a packet assembly that has been
        //    stalled longer than the wire time of a full packet.
        if PARTIAL_LEN > 0
            && crate::drivers::pit::ticks().wrapping_sub(PARTIAL_TICK) >= PARTIAL_STALE_TICKS
        {
            PARTIAL_LEN = 0;
            BAD_PACKETS += 1;
        }
        irq_on();

        // 4. Keyboard: everything the mouse didn't claim.  Deliberately *after*
        //    re-enabling IRQs: `drain_keyboard` re-checks `MOUSE_MODE` per
        //    byte, and the mouse ISR must be able to fire mid-loop to stop
        //    keyboard attribution.  Keeping it inside the IRQ-off window
        //    deferred a pending IRQ12 past the drain, so mouse bytes already
        //    in the 8042 buffer were decoded as keyboard scancodes (garbage
        //    on the console with a real mouse).
        drain_keyboard();

        // 5. E6 epic: keyboard auto-repeat — stamp the tick count, then re-fire
        //    a held key when due (a no-op unless a key is held and repeat is
        //    on).  Outside the IRQ-off window: `feed` may call the routing
        //    hook, and a repeat is timer-driven, not ISR-driven.
        crate::drivers::keyboard::set_now(crate::drivers::pit::ticks());
        crate::drivers::keyboard::pump_repeat();
    }
}

/// Drain IRQ12-attributed bytes from the 0x60 buffer into the packet
/// assembler.  Entry gate: a pending IRQ12 ([`MOUSE_MODE`]) or a resumed
/// partial packet.  Once inside, the whole buffer is drained (a burst may
/// hold several packets); if the read cap is hit the flag is re-raised so the
/// next pump continues instead of leaking mouse bytes to the keyboard.
#[cfg(not(feature = "std"))]
fn drain_mouse() {
    unsafe {
        let entered = MOUSE_MODE.swap(false, Ordering::Relaxed) || PARTIAL_LEN > 0;
        if !entered { return; }

        let mut reads = 0u8;
        while reads < 32 {
            if inb(STATUS_PORT) & STATUS_OBF == 0 { break; }
            let b = inb(DATA_PORT);
            reads += 1;
            if PARTIAL_LEN == 0 {
                PARTIAL_TICK = crate::drivers::pit::ticks();
            }
            PARTIAL[PARTIAL_LEN as usize] = b;
            PARTIAL_LEN += 1;
            if PARTIAL_LEN == 3 {
                process_packet(PARTIAL);
                PARTIAL_LEN = 0;
            }
        }
        if reads >= 32 {
            // Burst longer than one pump's cap — keep mouse ownership.
            MOUSE_MODE.store(true, Ordering::Relaxed);
        }
    }
}

/// Feed every remaining 0x60 byte to the keyboard decode path — but stop if
/// a mouse IRQ lands mid-drain or a packet is mid-assembly, leaving those
/// bytes for the next pump's mouse phase.
#[cfg(not(feature = "std"))]
fn drain_keyboard() {
    unsafe {
        while inb(STATUS_PORT) & STATUS_OBF != 0 {
            if MOUSE_MODE.load(Ordering::Relaxed) || PARTIAL_LEN > 0 { return; }
            let sc = inb(DATA_PORT);
            crate::drivers::keyboard::feed(sc);
        }
    }
}

/// Validate and apply one 3-byte packet: update cursor position and buttons.
/// Mis-assemblies (header sync bit clear) are counted and dropped.
fn process_packet(pkt: [u8; 3]) {
    if !packet_header_ok(pkt[0]) {
        unsafe { BAD_PACKETS += 1; }
        return;
    }
    let p = decode_packet(pkt);
    let (w, h) = screen_dims();
    unsafe {
        // Wire convention: +dy = UP; framebuffer y grows DOWN — flip on apply.
        // E6 epic: scale both axes by the cursor speed (percent).
        let sp = MOUSE_SPEED;
        let (nx, ny) = clamp_pos(
            CURSOR_X + p.dx as i32 * sp / 100,
            CURSOR_Y - p.dy as i32 * sp / 100,
            w,
            h,
        );
        CURSOR_X = nx;
        CURSOR_Y = ny;
        BUTTONS = p.buttons;
        PACKET_COUNT += 1;
    }
}

// ── Public API ────────────────────────────────────────────────────────────────

/// Enqueue one synthetic relative packet into the FIFO [`pump`] drains.
/// `dx`/`dy` are **screen-space** deltas (+x right, +y down) — the same
/// convention as the cursor; the wire encoding (positive dy = up) is applied
/// here.  `buttons` is the mask (bit0 L, bit1 R, bit2 M).  Returns false if
/// the FIFO is full.
pub fn inject(dx: i8, dy: i8, buttons: u8) -> bool {
    unsafe {
        // Same preemption gate as `pump`: the check-and-enqueue must be atomic
        // against a concurrent drain, or a packet can land in a slot the
        // draining pump already passed (lost input).
        irq_off();
        let full = INJECT_LEN >= INJECT_CAP;
        if !full {
            // Standard packet header: bit 3 (sync) set, buttons in bits 0–2.
            let header = 0x08 | (buttons & 0x07);
            // Screen +y (down) → wire -y (down is negative on the wire).  The
            // wire cannot represent +128, so clamp like decode_packet does.
            let wire_dy = (-(dy as i16)).clamp(-127, 127) as i8 as u8;
            INJECT[(INJECT_HEAD + INJECT_LEN) % INJECT_CAP] = [header, dx as u8, wire_dy];
            INJECT_LEN += 1;
        }
        irq_on();
        if full {
            INJECT_DROPPED += 1;
            return false;
        }
        true
    }
}

/// Snapshot of the driver state: cursor x/y (absolute fb pixels, clamped),
/// button mask, and the count of packets applied since boot.
pub fn state() -> (i32, i32, u8, u32) {
    unsafe { (CURSOR_X, CURSOR_Y, BUTTONS, PACKET_COUNT) }
}

/// Debug counters: total IRQ12s, mis-assembled packets rejected, and
/// injections dropped on a full FIFO.
pub fn debug_stats() -> (u64, u32, u32) {
    unsafe {
        (
            MOUSE_IRQ_TOTAL.load(Ordering::Relaxed),
            BAD_PACKETS,
            INJECT_DROPPED,
        )
    }
}

// ── Host-test context (wasm-test #[path]-includes this file) ─────────────────
//
// The pure logic above (packet_header_ok / decode_packet / clamp_pos) and the
// state accessors compile unchanged on the host.  Everything that touches the
// kernel's other modules or the I/O ports is cfg'd out; the E2E QEMU checks
// cover the full driver path.

/// Screen dimensions for cursor clamping.
#[cfg(feature = "std")]
fn screen_dims() -> (i32, i32) { (1280, 720) }

#[cfg(not(feature = "std"))]
fn screen_dims() -> (i32, i32) { crate::vga::dims() }

#[cfg(feature = "std")]
pub fn pump() {}