#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use ufmt::uWrite;

use rgy::{Config, Key, Stream, VRAM_HEIGHT, VRAM_WIDTH};

use core::panic::PanicInfo;

// E2 Sprint 3: the pure stdctl→gb joypad-bit mapping (host-side tested via
// `wasm-test/tests/gb_padmap.rs`).
mod padmap;
use padmap::{to_gb_held, BIT_A, BIT_B, BIT_DOWN, BIT_LEFT, BIT_RIGHT,
             BIT_SELECT, BIT_START, BIT_UP};

// ── Debug printing ────────────────────────────────────────────────────────────
// Same `ufmt`-backed `print` path as `nes-wasm`, so both emulators report on
// one serial line format.

struct Printer;

impl uWrite for Printer {
    type Error = core::convert::Infallible;

    fn write_str(&mut self, s: &str) -> Result<(), Self::Error> {
        unsafe { print(s.as_ptr() as i32, s.len() as i32); }
        Ok(())
    }
}

macro_rules! dbg_printf {
    ($fmt:expr) => {
        {
            let mut writer = Printer;
            let _ = ufmt::uwrite!(writer, $fmt);
        }
    };
    ($fmt:expr, $($args:expr),*) => {
        {
            let mut writer = Printer;
            let _ = ufmt::uwrite!(writer, $fmt, $($args),*);
        }
    };
}

// ── Host function imports ─────────────────────────────────────────────────────
extern "C" {
    fn fb_blit(ptr: i32, width: i32, height: i32);
    fn fb_blit_us() -> i64;
    fn sleep_ms(ms: i32);
    fn fs_size(name_ptr: i32, name_len: i32) -> i32;
    fn fs_read(name_ptr: i32, name_len: i32, buf_ptr: i32, buf_cap: i32) -> i32;
    fn print(ptr: i32, len: i32);
    fn gamepad_state() -> i32;
    fn uptime_ms() -> i32;
    fn wasm_opcount() -> i64;
    fn args_get(ptr: i32, cap: i32) -> i32;
    fn task_self() -> i32;
    fn input_focus(handle: i32) -> i32;
}

// ── Global allocator ──────────────────────────────────────────────────────────
#[global_allocator]
static ALLOC: wee_alloc::WeeAlloc = wee_alloc::WeeAlloc::INIT;

// ── Panic handler ─────────────────────────────────────────────────────────────
// Print the panic site before trapping so a failure localises in the kernel
// log instead of showing up only as "error: unreachable executed".
#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    if let Some(loc) = info.location() {
        dbg_printf!("[gb] PANIC at {}:{}:{}\n", loc.file(), loc.line(), loc.column());
    } else {
        dbg_printf!("[gb] PANIC (no location)\n");
    }
    core::arch::wasm32::unreachable()
}

// ── Joypad ────────────────────────────────────────────────────────────────────
//
// E2 Sprint 3: input is sourced from the **gamepad API**, not raw scancodes.
// `env.gamepad_state()` returns the held-button bitmask in the canonical
// `stdctl` layout (the same layer `nes-wasm` consumes); [`padmap`] translates
// it onto `rgy`'s bit indices.  The keyboard→gamepad bridge (focused-task
// routing hook) is what turns arrow/Z/X/Tab/Enter into those bits, so a single
// code path feeds every emulator in the epic.
//
// The state is sampled **once per presented frame** (the drain-once-per-frame
// discipline) — never inside `joypad_pressed`, which `rgy` calls several times
// per frame and would burn a host call per D-pad direction.  A bit present in
// the sample latches for `HOLD_FRAMES` frames; a bit the sample shows released
// clears immediately, so a held key never lags after release.

const HOLD_FRAMES: u8 = 6;

// ── Hardware ──────────────────────────────────────────────────────────────────

/// DMG refresh: 4 194 304 Hz ÷ 70 224 cycles/frame = 59.7275 fps →
/// 16.7426 ms/frame.  `sleep_ms` takes whole milliseconds, so the deadline
/// advances by `PACE_BUDGET_MS` and the remainder is carried in `pace_frac`
/// (the same accumulator `nes-wasm` uses for NTSC's 16.639 ms).
const PACE_BUDGET_MS: i32 = 16;
const PACE_BUDGET_FRAC: i32 = 743;

/// Print a timing/pixel report once every this many frames (~1 s at 60 fps).
const REPORT_FRAMES: u32 = 60;

