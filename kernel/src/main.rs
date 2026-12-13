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
// FPU / SSE bring-up
// ---------------------------------------------------------------------------

/// Enable the SSE/SSE2 unit so JIT-compiled floating-point code can run.
///
/// `bootloader` hands us long mode with the CPU feature bits still in their
/// reset state, so *every* SSE instruction faults with **#UD (vec 6)**.
/// Nothing in the kernel touched floating point before — the NES and Game Boy
/// emulators are integer-only, and the JIT's f32/f64 paths were simply never
/// exercised — so this went unnoticed until DOOM.  Its `FixedDiv` (m_fixed.c)
/// is the first float code any module runs, and it died on the very first
/// `cvtsi2sd` the JIT emitted:
///
///     [EXCEPTION] vec=6 ec=0x0 rip=<JIT_BUF+0x1037d1>
///
/// `vec=6` is #UD, not #GP (#GP is 13) — the stub table in
/// `interrupts/handlers.rs` labels it `// #UD undefined opcode`.  The emitted
/// bytes (`F2 0F 2A C0`, `cvtsi2sd xmm0, eax`) are valid SSE2; the fault was
/// the CPU refusing to execute them.
///
/// **What was actually missing is CR4, not CR0.**  The boot log above shows
/// cr0 = 0x80010011 both before and after: PE/ET/WP/PG only, so EM ("no math
/// coprocessor"), TS and MP were *already* clear.  cr4 goes 0x20 (PSE) →
/// 0x620, i.e. the two bits that matter are **OSFXSR** (enables FXSAVE/FXRSTOR
/// and the SSE register state) and **OSXMMEXCPT** (lets SIMD FP exceptions
/// deliver as #XM instead of being masked).  The CR0 masking below is kept
/// because Linux clears the same trio in `arch/x86/kernel/head_64.S` and it is
/// free, but do not attribute the fix to it.
///
/// XCR0 is left alone — CR4.OSXSAVE stays clear, so the extended-state bitmap
/// is not consulted.
unsafe fn enable_sse() {
    let read_cr0: u64;
    let read_cr4: u64;
    core::arch::asm!("mov {:r}, cr0", out(reg) read_cr0,
                     options(nomem, nostack, preserves_flags));
    core::arch::asm!("mov {:r}, cr4", out(reg) read_cr4,
                     options(nomem, nostack, preserves_flags));
    println!("[sse] before: cr0={:#x} cr4={:#x}", read_cr0, read_cr4);

    const CR0_MP: u64 = 1 << 1;
    const CR0_EM: u64 = 1 << 2;
    const CR0_TS: u64 = 1 << 3;
    core::arch::asm!("mov cr0, {:r}",
                     in(reg) read_cr0 & !(CR0_MP | CR0_EM | CR0_TS),
                     options(nomem, nostack));

    const CR4_OSFXSR: u64 = 1 << 9;
    const CR4_OSXMMEXCPT: u64 = 1 << 10;
    core::arch::asm!("mov cr4, {:r}",
                     in(reg) read_cr4 | CR4_OSFXSR | CR4_OSXMMEXCPT,
                     options(nomem, nostack));

    let after_cr0: u64;
    let after_cr4: u64;
    core::arch::asm!("mov {:r}, cr0", out(reg) after_cr0,
                     options(nomem, nostack, preserves_flags));
    core::arch::asm!("mov {:r}, cr4", out(reg) after_cr4,
                     options(nomem, nostack, preserves_flags));
    println!("[sse] after:  cr0={:#x} cr4={:#x}", after_cr0, after_cr4);
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn kernel_main(boot_info: &'static mut BootInfo) -> ! {
    // Must precede any code path that could reach JIT-compiled float ops.
    unsafe { enable_sse() };
    // E1 finding #1: CPUID-probe SSE4.1/4.2 so the JIT can reject (not #UD)
    // the rounding/popcnt arms on a CPU that lacks them.  No CR4 dependency,
    // but must precede any compile_jit — this runs first, ahead of engine init.
    unsafe { crate::jit::check_cpu_features() };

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
    // E3: SB16 DMA buffer — find a Usable region entirely below the 16 MiB
    // ISA-DMA limit (QEMU's i8257 never registers page-high registers, so DMA
    // addresses are hard-capped at 24 bits).  Prefer a region at or above 1 MiB;
    // conventional memory below that may hold BIOS/firmware data the map does
    // not model.  0 → playback disabled (no suitable region).
    {
        use bootloader_api::info::MemoryRegionKind;
        let mut low = 0u64;
        for r in boot_info.memory_regions.iter() {
            if r.kind == MemoryRegionKind::Usable
                && r.start >= 0x10_0000 && r.end <= 0x100_0000
                && (r.end - r.start) >= 4096
            {
                let phys = (r.start + 4095) & !4095;
                if phys + 4096 <= r.end { low = phys; break; }
            }
        }
        crate::drivers::sb16::set_dma_low_phys(low);
        println!("[audio] dma low buffer phys={:#x}", low);
    }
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
    // Serial first, VGA second: a panic raised while `WRITER` is held (any
    // panic inside `vga::_print`/`draw_text`/`blit_*`, or a panic handler
    // invoked from there) would otherwise re-enter the same spinlock in
    // `println!` and hang silently — no message, no stop, just a quiet
    // guest.  The raw serial path bypasses the lock entirely.
    crate::drivers::serial::write_str("KERNEL PANIC: ");
    crate::drivers::serial::write_str(
        &alloc::format!("{:?}\n", info.location().map(|l| (l.file(), l.line()))));
    println!("KERNEL PANIC: {}", info);
    loop {}
}
