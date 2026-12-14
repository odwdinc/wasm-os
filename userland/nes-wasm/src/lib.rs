#![no_std]

extern crate alloc;
use ufmt::uWrite;
use alloc::vec::Vec;

use runes::cartridge::{BankType, Cartridge, MirrorType};
use runes::controller::{stdctl, InputPoller};
use runes::mapper::{Mapper, Mapper1, Mapper2, Mapper4, RefMapper};
use runes::memory::{CPUMemory, PPUMemory};
use runes::mos6502::CPU;
use runes::ppu::{PPU, Screen};
use runes::apu::{APU, Speaker};
use runes::utils;

// ── Global allocator ──────────────────────────────────────────────────────────
#[global_allocator]
static ALLOC: wee_alloc::WeeAlloc = wee_alloc::WeeAlloc::INIT;

// ── Panic handler ─────────────────────────────────────────────────────────────
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    // Previously this was a bare `unreachable()` which showed up in the kernel
    // log only as "error: unreachable executed" — useless for localisation.
    // Print the panic site first, then trap so the kernel still sees the failure.
    if let Some(loc) = info.location() {
        dbg_printf!("[nes] PANIC at {}:{}:{}\n", loc.file(), loc.line(), loc.column());
    } else {
        dbg_printf!("[nes] PANIC (no location)\n");
    }
    core::arch::wasm32::unreachable()
}

// ── Host function imports ─────────────────────────────────────────────────────
extern "C" {

    // E2 epic (Sprint 1): the gamepad host API — the NES controller reads
    // this instead of raw keys (the epic's design principle).  stdctl's bit
    // layout is identical to the API's, so poll() is the bitmask itself.
    fn gamepad_state() -> i32;
    // Keyboard mode (`task-run nes.wasm keyboard`): read the arg string and
    // focus this task so the kernel's keyboard router drives the gamepad API
    // even without the WM.
    fn args_get(ptr: i32, cap: i32) -> i32;
    fn task_self() -> i32;
    fn input_focus(handle: i32) -> i32;
    // E4 epic (Sprint 4): the window protocol's declare plane.  `win_present`
    // says whether a desktop exists; `win_open` self-attaches a surface at this
    // app's *native* size so the WM can discover it (`env.win_list`) instead of
    // matching names against a hardcoded table.
    fn win_present() -> i32;
    fn win_open(w: i32, h: i32) -> i32;

    fn fb_blit(ptr: i32, width: i32, height: i32);
    fn fb_blit_us() -> i64;
    fn fs_size(name_ptr: i32, name_len: i32) -> i32;
    fn fs_read(name_ptr: i32, name_len: i32, buf_ptr: i32, buf_cap: i32) -> i32;
    fn print(ptr: i32, len: i32);
    fn sleep_ms(ms: i32);
    fn uptime_ms() -> i32;
    fn wasm_opcount() -> i64;
    fn jit_miss_count() -> i64;
    fn func_call_count() -> i64;
}

// E3 epic (Sprint 4): the audio host API lives under its own wasm import
// module (`register_host("audio", …)` in the kernel; a plain `extern "C"`
// block imports under "env").  The import name is the symbol name, hence
// `play` — the same import gb-wasm uses.
#[link(wasm_import_module = "audio")]
extern "C" {
    /// `audio.play(ptr, len, rate)` — copy `len` little-endian i16 mono samples
    /// from linear memory into the kernel PCM ring; returns the count queued,
    /// or -1 for a bad pointer/length.
    fn play(ptr: i32, len: i32, rate: i32) -> i32;
}

struct Printer;

impl uWrite for Printer {
    type Error = core::convert::Infallible;

    fn write_str(&mut self, s: &str) -> Result<(), Self::Error> {
        unsafe { print(s.as_ptr() as i32, s.len() as i32); }
        Ok(())
    }
}

#[macro_export]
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

