//! 16550 UART driver — COM1 (I/O base 0x3F8), 115200 8N1.
//!
//! RX is interrupt-driven: the UART raises IRQ4 on every received byte and
//! [`serial_rx_irq`] (called from the ISR stub) drains the FIFO into a small
//! software ring.  Consumers ([`read_byte`]) pop from the ring, so input is
//! captured even while a WASM task monopolises the CPU — including Ctrl+C
//! (`0x03`), which the ISR converts into a kernel-wide kill request instead
//! of queueing it.
//!
//! Call `init()` once at boot.  After that:
//!   `write_byte` / `write_str` — output (mirrored from the print! macro)
//!   `read_byte`                 — non-blocking input from the RX ring

const COM1: u16 = 0x3F8;

// Register offsets (DLAB = 0 unless noted)
const OFF_DATA: u16 = 0; // Receive/Transmit data  (DLAB=0)
const OFF_IER:  u16 = 1; // Interrupt Enable Register
const OFF_FCR:  u16 = 2; // FIFO Control Register
const OFF_LCR:  u16 = 3; // Line Control Register
const OFF_MCR:  u16 = 4; // Modem Control Register
const OFF_LSR:  u16 = 5; // Line Status Register
const OFF_DLL:  u16 = 0; // Divisor Latch Low   (DLAB=1)
const OFF_DLH:  u16 = 1; // Divisor Latch High  (DLAB=1)

// LSR bits
const LSR_DATA_READY: u8 = 0x01; // received byte waiting

/// RX ring capacity (bytes).  Generous: consumers drain it every scheduler
/// round; only a fully-starved kernel could fill it.
const RX_RING_SIZE: usize = 256;

// SAFETY: only the UART ISR (push) and the single kernel execution context
// (pop) touch these; the two never run concurrently for the same slot.
static mut RX_RING: [u8; RX_RING_SIZE] = [0; RX_RING_SIZE];
static mut RX_HEAD: usize = 0; // written by serial_rx_irq
static mut RX_TAIL: usize = 0; // written by read_byte

/// UART ISR body (IRQ4 → vector 0x24).  Drains the 16550 RX FIFO into the
/// software ring, converts Ctrl+C (`0x03`) into a kill request, and acks the
/// PIC.  `#[no_mangle]` so the assembly stub in `interrupts::handlers` can
/// reference it by name.
#[no_mangle]
pub extern "C" fn serial_rx_irq() {
    loop {
        let lsr = unsafe { inb(COM1 + OFF_LSR) };
        if lsr & LSR_DATA_READY == 0 { break; }
        let b = unsafe { inb(COM1 + OFF_DATA) };
        if b == 0x03 {
            // Ctrl+C: request task termination.  Not queued — consumers must
            // never see it as ordinary input.
            crate::wasm::task::request_kill();
        } else {
            unsafe {
                let next = (RX_HEAD + 1) % RX_RING_SIZE;
                if next != RX_TAIL { // ring full → drop the new byte
                    RX_RING[RX_HEAD] = b;
                    RX_HEAD = next;
                }
            }
        }
    }
    // End-Of-Interrupt to the master PIC (COM1 is IRQ4, on the master).
    unsafe { outb(0x20, 0x20); }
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

/// Initialise COM1 at 115200 baud, 8N1, FIFO with 1-byte trigger, RX IRQ on.
/// Safe to call multiple times (idempotent).
pub fn init() {
    unsafe {
        outb(COM1 + OFF_IER, 0x00); // disable all interrupts
        outb(COM1 + OFF_LCR, 0x80); // set DLAB to access divisor latches
        outb(COM1 + OFF_DLL, 0x01); // divisor = 1  →  115200 baud
        outb(COM1 + OFF_DLH, 0x00);
        outb(COM1 + OFF_LCR, 0x03); // 8 data bits, no parity, 1 stop bit; clear DLAB
        outb(COM1 + OFF_FCR, 0xC1); // enable FIFO, clear RX/TX, 1-byte trigger
        outb(COM1 + OFF_MCR, 0x0B); // RTS + DTR + Out2 (needed by some hypervisors)
        outb(COM1 + OFF_IER, 0x01); // enable received-data-available interrupt (IRQ4)
    }
}

/// Transmit one byte.
/// QEMU's emulated 16550 accepts bytes instantly, so the transmitter is
/// written unconditionally with no LSR busy-wait.
pub fn write_byte(b: u8) {
    unsafe { outb(COM1 + OFF_DATA, b); }
}

/// Write a string, converting bare `\n` to `\r\n` for terminals.
pub fn write_str(s: &str) {
    for b in s.bytes() {
        if b == b'\n' {
            write_byte(b'\r');
        }
        write_byte(b);
    }
}

/// Called by the print! macro — formats `args` and writes to serial.
pub fn _print(args: core::fmt::Arguments) {
    use core::fmt::Write;
    struct Writer;
    impl core::fmt::Write for Writer {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            write_str(s);
            Ok(())
        }
    }
    Writer.write_fmt(args).ok();
}

/// Non-blocking receive from the RX ring (fed by [`serial_rx_irq`]).
/// Returns `Some(byte)` if a byte is queued, `None` otherwise.
pub fn read_byte() -> Option<u8> {
    unsafe {
        if RX_TAIL != RX_HEAD {
            let b = RX_RING[RX_TAIL];
            RX_TAIL = (RX_TAIL + 1) % RX_RING_SIZE;
            Some(b)
        } else {
            None
        }
    }
}


// ── Key decoding ──────────────────────────────────────────────────────────────
use crate::drivers::keyboard::{ Key};
/// Map a byte received over serial to a [`Key`]: `0x03` → Ctrl+C,
/// `0x08`/`0x7F` → Backspace, `0x0D`/`0x0A` → Enter, printable ASCII
/// (`0x20`–`0x7E`) → `Char`, anything else → `Unknown`.
pub fn serial_byte_to_key(b: u8) -> Key {
    match b {
        0x03               => Key::CtrlC,
        0x08 | 0x7F       => Key::Backspace,
        0x0D | 0x0A       => Key::Enter,
        0x20..=0x7E       => Key::Char(b as char),
        _                 => Key::Unknown,
    }
}