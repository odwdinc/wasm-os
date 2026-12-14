//! CMOS RTC driver — wall-clock date and time for the desktop (E6 epic).
//!
//! Reads the standard CMOS registers through ports 0x70/0x71.  The decode
//! half is a pure function of a register-reader closure, so the BCD/binary
//! handling and the 12/24-hour fixup are host-testable (`wasm-test/tests/
//! sys.rs`); only [`read`] touches ports.
//!
//! Register B's data-mode bit selects BCD (0) vs binary (1); QEMU's default
//! is checked live by the `date` shell command.  The hour register's bit 7
//! is the PM flag in 12-hour mode and never set in 24-hour mode (max 23), so
//! the fixup is mode-agnostic.

/// A decoded wall-clock time.  `year` is the full year (2000-based);
/// `valid` is false when the year decode lands outside 2000..=2099 (dead
/// battery / no RTC) — callers show a placeholder, never a wrong date.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RtcTime {
    pub sec: u8,
    pub min: u8,
    pub hour: u8,
    pub mday: u8,
    /// 1–12.
    pub mon: u8,
    /// Full year (2000-based CMOS value + 2000).
    pub year: u16,
    /// 0–6, day of week.
    pub dow: u8,
    pub valid: bool,
}

/// Register B (0x0B) mode bits.  DM (bit 2): 1 = binary, 0 = BCD.
/// HR24 (bit 1): 1 = 24-hour mode, 0 = 12-hour (the hour register's bit 7
/// is then the PM flag).  QEMU's defaults are checked live by the `date`
/// shell command against the host clock.
const REG_B_DM: u8 = 0x04;
const REG_B_HR24: u8 = 0x02;

/// Decode CMOS registers 0x00–0x09 through `rd(reg)`.  Pure: the same code
/// runs against a test array host-side and against the ports in [`read`].
pub fn decode(mut rd: impl FnMut(u8) -> u8) -> RtcTime {
    let reg_b = rd(0x0B);
    let bcd = reg_b & REG_B_DM == 0;
    let conv = |v: u8| -> u8 {
        if bcd {
            ((v >> 4) & 0x0F) * 10 + (v & 0x0F)
        } else {
            v
        }
    };

    // Hour: 24-hour mode is a straight decode — bit 7 is never set there
    // (hours max at 23).  12-hour mode: bit 7 = PM, digits 1–12; 12 PM → 12
    // and 12 AM → 0, so the digit folds mod 12 before the PM add.
    let raw_hour = rd(0x04);
    let hour = if reg_b & REG_B_HR24 != 0 {
        conv(raw_hour & 0x7F)
    } else {
        let pm = raw_hour & 0x80 != 0;
        let h = conv(raw_hour & 0x7F) % 12;
        if pm { h + 12 } else { h }
    };

    let year_v = conv(rd(0x09));
    RtcTime {
        sec: conv(rd(0x00)),
        min: conv(rd(0x02)),
        hour,
        mday: conv(rd(0x07)),
        mon: conv(rd(0x08)),
        year: 2000 + year_v as u16,
        dow: conv(rd(0x06)),
        // A sane RTC's 2000-based year fits a byte; anything beyond 99
        // (e.g. an unprogrammed 0xFF) means the chip is absent or dead.
        valid: year_v <= 99,
    }
}

#[cfg(not(feature = "std"))]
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

#[cfg(not(feature = "std"))]
unsafe fn outb(port: u16, val: u8) {
    core::arch::asm!(
        "out dx, al",
        in("dx") port,
        in("al") val,
        options(nomem, nostack, preserves_flags)
    );
}

/// Read the CMOS clock through the ports.  Setting bit 7 of the register
/// select disables NMIs for the read (and keeps them off until something
/// writes 0x70 without the bit — this kernel never takes NMIs).
#[cfg(not(feature = "std"))]
pub fn read() -> RtcTime {
    unsafe {
        decode(|reg| {
            outb(0x70, reg | 0x80);
            inb(0x71)
        })
    }
}