// ── NES palette (copied from runes/src/bin.rs) ────────────────────────────────
const RGB_COLORS: [u32; 64] = [
    0x666666, 0x002a88, 0x1412a7, 0x3b00a4, 0x5c007e, 0x6e0040, 0x6c0600,
    0x561d00, 0x333500, 0x0b4800, 0x005200, 0x004f08, 0x00404d, 0x000000,
    0x000000, 0x000000, 0xadadad, 0x155fd9, 0x4240ff, 0x7527fe, 0xa01acc,
    0xb71e7b, 0xb53120, 0x994e00, 0x6b6d00, 0x388700, 0x0c9300, 0x008f32,
    0x007c8d, 0x000000, 0x000000, 0x000000, 0xfffeff, 0x64b0ff, 0x9290ff,
    0xc676ff, 0xf36aff, 0xfe6ecc, 0xfe8170, 0xea9e22, 0xbcbe00, 0x88d800,
    0x5ce430, 0x45e082, 0x48cdde, 0x4f4f4f, 0x000000, 0x000000, 0xfffeff,
    0xc0dfff, 0xd3d2ff, 0xe8c8ff, 0xfbc2ff, 0xfec4ea, 0xfeccc5, 0xf7d8a5,
    0xe4e594, 0xcfef96, 0xbdf4ab, 0xb3f3cc, 0xb5ebf2, 0xb8b8b8, 0x000000,
    0x000000,
];


// ── WasmScreen ────────────────────────────────────────────────────────────────
// Pixel buffer: 256×240 u32 values packed as little-endian 0x00RRGGBB.
// fb_blit reads it as bytes [B, G, R, 0] per pixel.
struct WasmScreen {
    buf: Vec<u32>,
}

/// Incremented by `Screen::frame()` once per completed PPU frame.
/// The main loop spins until this changes, so frame boundaries are observed
/// without the emulator having to count cycles itself.
static mut FRAME_COUNT: u32 = 0;

// ── Golden frame checksum ─────────────────────────────────────────────────────
//
// A one-line regression assertion: at frame GOLDEN_FRAME the pixel buffer is
// hashed (FNV-1a over every pixel's bytes) and compared against values
// recorded from the *interpreter* build, which is the semantic reference.
// The Sprint 4/5 JIT bugs (br_table entry-0 dispatch, 64-bit cmp for i32)
// both diverged from frame 12 onward — this check catches that whole bug
// class immediately instead of after a debugging session.  See
// docs/jit_work.md §5.

/// Frame whose pixel stats serve as the golden regression value.
const GOLDEN_FRAME: u32 = 12;

/// Golden (non-black pixel count, FNV-1a checksum) at GOLDEN_FRAME.
/// Recorded 2026-12-09 from the JIT build whose frame-12 state (nz=32272)
/// matches the interpreter-verified reference bit-for-bit (docs/jit_work.md
/// §5); the checksum formula is new, the pixel content is the proven one.
const GOLDEN_NZ: u32 = 32272;
const GOLDEN_CKS: u32 = 0x17e7_0da5;

/// Stats captured inside `Screen::frame()` at GOLDEN_FRAME, read by the main
/// loop once it observes FRAME_COUNT == GOLDEN_FRAME.  Computed inside the
/// impl because `screen` is mutably borrowed by the PPU for its whole
/// lifetime (`&mut dyn Screen` has no downcast).
static mut GOLDEN_NZ_SEEN: u32 = 0;
static mut GOLDEN_CKS_SEEN: u32 = 0;

/// FNV-1a (32-bit) over the little-endian bytes of every pixel, plus the
/// non-black pixel count.  Only runs on the golden frame, so the per-frame
/// cost stays zero.
fn screen_checksum(buf: &[u32]) -> (u32, u32) {
    let mut cks: u32 = 0x811c_9dc5; // FNV offset basis
    let mut nz: u32 = 0;
    for &p in buf {
        if p != 0 { nz += 1; }
        for i in 0..4 {
            cks ^= (p >> (i * 8)) & 0xff;
            cks = cks.wrapping_mul(0x0100_0193);
        }
    }
    (nz, cks)
}

impl WasmScreen {
    fn new() -> Self {
        WasmScreen { buf: alloc::vec![0u32; 256 * 240] }
    }
}

impl Screen for WasmScreen {
    #[inline(always)]
    fn put(&mut self, x: u8, y: u8, color: u8) {
        if (y as usize) >= 240 || (x as usize) >= 256 {
            return;
        }
        let rgb = RGB_COLORS[(color & 0x3f) as usize];
        // Store as little-endian: byte0=B, byte1=G, byte2=R, byte3=0
        // u32 0x00RRGGBB in little-endian memory → [BB, GG, RR, 00]
        self.buf[y as usize * 256 + x as usize] = rgb;
    }

