#![no_std]
extern crate alloc;
mod debug;
use alloc::vec::Vec;
use alloc::vec;
use alloc::boxed::Box;
use alloc::string::String;
use rgy::{Config, Key, Stream, VRAM_HEIGHT, VRAM_WIDTH};
use crate::debug::Debugger;
use core::panic::PanicInfo;
use core::fmt::Write;

// ── Host function imports ─────────────────────────────────────────────────────
extern "C" {
    fn fb_blit(ptr: i32, width: i32, height: i32);
    fn sleep_ms(ms: i32);
    fn fs_size(name_ptr: i32, name_len: i32) -> i32;
    fn fs_read(name_ptr: i32, name_len: i32, buf_ptr: i32, buf_cap: i32) -> i32;
    fn print(ptr: i32, len: i32);
    fn print_int(n: i32);
    fn uptime_ms() -> i32;
    fn wasm_opcount() -> i64;
}

macro_rules! dbg_print {
    ($s:expr) => {
        unsafe { print($s.as_ptr() as i32, $s.len() as i32); }
    };
}
macro_rules! dbg_int {
    ($n:expr) => {
        unsafe { print_int($n as i32); }
    };
}

// ── Global allocator ──────────────────────────────────────────────────────────
#[global_allocator]
static ALLOC: wee_alloc::WeeAlloc = wee_alloc::WeeAlloc::INIT;

// ── Panic handler ─────────────────────────────────────────────────────────────
#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    dbg_print!("!!! PANIC !!!\n");
    
    if let Some(loc) = info.location() {
        dbg_print!("  Location: ");
        dbg_print!(loc.file());
        dbg_print!(":");
        unsafe { print_int(loc.line() as i32); }
        dbg_print!(":");
        unsafe { print_int(loc.column() as i32); }
        dbg_print!("\n");
        
        // Specific check for wee_alloc allocation failure
        if loc.file().contains("alloc.rs") && loc.line() == 573 {
            dbg_print!("  >>> This is a wee_alloc allocation failure! <<<\n");
            dbg_print!("  Possible causes:\n");
            dbg_print!("    1. Out of memory (WASM memory limit exceeded)\n");
            dbg_print!("    2. Requested allocation size is too large\n");
            dbg_print!("    3. Memory fragmentation\n");
            dbg_print!("    4. Double free or memory corruption\n");
        }
    }
    
    dbg_print!("  Message: ");
    
    // Check payload for specific types first
    let payload = info.payload();
    if let Some(layout) = payload.downcast_ref::<core::alloc::Layout>() {
        dbg_print!("Out of memory! Requested size: ");
        unsafe { print_int(layout.size() as i32); }
        dbg_print!(" bytes, align: ");
        unsafe { print_int(layout.align() as i32); }
    } else if let Some(s) = payload.downcast_ref::<&str>() {
        dbg_print!(s);
    } else if let Some(s) = payload.downcast_ref::<String>() {
        dbg_print!(s.as_str());
    } else {
        // Try to get as string from PanicMessage
        if let Some(msg_str) = info.message().as_str() {
            dbg_print!(msg_str);
        } else {
            dbg_print!("(formatted message - cannot display without fmt)");
        }
    }
    
    dbg_print!("\n");
    dbg_print!("  Aborting...\n");
    core::arch::wasm32::unreachable()
}

// Simple writer for formatting
struct DbgWriter;

impl core::fmt::Write for DbgWriter {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        dbg_print!(s);
        Ok(())
    }
}

struct Hardware {
    display: Vec<Vec<u32>>,
}

impl Hardware {
    fn new() -> Self {
        // Create a frame buffer with the size VRAM_WIDTH * VRAM_HEIGHT.
        let display = vec![vec![0u32; VRAM_HEIGHT]; VRAM_WIDTH];

        Self { display }
    }
}

impl rgy::Hardware for Hardware {
    fn vram_update(&mut self, line: usize, buffer: &[u32]) {
        // `line` corresponds to the y coordinate.
        let y = line;

        for (x, col) in buffer.iter().enumerate() {
            self.display[x][y] = *col;
        }
        if y == 0 {
            unsafe {
                fb_blit(self.display.as_ptr() as i32, VRAM_HEIGHT.try_into().unwrap(), VRAM_WIDTH.try_into().unwrap());
            }
        }
    }

    fn joypad_pressed(&mut self, key: Key) -> bool {
        // Read a keyboard device and check if the `key` is pressed or not.
        // dbg_print!("[gb] Check if {:?} is pressed\n", key);
        false
    }

    fn sound_play(&mut self, _stream: Box<dyn Stream>) {
        // Play the wave provided `Stream`.
    }

    fn clock(&mut self) -> u64 {
    	let mut last_report_time: i32  = unsafe { uptime_ms() };
        last_report_time as u64
    }

    fn send_byte(&mut self, _b: u8) {
        // Send a byte to a serial port.
    }

    fn recv_byte(&mut self) -> Option<u8> {
        // Try to read a byte from a serial port.
        None
    }

    fn sched(&mut self) -> bool {
        // `true` to continue, `false` to stop the emulator.
        // Yield to the cooperative scheduler so the shell and network stack
        // stay responsive between frames.
        unsafe { sleep_ms(0); }
        true
    }

    fn load_ram(&mut self, size: usize) -> Vec<u8> {
        // Return save data.
        vec![0; size]
    }

    fn save_ram(&mut self, _ram: &[u8]) {
        // Store save data.
    }
}

// ── ROM loading ───────────────────────────────────────────────────────────────
fn load_rom( name: &[u8]) -> Option<Vec<u8>> {
    let size = unsafe {
        fs_size(name.as_ptr() as i32, name.len() as i32)
    };
    if size < 16 { return None; }

    let mut rom = Vec::with_capacity(size as usize);
    unsafe { rom.set_len(size as usize); }

    let read = unsafe {
        fs_read(
            name.as_ptr() as i32,
            name.len() as i32,
            rom.as_mut_ptr() as i32,
            size,
        )
    };
    if read != size { return None; }
    let read = unsafe {
        fs_read(
            name.as_ptr() as i32,
            name.len() as i32,
            rom.as_mut_ptr() as i32,
            size,
        )
    };
    if read != size { return None; }
    core::prelude::v1::Some(rom)
}

// ── Entry point ───────────────────────────────────────────────────────────────
#[no_mangle]
pub extern "C" fn main(){
	dbg_print!("[gb] starting\n");
    let cfg = Config::new();
    const NAME: &[u8] = b"game.gb";
    let rom = match load_rom(NAME) {
        Some(x) => x,
        None    => {
            dbg_print!("[gb] load_rom failed\n");
            return;
        }
    };
    dbg_print!("[gb] ROM loaded:");
    dbg_print!(NAME);
    dbg_print!("\n");
    // // Create the hardware instance.
    let hw = Hardware::new();
    dbg_print!("[gb] running\n");
    // rgy::run(cfg, &rom, hw);
    rgy::run_debug(cfg, &rom, hw, Debugger::new());
}