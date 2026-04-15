//! ISR stubs — thin assembly wrappers that save caller-saved registers,
//! call the Rust handler, restore registers, and execute `iretq`.

use core::arch::global_asm;

// ---------------------------------------------------------------------------
// Timer ISR (IRQ0 → vector 0x20)
// ---------------------------------------------------------------------------
//
// Caller-saved registers (System V AMD64 ABI): rax, rcx, rdx, rsi, rdi,
// r8, r9, r10, r11.  We must preserve these across the Rust call.
//
// Stack on entry (no error code, no privilege change):
//   [rsp+16] rflags
//   [rsp+8]  cs
//   [rsp+0]  rip   ← rsp points here
//
// After 9 pushes (72 bytes) the stack is 16-byte-aligned before `call`.

global_asm!(
    ".global timer_isr_stub",
    "timer_isr_stub:",
    "push rax",
    "push rcx",
    "push rdx",
    "push rsi",
    "push rdi",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "call pit_on_tick",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rdi",
    "pop rsi",
    "pop rdx",
    "pop rcx",
    "pop rax",
    "iretq",
);

extern "C" {
    pub fn timer_isr_stub();
}

// ---------------------------------------------------------------------------
// CPU exception stubs (vectors 0–19)
// ---------------------------------------------------------------------------
//
// Exceptions without error code (#DE=0, #DB=1, #NMI=2, #BP=3, #OF=4,
// #BR=5, #UD=6, #NM=7, #MF=16, #XF=19):
//   Stack: [rsp+16]=rflags  [rsp+8]=cs  [rsp+0]=rip
//
// Exceptions with error code (#DF=8, #TS=10, #NP=11, #SS=12, #GP=13,
// #PF=14, #AC=17):
//   Stack: [rsp+24]=rflags  [rsp+16]=cs  [rsp+8]=rip  [rsp+0]=error_code
//
// Common calling convention passed to `exc_handler(vec, ec, rip)`:
//   rdi = vector, rsi = error_code, rdx = rip
//
// After printing we hlt-loop; no iretq (we can't safely resume JIT code
// after an unexpected exception).

global_asm!(
    // ── Stubs without error code ──────────────────────────────────────────
    // Each stub saves caller-saved regs, sets up args, calls exc_handler.
    // Stack after 9 pushes (no-ec case):
    //   [rsp + 9*8 +  0] = rip
    //   [rsp + 9*8 +  8] = cs
    //   [rsp + 9*8 + 16] = rflags

    ".macro exc_stub_no_ec vec",
    ".global exc_stub_\\vec",
    "exc_stub_\\vec:",
    "push rax", "push rcx", "push rdx", "push rsi", "push rdi",
    "push r8",  "push r9",  "push r10", "push r11",
    "mov rdi, \\vec",
    "xor rsi, rsi",
    "mov rdx, [rsp + 72]",   // rip  (9 * 8 = 72)
    "call exc_handler",
    "2: hlt", "jmp 2b",
    ".endm",

    // ── Stubs with error code ─────────────────────────────────────────────
    // Stack after 9 pushes (ec case):
    //   [rsp + 9*8 +  0] = error_code
    //   [rsp + 9*8 +  8] = rip
    //   [rsp + 9*8 + 16] = cs
    //   [rsp + 9*8 + 24] = rflags

    ".macro exc_stub_ec vec",
    ".global exc_stub_\\vec",
    "exc_stub_\\vec:",
    "push rax", "push rcx", "push rdx", "push rsi", "push rdi",
    "push r8",  "push r9",  "push r10", "push r11",
    "mov rdi, \\vec",
    "mov rsi, [rsp + 72]",   // error_code  (9 * 8 = 72)
    "mov rdx, [rsp + 80]",   // rip         (9 * 8 + 8 = 80)
    "call exc_handler",
    "3: hlt", "jmp 3b",
    ".endm",

    // ── Instantiate the stubs we need ────────────────────────────────────
    "exc_stub_no_ec 0",    // #DE  divide error
    "exc_stub_no_ec 1",    // #DB  debug
    "exc_stub_no_ec 2",    // #NMI
    "exc_stub_no_ec 3",    // #BP  breakpoint
    "exc_stub_no_ec 4",    // #OF  overflow
    "exc_stub_no_ec 5",    // #BR  bound range exceeded
    "exc_stub_no_ec 6",    // #UD  undefined opcode
    "exc_stub_no_ec 7",    // #NM  device not available
    "exc_stub_ec    8",    // #DF  double fault
    "exc_stub_ec    10",   // #TS  invalid TSS
    "exc_stub_ec    11",   // #NP  segment not present
    "exc_stub_ec    12",   // #SS  stack segment fault
    "exc_stub_ec    13",   // #GP  general protection fault
    "exc_stub_ec    14",   // #PF  page fault
    "exc_stub_no_ec 16",   // #MF  x87 floating point
    "exc_stub_ec    17",   // #AC  alignment check
    "exc_stub_no_ec 18",   // #MC  machine check
    "exc_stub_no_ec 19",   // #XF  SIMD floating point
);