    fn render(&mut self) {
        // unsafe { r#yield(); }
    }

    fn frame(&mut self) {
        unsafe {
            fb_blit(self.buf.as_ptr() as i32, 256, 240);
            FRAME_COUNT = FRAME_COUNT.wrapping_add(1);
            // Capture the golden-frame stats before the main loop can observe
            // FRAME_COUNT (single-threaded: frame() completes inside the
            // tick() that bumps the counter the spin loop is watching).
            if FRAME_COUNT == GOLDEN_FRAME {
                let (nz, cks) = screen_checksum(&self.buf);
                GOLDEN_NZ_SEEN = nz;
                GOLDEN_CKS_SEEN = cks;
            }
        }
    }
}

// ── Audio (E3 epic, Sprint 4): APU → kernel PCM ring ──────────────────────────
//
// runes' 2A03 APU runs inside the bus tick: `Apu::tick()` queues one i16
// sample every CPU_FREQ/AUDIO_SAMPLE_FREQ ≈ 41 CPU cycles, at 44 100 Hz.
// The samples used to go to a `NoAudio` stub; they now land in a fixed
// `static mut` ring that the frame loop drains once per presented frame with
// a single `audio.play` host call — the drain-once-per-frame discipline
// gb-wasm uses for its APU stream.
//
// Why a static and not a speaker field: `APU::new` takes `&'a mut dyn
// Speaker` and the APU lives for the whole run, so the main loop cannot
// borrow the speaker back (the same reason `GOLDEN_*_SEEN` are statics —
// `&mut dyn Screen` has no downcast either).  Single-threaded (one task, one
// fiber), so the ring needs no synchronization.
//
// Sizing: one NTSC frame ≈ 29 780 CPU cycles ≈ 734 samples at 44.1 kHz, so
// 2048 samples is ~2.8 frames of headroom; a full ring drops new samples.
// The kernel's own ring is 8192 samples (≈186 ms) and drains at the rate the
// APU produces, so occupancy stays near zero in steady state.

const AUDIO_RING_SAMPLES: usize = 2048;

static mut AUDIO_RING: [i16; AUDIO_RING_SAMPLES] = [0; AUDIO_RING_SAMPLES];
static mut AUDIO_RING_LEN: usize = 0;

// TEMP DIAG (E3 Sprint 4 bring-up): where does the sample chain break?
// `q` = APU queue() calls, `d` = drain_audio() play() calls, `p` = samples
// the kernel accepted.  Reported in the 30-frame line; remove once the
// silence-after-first-transient question is answered.
static mut AUDIO_Q: u32 = 0;
static mut AUDIO_D: u32 = 0;
static mut AUDIO_P: u32 = 0;
/// Last 16 samples the APU queued — a window into the actual output
/// (constant DC vs quiet music vs full-scale) at report time.
static mut AUDIO_LAST16: [i16; 16] = [0; 16];
static mut AUDIO_LAST16_I: u32 = 0;

/// The runes `Speaker`: the APU's sample sink.  Queued samples accumulate in
/// `AUDIO_RING` until the frame loop drains them.
struct PcmSpeaker;

impl Speaker for PcmSpeaker {
    #[inline]
    fn queue(&mut self, sample: i16) {
        unsafe {
            AUDIO_Q += 1;
            let i = (*&raw mut AUDIO_LAST16_I) as usize;
            (*&raw mut AUDIO_LAST16)[i] = sample;
            (*&raw mut AUDIO_LAST16_I) = (i as u32 + 1) & 15;
            if AUDIO_RING_LEN < AUDIO_RING_SAMPLES {
                AUDIO_RING[AUDIO_RING_LEN] = sample;
                AUDIO_RING_LEN += 1;
            }
        }
    }
}

/// Drain the APU's queued samples into the kernel PCM ring — once per
/// presented frame, one `audio.play` host call.  No-op when the frame queued
/// nothing (e.g. before the first sample).  The rate is runes' own
/// `AUDIO_SAMPLE_FREQ`, so the pitch is exact by construction.
unsafe fn drain_audio() {
    let n = AUDIO_RING_LEN;
    if n == 0 {
        return;
    }
    let ptr = core::ptr::addr_of!(AUDIO_RING).cast::<i16>() as i32;
    let ret = play(ptr, n as i32, runes::apu::AUDIO_SAMPLE_FREQ as i32);
    AUDIO_RING_LEN = 0;
    AUDIO_D += 1;
    if ret > 0 {
        AUDIO_P += ret as u32;
    }
    if AUDIO_D <= 3 {
        dbg_printf!("[nes] drain#{} n={} ret={}\n", unsafe { AUDIO_D }, n as i32, ret);
    }
}