struct Hardware {
    /// 160×144 pixels packed as little-endian u32 `0x00RRGGBB`, row-major with
    /// `VRAM_WIDTH` as the stride — the layout `env.fb_blit` expects.
    display: Vec<u32>,

    /// Frames presented so far.
    frame: u32,
    /// `vram_update` call count (should be `VRAM_HEIGHT` per presented frame).
    vu_calls: u32,

    /// Per-key press latch: frames remaining before the key stops being
    /// reported, and the bitmask of keys currently reported as held.
    latch: [u8; 8],
    held: u8,

    // Frame pacing.
    next_frame_ms: i32,
    pace_frac: i32,

    // Report deltas.
    last_report_frame: u32,
    last_report_ms: i32,
    last_ops: i64,
    last_blit_us: i64,
    last_vu: u32,
}

impl Hardware {
    fn new() -> Self {
        let now = unsafe { uptime_ms() };
        Hardware {
            display: alloc::vec![0u32; VRAM_HEIGHT * VRAM_WIDTH],
            frame: 0,
            vu_calls: 0,
            latch: [0; 8],
            held: 0,
            next_frame_ms: now + PACE_BUDGET_MS + 1,
            pace_frac: 0,
            last_report_frame: 0,
            last_report_ms: now,
            last_ops: unsafe { wasm_opcount() },
            last_blit_us: unsafe { fb_blit_us() },
            last_vu: 0,
        }
    }

    /// Called by `rgy` after the last scanline of a frame: push the completed
    /// buffer to the kernel framebuffer, poll input, then pace to 59.7 fps.
    fn present(&mut self) {
        self.frame = self.frame.wrapping_add(1);

        self.poll_input();

        unsafe {
            // (ptr, width, height) — `VRAM_WIDTH` is the row stride and
            // `VRAM_HEIGHT` the row count.  Swapping them transposes the
            // picture, which is what the pre-fix build did.
            fb_blit(
                self.display.as_ptr() as i32,
                VRAM_WIDTH as i32,
                VRAM_HEIGHT as i32,
            );
        }

        self.pace();
        self.report();
    }

    /// Sample the gamepad API once per frame and refresh the held bitmask.
    ///
    /// One `gamepad_state()` host call per *presented* frame.  A bit present
    /// in the sample is latched for `HOLD_FRAMES` frames so a press is still
    /// visible to `joypad_pressed`'s several in-frame reads; a bit the sample
    /// shows released clears right away (no release lag).
    fn poll_input(&mut self) {
        let sample = unsafe { gamepad_state() } as u32;
        let now = to_gb_held(sample);
        for i in 0..8u8 {
            if now & (1u8 << i) != 0 {
                self.latch[i as usize] = HOLD_FRAMES;
            } else {
                self.latch[i as usize] = 0;
            }
        }
        self.held = now;
    }

    /// Sleep out the remainder of the frame budget, or hand the scheduler a
    /// turn when behind.  `host_sleep_ms` switches fibers either way, so this
    /// is exactly one yield per frame.
    ///
    /// NOTE: pacing only takes effect for tasks the *scheduler* runs.  The
    /// shell's synchronous `run` command resumes a yielded task immediately
    /// (`commands/run.rs` treats yields as no-ops), so under `run gb.wasm`
    /// this is inert and the emulator runs at its natural speed.
    fn pace(&mut self) {
        let now = unsafe { uptime_ms() };
        if now < self.next_frame_ms {
            unsafe { sleep_ms(self.next_frame_ms - now) };
        } else {
            unsafe { sleep_ms(0) };
        }

        self.next_frame_ms += PACE_BUDGET_MS;
        self.pace_frac += PACE_BUDGET_FRAC;
        if self.pace_frac >= 1000 {
            self.next_frame_ms += 1;
            self.pace_frac -= 1000;
        }
    }

