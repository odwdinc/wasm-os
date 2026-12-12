#![no_std]
#![feature(alloc_error_handler)]

use core::panic::PanicInfo;

// Import host functions used in lib.rs
extern "C" {
    fn print(ptr: *const u8, len: i32);
    fn exit(code: i32);
    fn args_get(ptr: *mut u8, cap: i32) -> i32;
    fn task_self() -> i32;
    fn input_focus(handle: i32) -> i32;

    // DOOM C functions
    fn D_DoomMain();
    fn wasm_set_args(argc: i32, argv: *const *const u8);
}

// mod video;
// mod input;
// mod fs;
// mod timer;

// Simple panic handler
#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    unsafe {
        print(b"DOOM PANIC!\n".as_ptr(), 12);
        exit(1);
    }
    loop {}
}

// OOM handler
#[alloc_error_handler]
fn oom(_layout: core::alloc::Layout) -> ! {
    unsafe {
        print(b"Out of memory!\n".as_ptr(), 16);
        exit(1);
    }
    loop {}
}

// Global allocator using wee_alloc for WASM
#[global_allocator]
static ALLOC: wee_alloc::WeeAlloc = wee_alloc::WeeAlloc::INIT;

#[no_mangle]
pub extern "C" fn main() {
    unsafe {
        // Launch args are stored null-separated by the kernel's `set_args`,
        // so split on NUL (the same convention nes-wasm reads).
        const MAX_ARGS_SIZE: usize = 256;
        let mut buffer = [0u8; MAX_ARGS_SIZE];
        let arg_size = args_get(buffer.as_mut_ptr(), MAX_ARGS_SIZE as i32);
        // `host_args_get` returns the stored length without copying when the
        // caller's buffer is too small, so a length beyond the buffer means
        // "no usable args" rather than a truncated copy.
        let raw: &[u8] = if arg_size > 0 && (arg_size as usize) <= MAX_ARGS_SIZE {
            &buffer[..arg_size as usize]
        } else {
            &[]
        };
        // Build DOOM's argv.  `doom` is argv[0] and every launch token follows,
        // so DOOM's own `M_CheckParm` can read them (`-warp`, `-nomonsters`,
        // `-skill`, ...).  A `.wad` token becomes `-file <token>` — DOOM's
        // documented way to add a PWAD; with no token at all DOOM's
        // IdentifyVersion auto-detects the IWAD from the FAT root (shareware
        // refuses `-file` outright, which is why this is opt-in).
        let mut argv: [&[u8]; 8] = [b"doom"; 8];
        let mut count = 1usize;
        let mut keyboard_mode = false;
        for token in raw.split(|&b| b == 0) {
            if token.is_empty() {
                continue;
            }
            if token == b"keyboard" {
                keyboard_mode = true;
            }
            if count + 2 >= argv.len() {
                break;
            }
            if token.len() >= 4 && &token[token.len() - 4..] == b".wad" {
                argv[count] = b"-file";
                count += 1;
            }
            argv[count] = token;
            count += 1;
        }
        set_doom_args(&argv, count);

        // `task-run doom.wasm keyboard` — focus this task so the kernel's
        // keyboard router drives the gamepad API without the window manager
        // (standalone play; the same convention nes-wasm uses).  Under the WM
        // the window manager owns focus instead.  No-op in the synchronous
        // `run` context, where `task_self` returns -10.
        if keyboard_mode {
            let self_handle = task_self();
            if self_handle >= 0 {
                input_focus(self_handle);
            }
        }

        // Run DOOM (never returns)
        D_DoomMain();
    }
}

// Static storage for argv — avoids calling Z_Malloc before Z_Init.
static mut ARGS_BUF: [u8; 512] = [0u8; 512];
static mut ARGV_PTRS: [*const u8; 8] = [core::ptr::null(); 8];

unsafe fn set_doom_args(args: &[&[u8]], count: usize) {
    let mut offset = 0usize;
    for i in 0..count {
        let arg = args[i];
        core::ptr::copy_nonoverlapping(arg.as_ptr(), (*&raw mut ARGS_BUF).as_mut_ptr().add(offset), arg.len());
        ARGS_BUF[offset + arg.len()] = 0;
        ARGV_PTRS[i] = (*&raw const ARGS_BUF).as_ptr().add(offset);
        offset += arg.len() + 1;
    }
    ARGV_PTRS[count] = core::ptr::null();
    wasm_set_args(count as i32, (*&raw const ARGV_PTRS).as_ptr());
}