// ── GamepadPoller (E2 epic, Sprint 1) ─────────────────────────────────────────
//
// The NES controller, fed by the kernel's gamepad host API.  `stdctl`'s bit
// layout is *identical* to the API's canonical layout (A=1<<0, B=1<<1,
// SELECT=1<<2, START=1<<3, UP=1<<4, DOWN=1<<5, LEFT=1<<6, RIGHT=1<<7,
// NULL=0 — `kernel/src/wasm/gamepad.rs`), so `poll()` returns the bitmask
// itself: no per-app scancode table, no raw keys.  Input reaches the global
// gamepad state from the keyboard routing hook (the focused window), from
// injected `EV_GAMEPAD` events, or from a future gamepad driver — the
// emulator is source-agnostic.  `poll()` runs once per controller strobe
// (NES $4016), so it pumps the i8042 a couple of times per frame.
struct GamepadPoller;

impl InputPoller for GamepadPoller {
    fn poll(&self) -> u8 {
        unsafe { gamepad_state() as u8 }
    }
}

/// `task-run nes.wasm keyboard` — focus the NES task itself so the kernel's
/// keyboard router drives the gamepad API even without the window manager
/// (standalone play).  Without the arg the WM manages focus (click the NES
/// window).  Ctrl+C still kills the task (the router never routes it), and
/// focus auto-clears when the task dies.  A no-op under the synchronous `run`
/// context (`task_self` returns -10 there — no routing exists anyway).
fn enable_keyboard_mode() {
    let mut buf = [0u8; 128];
    let n = unsafe { args_get(buf.as_mut_ptr() as i32, buf.len() as i32) };
    if n <= 0 { return; }
    let args = &buf[..(n as usize).min(buf.len())];
    // args are null-separated (kernel `set_args`); look for the mode token.
    if !args.split(|&b| b == 0).any(|a| a == b"keyboard") { return; }
    let self_handle = unsafe { task_self() };
    if self_handle >= 0 {
        unsafe { input_focus(self_handle) };
    }
}

/// E4 epic (Sprint 4): declare this app's window to the desktop.
///
/// With a window server present, `win_open` self-attaches a surface at the
/// NES's native 256×240 and the WM discovers it by polling `env.win_list` — no
/// WM source edit needed to window an app.  **With no desktop it returns -1 and
/// this is a no-op**, so `task-run nes.wasm` keeps the plain global `fb_blit`
/// path byte-for-byte: the frame-12 golden checksum is unaffected either way.
fn declare_window() {
    const W: i32 = 256;
    const H: i32 = 240;
    if unsafe { win_present() } == 0 {
        return; // no window server — render to the framebuffer directly
    }
    let surf = unsafe { win_open(W, H) };
    if surf < 0 {
        // Pool full, or called from a context that cannot own a surface.  The
        // task keeps running; it just cannot render windowed.
        let msg = b"[nes] win_open failed, rendering globally\n";
        unsafe { print(msg.as_ptr() as i32, msg.len() as i32) };
    }
}

// ── SimpleCart (copied from runes/src/bin.rs) ─────────────────────────────────
struct SimpleCart {
    chr_rom: Vec<u8>,
    prg_rom: Vec<u8>,
    sram:    Vec<u8>,
    mirror_type: MirrorType,
}

impl SimpleCart {
    fn new(chr_rom: Vec<u8>, prg_rom: Vec<u8>, sram: Vec<u8>, mirror_type: MirrorType) -> Self {
        SimpleCart { chr_rom, prg_rom, sram, mirror_type }
    }
}

impl Cartridge for SimpleCart {
    fn get_size(&self, kind: BankType) -> usize {
        match kind {
            BankType::PrgRom => self.prg_rom.len(),
            BankType::ChrRom => self.chr_rom.len(),
            BankType::Sram   => self.sram.len(),
        }
    }