    /// One-line timing + pixel report, NES-style.  `nz` is the non-black pixel
    /// count and `cks` an FNV-1a hash of the frame — together they prove the
    /// picture is actually changing and give a regression value to pin.
    fn report(&mut self) {
        let prev = self.last_report_frame;
        if self.frame.wrapping_sub(prev) < REPORT_FRAMES {
            return;
        }
        self.last_report_frame = self.frame;

        let now = unsafe { uptime_ms() };
        let elapsed = now.wrapping_sub(self.last_report_ms);
        let frames = self.frame.wrapping_sub(prev) as i32;
        let ms_per_frame = if frames > 0 { elapsed / frames } else { 0 };
        self.last_report_ms = now;

        let ops_now = unsafe { wasm_opcount() };
        let ops_delta = ops_now.wrapping_sub(self.last_ops);
        self.last_ops = ops_now;
        let ops_per_frame = if frames > 0 { ops_delta / frames as i64 } else { 0 };
        let ops_per_sec = if elapsed > 0 { ops_delta * 1000 / elapsed as i64 } else { 0 };

        let blit_now = unsafe { fb_blit_us() };
        let blit_per_frame = (blit_now.wrapping_sub(self.last_blit_us)) / frames as i64;
        self.last_blit_us = blit_now;

        let vu_delta = self.vu_calls.wrapping_sub(self.last_vu);
        self.last_vu = self.vu_calls;
        let vu_per_frame = vu_delta / frames as u32;

        let (nz, cks) = checksum(&self.display);

        dbg_printf!(
            "[gb] frame={} ms/frame={} ops/frame={} ops/sec={} blit={}us/f vu/f={} nz={} cks={:08x}\n",
            self.frame, ms_per_frame,
            ops_per_frame as i32, ops_per_sec as i32, blit_per_frame as i32,
            vu_per_frame, nz, cks
        );
    }
}

/// FNV-1a (32-bit) over the little-endian bytes of every pixel, plus the
/// non-black pixel count.  Same formula as `nes-wasm`'s golden-frame check.
fn checksum(buf: &[u32]) -> (u32, u32) {
    let mut cks: u32 = 0x811c_9dc5;
    let mut nz: u32 = 0;
    for &p in buf {
        if p != 0 {
            nz += 1;
        }
        for i in 0..4 {
            cks ^= (p >> (i * 8)) & 0xff;
            cks = cks.wrapping_mul(0x0100_0193);
        }
    }
    (nz, cks)
}

impl rgy::Hardware for Hardware {
    /// Called once per rendered scanline with `ly` = 0..143 and a
    /// `VRAM_WIDTH`-long row of `0x00RRGGBB` pixels.
    fn vram_update(&mut self, line: usize, buffer: &[u32]) {
        self.vu_calls = self.vu_calls.wrapping_add(1);
        let start = line * VRAM_WIDTH;
        if buffer.len() >= VRAM_WIDTH && start + VRAM_WIDTH <= self.display.len() {
            self.display[start..start + VRAM_WIDTH].copy_from_slice(buffer);
        }

        // The buffer is only complete after the *last* scanline.  The pre-fix
        // build blitted at line 0, i.e. before this frame was drawn, which
        // pushed the previous frame and lagged a frame behind.
        if line + 1 == VRAM_HEIGHT {
            self.present();
        }
    }

    fn joypad_pressed(&mut self, key: Key) -> bool {
        let bit = match key {
            Key::Right => BIT_RIGHT,
            Key::Down => BIT_DOWN,
            Key::Left => BIT_LEFT,
            Key::Up => BIT_UP,
            Key::A => BIT_A,
            Key::B => BIT_B,
            Key::Select => BIT_SELECT,
            Key::Start => BIT_START,
        };
        self.held & (1u8 << bit) != 0
    }

    fn sound_play(&mut self, _stream: Box<dyn Stream>) {
        // No audio device.  `rgy` calls this exactly once, from `Apu::new`.
    }

    /// Microseconds since boot, as `rgy` documents.
    ///
    /// This is the unit that broke the pre-fix build: it returned
    /// `uptime_ms()`, so `rgy`'s token bucket (`refill_interval` 20 000 µs)
    /// saw a "20 second" refill window and `FreqControl::adjust` spun inside
    /// `System::poll` without ever reaching the GPU.  Frame pacing is done
    /// explicitly in `pace()` instead — `main` runs with `native_speed`.
    fn clock(&mut self) -> u64 {
        (unsafe { uptime_ms() } as u64) * 1000
    }

    fn send_byte(&mut self, _b: u8) {
        // No serial device.
    }

    fn recv_byte(&mut self) -> Option<u8> {
        None
    }

    fn sched(&mut self) -> bool {
        // Called once per emulated instruction — must stay a bare `true`.
        // (The pre-fix build routed a debugger through here that printed to
        // serial on every decode.)
        true
    }

    /// Cartridge save RAM, sized by the caller.
    ///
    /// `rgy`'s MBC3 indexes this buffer at `bank * 0x2000 + offset` for every
    /// 0xa000–0xbfff read, so it must be at least `size` bytes even when there
    /// is no persistent storage behind it — an empty vec traps on the game's
    /// first SRAM read (the title screen checks for a save file).
    fn load_ram(&mut self, size: usize) -> Vec<u8> {
        alloc::vec![0u8; size]
    }

