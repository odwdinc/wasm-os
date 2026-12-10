#![no_std]
#![feature(alloc_error_handler)]

use core::panic::PanicInfo;

// Import host functions used in lib.rs
extern "C" {
    fn print(ptr: *const u8, len: i32);
    fn exit(code: i32);
    fn args_get(ptr: *mut u8, cap: i32) -> i32;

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
        // Get command-line arguments using args_get
        // First call to get size
        let arg_size = args_get(core::ptr::null_mut(), 0);
        
        // Default arguments: "doom" "-file" "doom1.wad"
        let mut default_used = true;
        let mut wad_name = b"doom1.wad";
        
        if arg_size > 0 {
            // Allocate buffer on stack (max 256 bytes for args)
            const MAX_ARGS_SIZE: usize = 256;
            let mut buffer = [0u8; MAX_ARGS_SIZE];
            let cap = if arg_size > MAX_ARGS_SIZE as i32 { 
                MAX_ARGS_SIZE as i32 
            } else { 
                arg_size 
            };
            
            let actual_size = args_get(buffer.as_mut_ptr(), cap);
            if actual_size > 0 {
                // Try to parse arguments
                let mut args: [&[u8]; 4] = [b"doom", b"-file", b"doom1.wad", b""];
                let mut arg_count = 3; // doom, -file, doom1.wad
                
                // Simple parser: look for .wad extension
                let mut i = 0;
                while i < actual_size as usize && i < MAX_ARGS_SIZE {
                    // Skip whitespace
                    while i < actual_size as usize && buffer[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    
                    if i >= actual_size as usize {
                        break;
                    }
                    
                    let start = i;
                    // Find end of token
                    while i < actual_size as usize && !buffer[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    
                    let token = &buffer[start..i];
                    if !token.is_empty() {
                        // Check if it's a WAD file
                        if token.len() >= 4 && &token[token.len()-4..] == b".wad" {
                            // We can't change args array elements, so we'll create new array
                            let custom_args: [&[u8]; 4] = [b"doom", b"-file", token, b""];
                            set_doom_args(&custom_args, 3);
                            default_used = false;
                            break;
                        }
                    }
                }
                
                if !default_used {
                    set_doom_args(&args, arg_count);
                }
            }
        }
        
        if default_used {
            // Use default arguments
            let args: [&[u8]; 4] = [b"doom", b"-file", b"doom1.wad", b""];
            set_doom_args(&args, 3);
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
        core::ptr::copy_nonoverlapping(arg.as_ptr(), ARGS_BUF.as_mut_ptr().add(offset), arg.len());
        ARGS_BUF[offset + arg.len()] = 0;
        ARGV_PTRS[i] = ARGS_BUF.as_ptr().add(offset);
        offset += arg.len() + 1;
    }
    ARGV_PTRS[count] = core::ptr::null();
    wasm_set_args(count as i32, ARGV_PTRS.as_ptr());
}