    fn get_bank<'a>(&self, base: usize, size: usize, kind: BankType) -> &'a [u8] {
        unsafe {
            &*((&(match kind {
                BankType::PrgRom => &self.prg_rom,
                BankType::ChrRom => &self.chr_rom,
                BankType::Sram   => &self.sram,
            })[base..base + size]) as *const [u8])
        }
    }

    fn get_bank_mut<'a>(&mut self, base: usize, size: usize, kind: BankType) -> &'a mut [u8] {
        unsafe {
            &mut *((&mut (match kind {
                BankType::PrgRom => &mut self.prg_rom,
                BankType::ChrRom => &mut self.chr_rom,
                BankType::Sram   => &mut self.sram,
            })[base..base + size]) as *mut [u8])
        }
    }

    fn get_mirror_type(&self) -> MirrorType { self.mirror_type }
    fn set_mirror_type(&mut self, mt: MirrorType) { self.mirror_type = mt; }

    // Save-state stubs — not needed for emulation.
    fn load(&mut self, _reader: &mut dyn utils::Read) -> bool { false }
    fn save(&self, _writer: &mut dyn utils::Write) -> bool { false }
    fn load_sram(&mut self, _reader: &mut dyn utils::Read) -> bool { false }
    fn save_sram(&self, _writer: &mut dyn utils::Write) -> bool { false }
}

// ── ROM loading ───────────────────────────────────────────────────────────────
fn load_rom() -> Option<(Vec<u8>, Vec<u8>, Vec<u8>, MirrorType, u8)> {
    const NAME: &[u8] = b"game.nes";

    let size = unsafe {
        fs_size(NAME.as_ptr() as i32, NAME.len() as i32)
    };
    if size < 16 { return None; }

    let mut rom = Vec::with_capacity(size as usize);
    unsafe { rom.set_len(size as usize); }

    let read = unsafe {
        fs_read(
            NAME.as_ptr() as i32,
            NAME.len() as i32,
            rom.as_mut_ptr() as i32,
            size,
        )
    };
    if read != size { return None; }

    // Validate iNES magic.
    if &rom[0..4] != b"NES\x1a" { return None; }

    let prg_count = rom[4] as usize;   // 16 KiB units
    let chr_count = rom[5] as usize;   //  8 KiB units
    let flags6    = rom[6];
    let flags7    = rom[7];

    let mapper_id: u8 = (flags7 & 0xf0) | (flags6 >> 4);
    let mirror = if flags6 & 0x08 != 0 {
        MirrorType::Four
    } else if flags6 & 0x01 != 0 {
        MirrorType::Vertical
    } else {
        MirrorType::Horizontal
    };

    let trainer_size = if flags6 & 0x04 != 0 { 512 } else { 0 };
    let mut offset   = 16 + trainer_size;

    let prg_size = prg_count * 16384;
    let chr_size = chr_count *  8192;

    if offset + prg_size + chr_size > rom.len() { return None; }

    let prg_rom = rom[offset..offset + prg_size].to_vec();
    offset += prg_size;

    // CHR ROM or CHR RAM (8 KiB of zeroes if chr_count == 0).
    let chr_rom = if chr_size > 0 {
        rom[offset..offset + chr_size].to_vec()
    } else {
        alloc::vec![0u8; 8192]
    };

    let sram = alloc::vec![0u8; 8192];

    Some((prg_rom, chr_rom, sram, mirror, mapper_id))
}


