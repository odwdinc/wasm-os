//! Power control — hard reboot and ACPI soft-off (E6 epic), reachable from
//! the Apple menu's Shut Down / Restart items via the `sys.reboot` /
//! `sys.shutdown` host fns.
//!
//! QEMU is the only target that matters here: reboot pulses the keyboard
//! controller's reset line (0x64 ← 0xFE — the classic hard reset, which
//! QEMU honors; with `-no-reboot` QEMU exits instead), and shutdown writes
//! the ACPI PM1a sleep-enable bit.  q35's ICH9 exposes the ACPI PM block at
//! I/O 0x400 (PMTM), so PM1a_CNT is 0x404; SLP_EN (bit 6) with SLP_TYP = 0
//! (S5 soft) asks QEMU to shut the guest down — with `-no-shutdown` the
//! guest simply stops.  Both diverge: the hlt loop is the fallback if the
//! pulse or the ACPI write is ignored.

#[cfg(not(feature = "std"))]
unsafe fn outb(port: u16, val: u8) {
    core::arch::asm!(
        "out dx, al",
        in("dx") port,
        in("al") val,
        options(nomem, nostack, preserves_flags)
    );
}

/// Pulse the keyboard controller's reset line.  Never returns.
#[cfg(not(feature = "std"))]
pub fn reboot() -> ! {
    unsafe {
        outb(0x64, 0xFE);
        spin_halt();
    }
}

/// ACPI soft-off (S5): set SLP_EN with SLP_TYP = 0 in PM1a_CNT.  Never
/// returns — on QEMU the guest stops at the shutdown request.
#[cfg(not(feature = "std"))]
pub fn shutdown() -> ! {
    unsafe {
        outb(0x404, 1 << 6);
        spin_halt();
    }
}

#[cfg(not(feature = "std"))]
fn spin_halt() -> ! {
    unsafe {
        core::arch::asm!(
            "cli",
            "2: hlt",
            "jmp 2b",
            options(noreturn),
        )
    }
}