    fn save_ram(&mut self, _ram: &[u8]) {
        // No battery-backed save RAM.
    }
}

// ── ROM loading ───────────────────────────────────────────────────────────────

/// Read `<name>` from the FAT root.  A Game Boy cartridge is at least 32 KiB
/// and the header (title, mapper, checksums) lives at 0x0100–0x014F, so
/// anything shorter than the header end is not a ROM.
fn load_rom(name: &[u8]) -> Option<Vec<u8>> {
    let size = unsafe { fs_size(name.as_ptr() as i32, name.len() as i32) };
    if size < 0x150 {
        dbg_printf!("[gb] fs_size = {}\n", size);
        return None;
    }
    let size = size as usize;

    let mut rom = Vec::with_capacity(size);
    // SAFETY: `fs_read` below fills every byte before `rom` is used, and the
    // length is bounded by the FAT file size.
    unsafe { rom.set_len(size) };

    let read = unsafe {
        fs_read(
            name.as_ptr() as i32,
            name.len() as i32,
            rom.as_mut_ptr() as i32,
            size as i32,
        )
    };
    if read as usize != size {
        dbg_printf!("[gb] fs_read returned {} of {}\n", read, size);
        return None;
    }

    Some(rom)
}

/// Print the cartridge title (0x0134, 11 bytes) with non-printables blanked.
fn print_title(rom: &[u8]) {
    let title = &rom[0x134..0x13f];
    let mut buf = [0u8; 11];
    for (i, &b) in title.iter().enumerate() {
        buf[i] = if (0x20..0x7f).contains(&b) { b } else { b' ' };
    }
    if let Ok(s) = core::str::from_utf8(&buf) {
        dbg_printf!("[gb] title='{}'\n", s.trim_end());
    }
}

/// `task-run gb.wasm keyboard` — focus the Game Boy task itself so the kernel's
/// keyboard router drives the gamepad API even without the window manager
/// (standalone play; the same convention `nes-wasm` and `doom` use).  Without
/// the arg the WM manages focus (click the gb window).  Ctrl+C still kills the
/// task (the router never routes it), and focus auto-clears when the task dies.
/// A no-op under the synchronous `run` context (`task_self` returns -10 there
/// — no routing exists anyway).
fn enable_keyboard_mode() {
    let mut buf = [0u8; 128];
    let n = unsafe { args_get(buf.as_mut_ptr() as i32, buf.len() as i32) };
    // `host_args_get` returns the stored length without copying when the
    // caller's buffer is too small, so a length beyond the buffer means "no
    // usable args" rather than a truncated copy (the doom convention).
    if n <= 0 || n as usize > buf.len() {
        return;
    }
    let args = &buf[..n as usize];
    // args are null-separated (kernel `set_args`); look for the mode token.
    if !args.split(|&b| b == 0).any(|a| a == b"keyboard") {
        return;
    }
    let self_handle = unsafe { task_self() };
    if self_handle >= 0 {
        unsafe { input_focus(self_handle) };
    }
}

// ── Entry point ───────────────────────────────────────────────────────────────
#[no_mangle]
pub extern "C" fn main() {
    dbg_printf!("[gb] starting\n");

    enable_keyboard_mode();

    const NAME: &[u8] = b"game.gb";
    let rom = match load_rom(NAME) {
        Some(r) => r,
        None => {
            dbg_printf!("[gb] load_rom failed: need game.gb on the FAT root\n");
            return;
        }
    };
    print_title(&rom);
    dbg_printf!("[gb] ROM loaded: {} bytes\n", rom.len() as i32);

    // Run flat out and pace to the DMG refresh rate in `Hardware::pace`.
    //
    // `rgy`'s built-in limiter (`FreqControl`, driven by `Hardware::clock`)
    // cannot work here: the kernel only exposes a millisecond clock, so its
    // 20 µs token bucket degenerates into a busy-spin that never yields.
    // `native_speed` skips it entirely — the same shape as `nes-wasm`, which
    // runs unrestricted and paces with `sleep_ms`.
    let cfg = Config::new().native_speed(true);

    let hw = Hardware::new();
    dbg_printf!("[gb] running (keys: arrows=d-pad, Z=A, X=B, Enter=Start, Tab=Select)\n");

    // `run`, not `run_debug`: the debugger's `on_decode` hook fires per
    // instruction and printed to serial each time.
    rgy::run(cfg, &rom, hw);
}