extern "C" {
    pub fn exc_stub_0();
    pub fn exc_stub_1();
    pub fn exc_stub_2();
    pub fn exc_stub_3();
    pub fn exc_stub_4();
    pub fn exc_stub_5();
    pub fn exc_stub_6();
    pub fn exc_stub_7();
    pub fn exc_stub_8();
    pub fn exc_stub_10();
    pub fn exc_stub_11();
    pub fn exc_stub_12();
    pub fn exc_stub_13();
    pub fn exc_stub_14();
    pub fn exc_stub_16();
    pub fn exc_stub_17();
    pub fn exc_stub_18();
    pub fn exc_stub_19();
}

/// Diagnostic exception handler — prints vec/ec/rip and halts the CPU.
///
/// Called from assembly stubs with System V AMD64 calling convention:
///   rdi = vector number, rsi = error code, rdx = faulting RIP.
#[no_mangle]
pub extern "C" fn exc_handler(vec: u64, ec: u64, rip: u64) {
    // For page faults (vec=14), CR2 holds the faulting virtual address.
    let cr2: u64 = if vec == 14 {
        let v: u64;
        unsafe { core::arch::asm!("mov {:r}, cr2", out(reg) v, options(nomem, nostack)); }
        v
    } else {
        0
    };
    if vec == 14 {
        // Read callee-saved JIT registers (not clobbered by the stub):
        // R15 = WASM mem base, R14 = globals base, R13 = locals base, R12 = WASM stack base.
        let r15: u64;
        let r14: u64;
        let r13: u64;
        let r12: u64;
        unsafe {
            core::arch::asm!(
                "mov {r15}, r15",
                "mov {r14}, r14",
                "mov {r13}, r13",
                "mov {r12}, r12",
                r15 = out(reg) r15,
                r14 = out(reg) r14,
                r13 = out(reg) r13,
                r12 = out(reg) r12,
                options(nomem, nostack),
            );
        }
        crate::println!(
            "[EXCEPTION] vec={} ec={:#x} rip={:#x} cr2={:#x}",
            vec, ec, rip, cr2
        );
        crate::println!(
            "[EXCEPTION] r12={:#x} r13={:#x} r14={:#x} r15={:#x}",
            r12, r13, r14, r15
        );
        // JIT crash context: last interpreter→JIT call.
        #[cfg(feature = "kernel_jit")]
        unsafe {
            let last_fn  = crate::wasm::interp::LAST_JIT_CALLEE;
            let last_rdx = crate::wasm::interp::LAST_JIT_LOCALS;
            let jit_base = crate::jit::jit_buf_base();
            crate::println!(
                "[EXCEPTION] last interp->jit: fn={} locals_ptr=0x{:x}",
                last_fn, last_rdx
            );
            crate::println!(
                "[EXCEPTION] jit_base=0x{:x}  rip_offset=0x{:x}",
                jit_base,
                rip.wrapping_sub(jit_base as u64)
            );
        }
    } else {
        crate::println!(
            "[EXCEPTION] vec={} ec={:#x} rip={:#x}",
            vec, ec, rip
        );
    }
    // Disable interrupts and loop so the message stays visible.
    unsafe { core::arch::asm!("cli", options(nomem, nostack)); }
    loop { unsafe { core::arch::asm!("hlt", options(nomem, nostack)); } }
}
