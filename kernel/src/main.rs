#![no_std]
#![no_main]

extern crate alloc;

mod drivers;
mod fs;
mod interrupts;
mod jit;
mod memory;
mod scheduler;
mod shell;
mod vga;
mod wasm;

use bootloader_api::{entry_point, BootInfo, BootloaderConfig};
use core::panic::PanicInfo;

const BOOTLOADER_CONFIG: BootloaderConfig = {
    let mut c = BootloaderConfig::new_default();
    // Stack budget (worst case — no NRVO through Result/map_err/? chain).
    // Sizes assume MAX_LOCALS=128; the frames array is heap-boxed
    // (interp.rs `frames: Box<[Frame]>`) and excluded from these figures.
    //   Interpreter::new() frame : ~110 KiB (Self) + ~110 KiB (Result<Self,E> return slot)
    //                              + ~25 KiB (parse locals) = ~245 KiB
    //   spawn() frame            : ~110 KiB (Result<_,E1>) + ~110 KiB (after map_err)
    //                              + ~110 KiB (interp local) + ~4 KiB (host_fns) = ~334 KiB
    //   Rest of kernel call chain: ~20 KiB  →  ~600 KiB peak; 3072 KiB ≈ 5× margin.
    c.kernel_stack_size = 3072 * 1024;
    // Map all physical memory at a dynamic virtual address so the kernel can
    // walk page tables for accurate virtual→physical translation (needed for
    // virtio DMA ring setup).
    c.mappings.physical_memory = Some(bootloader_api::config::Mapping::Dynamic);
    c
};

entry_point!(kernel_main, config = &BOOTLOADER_CONFIG);

// ---------------------------------------------------------------------------
// Macros
// ---------------------------------------------------------------------------

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {{
        $crate::vga::_print(format_args!($($arg)*));
        $crate::drivers::serial::_print(format_args!($($arg)*));
    }};
}

#[macro_export]
macro_rules! println {
    () => {
        $crate::print!("\n")
    };
    ($($arg:tt)*) => {{
        $crate::print!($($arg)*);
        $crate::print!("\n");
    }};
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn kernel_main(boot_info: &'static mut BootInfo) -> ! {
    fs::init();
    drivers::serial::init();
    interrupts::init();
    wasm::engine::init_host_fns();

    if let Some(fb) = boot_info.framebuffer.as_mut() {
        let info = fb.info();
        let buf = fb.buffer_mut();
        vga::init(buf, info);
    }
    println!("vga::init - framebuffer");

    // PS/2 mouse: enable the aux port and packet reporting.  Must run after
    // vga::init (the cursor is centred from the framebuffer dims) and after
    // interrupts::init (the IRQ12 attribution gate must be live).
    match drivers::mouse::init() {
        Some(id) => println!("[mouse] aux device present (id {:#04x})", id),
        None     => println!("[mouse] not detected (no aux device / no ack)"),
    }

    // Initialise physical-address translation for virtio DMA ring setup.
    // The bootloader maps all physical memory at a dynamic virtual offset;
    // we use that to walk the hardware page tables for accurate virt→phys.
    let phys_mem_off = match boot_info.physical_memory_offset.into_option() {
        Some(off) => {
            println!("[mem] phys_mem_offset=0x{:x}", off);
            off
        }
        None => {
            println!("[mem] FATAL: physical_memory_offset not provided by bootloader");
            loop {}
        }
    };
    println!("memory::init");
    memory::init(phys_mem_off);
    // Mark JIT buffer pages executable now that page-table walking is available.
    // Must be after memory::init() (find_pte needs the phys_mem_offset) and
    // before scheduler::run() (JIT'd fn ptrs may be called from tasks).
    jit::make_jit_executable();
    println!("jit: code buffer base={:#x} size={} KiB",
        crate::jit::jit_buf_base(),
        crate::jit::JIT_BUF_SIZE / 1024);
    // Calibrate RDTSC against one PIT tick for sub-ms uptime_ms() accuracy.
    drivers::pit::calibrate_tsc();
    println!("pit: TSC calibrated ({} MHz)", drivers::pit::tsc_mhz());
    // Mount the FAT volume over virtio-blk.  Without a mounted volume the
    // in-memory file table stays empty.
    if let Some(blk) = drivers::virtio_blk::VirtioBlk::try_init() {
        if fs::fat::mount_virtio(blk) {
            println!("virtio-blk: FAT volume mounted");
            true
        } else {
            println!("virtio-blk: FAT mount failed");
            false
        }
    } else {
        false
    };

    // Populate the in-memory file table from the mounted FAT volume so that
    // the wasm engine can call `fs::find_file` with a `'static` slice.
    fs::load_fat_files_to_table();

    if drivers::netstack::try_init_network() {
        // Spin-poll until DHCP binds (QEMU user-net responds in <1 ms).
        // This keeps the boot log clean — IP appears before the shell prompt.
         for _ in 0..100_000 {
            let bound = drivers::netstack::with_network(|s| {
                s.poll();
                s.is_dhcp_bound()
            });
            if bound == Some(true) { break; }
         }
        println!("network: initialized");
    } else {
        println!("network: not available (no virtio-net device)");
    }


    println!("Type 'help' for commands.");
    scheduler::run();
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("KERNEL PANIC: {}", info);
    loop {}
}