// ── Entry point ───────────────────────────────────────────────────────────────
#[no_mangle]
pub extern "C" fn main() {
    dbg_printf!("[nes] starting\n");
    let (prg_rom, chr_rom, sram, mirror, mapper_id) = match load_rom() {
        Some(x) => x,
        None    => {
            dbg_printf!("[nes] load_rom failed\n");
            return;
        }
    };
    dbg_printf!("[nes] ROM loaded, mapper={}\n", mapper_id as i32);

    let cart = SimpleCart::new(chr_rom, prg_rom, sram, mirror);

    // Declare mapper_box first so it outlives `mapper`.
    let mut mapper_box: alloc::boxed::Box<dyn Mapper> = match mapper_id {
        0 | 2 => alloc::boxed::Box::new(Mapper2::new(cart)),
        1     => alloc::boxed::Box::new(Mapper1::new(cart)),
        4     => alloc::boxed::Box::new(Mapper4::new(cart)),
        _     => {
            dbg_printf!("[nes] unsupported mapper\n");
            return;
        }
    };

    // E2 epic (Sprint 1): keyboard mode — `task-run nes.wasm keyboard` focuses
    // this task so the kernel's keyboard router drives the gamepad API even
    // without the WM.  A no-op without the arg (the WM manages focus) and
    // under the synchronous `run` context.
    enable_keyboard_mode();
    // E4 epic (Sprint 4): declare the window so the WM discovers it.  No-op
    // with no desktop, which is what keeps `task-run nes.wasm` unchanged.
    declare_window();

    // Declare poller before p1ctl (p1ctl borrows poller).
    let poller = GamepadPoller;
    let p1ctl  = stdctl::Joystick::new(&poller);

    let mapper = RefMapper::new(&mut *mapper_box as &mut dyn Mapper);

    let mut screen  = WasmScreen::new();
    // E3 Sprint 4: the APU's samples go to the kernel PCM ring via the
    // static ring in `PcmSpeaker` (drained once per frame below).
    let mut speaker = PcmSpeaker;

    let mut cpu = CPU::new(CPUMemory::new(&mapper, Some(&p1ctl), None));
    let mut ppu = PPU::new(PPUMemory::new(&mapper), &mut screen);
    let mut apu = APU::new(&mut speaker);

    let cpu_ptr = &mut cpu as *mut CPU;
    cpu.mem.bus.attach(cpu_ptr, &mut ppu, &mut apu);
    cpu.powerup();
    dbg_printf!("[nes] powerup done, running\n");

    let mut frame_counter: u32 = 1;
    let mut last_report_frame: u32 = 0;
    let mut last_report_time: i32  = unsafe { uptime_ms() };
    let mut last_report_ops:  i64  = unsafe { wasm_opcount() };
    // Sprint 6 attribution counters (cumulative host-side; deltas per report).
    let mut last_blit_us: i64 = unsafe { fb_blit_us() };
    let mut last_icalls:  i64 = unsafe { func_call_count() };

    // ── Frame pacing ──
    // NTSC NES targets 60.0988 fps → 16.639 ms/frame.  sleep_ms() only takes
    // whole milliseconds, so the deadline advances in integer ms and the
    // 0.639 ms fraction is carried in an accumulator: the long-run rate stays
    // 60.1 fps while individual sleeps are quantised to ±1 ms.
    //
    // Pacing only ever *slows* the loop down to real time: when a frame takes
    // longer than the budget (now >= deadline) nothing is slept and frames run
    // back-to-back.  At the pre-Sprint-6 77 ms/frame this code is inert; it
    // matters once the JIT gets frames under ~16.6 ms.
    const PACE_BUDGET_MS: i32 = 16;    // whole-ms part of the frame budget
    const PACE_BUDGET_FRAC: i32 = 639; // thousandths-of-a-ms part, per frame
    let mut next_frame_ms: i32 = unsafe { uptime_ms() } + PACE_BUDGET_MS + 1;
    let mut pace_frac: i32 = 0;

    loop {
        // Spin until the PPU completes a frame (Screen::frame bumps FRAME_COUNT).
        while frame_counter == unsafe { FRAME_COUNT } {
            while cpu.cycle > 0 {
                cpu.mem.bus.tick();
            }
            cpu.step();
        }
        frame_counter = unsafe { FRAME_COUNT };

        // E3 Sprint 4: drain this frame's APU samples into the kernel PCM ring
        // (one `audio.play` host call per frame; see `drain_audio`).
        unsafe { drain_audio() };

        // Golden frame-12 checksum: the one-line regression assertion.
        // GOLDEN_*_SEEN were captured inside Screen::frame() before the spin
        // loop could observe FRAME_COUNT == GOLDEN_FRAME.
        if frame_counter == GOLDEN_FRAME {
            let nz  = unsafe { GOLDEN_NZ_SEEN };
            let cks = unsafe { GOLDEN_CKS_SEEN };
            dbg_printf!("[nes] frame{} nz={} cks={:08x}\n", GOLDEN_FRAME, nz, cks);
            if nz != GOLDEN_NZ || cks != GOLDEN_CKS {
                dbg_printf!(
                    "[nes] CHECKSUM MISMATCH frame{}: got nz={} cks={:08x}, golden nz={} cks={:08x}\n",
                    GOLDEN_FRAME, nz, cks, GOLDEN_NZ, GOLDEN_CKS
                );
            }
        }

        // Print timing stats once per 30 frames (~500 ms at 30 fps).
        if frame_counter - last_report_frame >= 30 {
            let now = unsafe { uptime_ms() };
            let elapsed_total = now - last_report_time;
            let frames_done   = frame_counter - last_report_frame;
            // ms per frame = elapsed / frames (integer approximation)
            let ms_per_frame  = elapsed_total / frames_done as i32;

            let ops_now   = unsafe { wasm_opcount() };
            let ops_delta = ops_now - last_report_ops;
            // ops/frame and ops/sec (elapsed_total is ms, so *1000 → ops/sec)
            let ops_per_frame = if frames_done > 0 { ops_delta / frames_done as i64 } else { 0 };
            let ops_per_sec   = if elapsed_total > 0 { ops_delta * 1000 / elapsed_total as i64 } else { 0 };

            // Sprint 6 attribution: framebuffer-blit µs per frame, interpreter
            // call dispatches in the interval (icalls — a JIT'd steady state
            // sits near zero), and interpreter entries into JIT'd functions
            // (miss — target zero; a growing value is a silent fallback).
            let blit_now = unsafe { fb_blit_us() };
            let blit_per_frame = (blit_now - last_blit_us) / frames_done as i64;
            last_blit_us = blit_now;

            let icalls_now  = unsafe { func_call_count() };
            let icalls_delta = icalls_now - last_icalls;
            last_icalls = icalls_now;

            let miss = unsafe { jit_miss_count() };

            dbg_printf!(
                "[nes] frame={} ms/frame={} ops/frame={} ops/sec={} blit={}us/f icalls={} miss={} aud_q={} aud_d={} aud_p={} (target 16ms)\n",
                frame_counter as i32, ms_per_frame, ops_per_frame as i32, ops_per_sec as i32,
                blit_per_frame as i32, icalls_delta as i32, miss as i32,
                unsafe { AUDIO_Q }, unsafe { AUDIO_D }, unsafe { AUDIO_P }
            );
            // TEMP DIAG: the APU's last 16 queued samples — is the output a
            // constant DC, quiet music, or full-scale?
            unsafe {
                let mut line = [0i16; 16];
                for i in 0..16 { line[i] = AUDIO_LAST16[i]; }
                for i in 0..16 {
                    dbg_printf!("{}{}", line[i], if i == 15 { "\n" } else { " " });
                }
                // The forced-pulse1 poke that used to live here was a false
                // lead: `write_reg4(0x0F)` puts `0x0F & 7 = 7` in the period's
                // high bits, so period = 0x7F2 = 2034 → 1789773/(16·2035) =
                // **55 Hz**, not the 880 Hz its comment claimed.  Re-poked every
                // 30 frames with a 254-quarter-frame length it was a near-
                // continuous 55 Hz drone that masked whatever the ROM was
                // playing — and it *did* reach the speaker, which is what
                // proved the APU → ring → SB16 path end-to-end.
                // TEMP DIAG: which channels the ROM has enabled (0x4015 length
                // flags — bit0 pulse1, bit1 pulse2, bit2 triangle, bit3 noise,
                // bit4 dmc).  All-zero means the ROM never wrote 0x4015.
                dbg_printf!("[nes] apu_status={} (dec; bit0 p1 1 p2 2 tri 4 noise 8 dmc 16)\n",
                    apu.read_status() as i32);
            }

            last_report_frame = frame_counter;
            last_report_time  = now;
            last_report_ops   = ops_now;
        }

        // ── Pace to 60.0988 fps ──
        // Sleep the remainder when the frame finished ahead of the deadline;
        // run the next frame immediately when behind (or on time).
        let now_ms = unsafe { uptime_ms() };
        if now_ms < next_frame_ms {
            unsafe { sleep_ms(next_frame_ms - now_ms) };
        }
        next_frame_ms += PACE_BUDGET_MS;
        pace_frac += PACE_BUDGET_FRAC;
        if pace_frac >= 1000 {
            next_frame_ms += 1;
            pace_frac -= 1000;
        }

        // Yield to the cooperative scheduler so the shell and network stack
        // stay responsive between frames.
        unsafe { sleep_ms(0); }
    }
}