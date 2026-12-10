//! Block-device abstraction.
//!
//! Defines the [`BlockDevice`] trait (512-byte sector read/write).  The
//! static ramdisk implementation below is commented out: no boot-path code
//! uses it.

/// Sector size in bytes (standard 512-byte sectors).
pub const BLOCK_SIZE: usize = 512;
// Commented out with the Ramdisk section: only the ramdisk used it.
// /// Number of blocks in the static Ramdisk (128 KiB total).
// pub const RAMDISK_BLOCKS: usize = 256;

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// Trait for 512-byte sector storage devices.
pub trait BlockDevice {
    /// Read one 512-byte block at logical block address `lba` into `buf`.
    /// Returns `Err(())` if `lba` is out of range.
    fn read_block(&mut self, lba: u32, buf: &mut [u8; BLOCK_SIZE]) -> Result<(), ()>;

    /// Write one 512-byte block from `buf` to logical block address `lba`.
    /// Returns `Err(())` if `lba` is out of range.
    fn write_block(&mut self, lba: u32, buf: &[u8; BLOCK_SIZE]) -> Result<(), ()>;

    /// Total number of blocks on this device.
    /// No kernel code path calls this yet.
    #[allow(dead_code)]
    fn block_count(&self) -> u32;
}

// ---------------------------------------------------------------------------
// Ramdisk — commented out: no boot-path code uses this type; the FAT-side
// ramdisk backend (fs::fat::RamDisk) is commented out as well.
// ---------------------------------------------------------------------------
/*
static mut RAMDISK_DATA: [u8; BLOCK_SIZE * RAMDISK_BLOCKS] = [0u8; BLOCK_SIZE * RAMDISK_BLOCKS];

/// A zero-sized handle to the static ramdisk buffer.
/// No boot-path code uses this type; `fs::fat::RamDisk` is the FAT-side
/// ramdisk backend.
pub struct Ramdisk;

impl Ramdisk {}

impl BlockDevice for Ramdisk {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; BLOCK_SIZE]) -> Result<(), ()> {
        if lba as usize >= RAMDISK_BLOCKS {
            return Err(());
        }
        let offset = lba as usize * BLOCK_SIZE;
        unsafe {
            buf.copy_from_slice(&RAMDISK_DATA[offset..offset + BLOCK_SIZE]);
        }
        Ok(())
    }

    fn write_block(&mut self, lba: u32, buf: &[u8; BLOCK_SIZE]) -> Result<(), ()> {
        if lba as usize >= RAMDISK_BLOCKS {
            return Err(());
        }
        let offset = lba as usize * BLOCK_SIZE;
        unsafe {
            RAMDISK_DATA[offset..offset + BLOCK_SIZE].copy_from_slice(buf);
        }
        Ok(())
    }

    fn block_count(&self) -> u32 {
        RAMDISK_BLOCKS as u32
    }
}
*/
