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
//
// Preemption watchdog: `pit_on_tick` may set PREEMPT_FLAG (engine.rs) when
// the running task has exceeded its time quantum without yielding.  In that
// case the stub performs a forced fiber switch instead of iretq:
//
//   1. Push the task's six callee-saved regs (still live in registers — the
//      stub only saved caller-saved ones), recording the frame in
//      TASK_RSP[slot].  Above it sit the stub's nine caller-saved pushes and
//      the CPU's IRET frame — the complete frozen context of the task.
//   2. Load ENGINE_RSP (saved by start_task/resume_task), pop the engine's
//      callee-saved regs, `sti`, and `ret` — landing back in start_task/
//      resume_task, which observe FIBER_DONE == false and report Yielded.
//
// The task's next resume_task goes through the `resume_preempted` trampoline
// (engine.rs), which pops the frozen frame and iretq's back into the task
// code exactly where the interrupt landed.
//
// NOTE: asm in this kernel is Intel-syntax (mov dst, src; [mem] operands),
// matching the existing task_context_switch / exc_stub code.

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
    // Watchdog asked for a preemptive switch?
    "cmp byte ptr [rip + PREEMPT_FLAG], 0",
    "je 2f",
    "mov byte ptr [rip + PREEMPT_FLAG], 0",
    "mov rdi, [rip + CURRENT_TASK_SLOT]",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "lea rax, [rip + TASK_RSP]",
    "mov [rax + rdi*8], rsp",
    "mov rsp, [rip + ENGINE_RSP]",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "sti",
    "ret",
    "2:",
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
// Serial RX ISR (IRQ4 → vector 0x24, COM1)
// ---------------------------------------------------------------------------
//
// Drains the 16550 FIFO into the serial driver's RX ring (and turns Ctrl+C
// into a kernel kill request) so keyboard/serial input is captured even
// while a WASM task monopolises the CPU.  Same register-save contract as
// the timer stub.

global_asm!(
    ".global serial_isr_stub",
    "serial_isr_stub:",
    "push rax",
    "push rcx",
    "push rdx",
    "push rsi",
    "push rdi",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "call serial_rx_irq",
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
    pub fn serial_isr_stub();
}

// ---------------------------------------------------------------------------
// PS/2 mouse ISR (IRQ12 → vector 0x2C, i8042 aux)
// ---------------------------------------------------------------------------
//
// Attribution only: the byte payload stays in the 8042 output buffer for
// `mouse::pump()` to poll.  The ISR acks the cascaded PIC (slave first, then
// master) and flags that a mouse packet is in flight, so pump() can tell
// mouse bytes from keyboard bytes sharing the same 0x60 buffer.  Same
// register-save contract as the other stubs.

global_asm!(
    ".global mouse_isr_stub",
    "mouse_isr_stub:",
    "push rax",
    "push rcx",
    "push rdx",
    "push rsi",
    "push rdi",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "call mouse_irq",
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
    pub fn mouse_isr_stub();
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
    // Each stub saves all GPRs into a context block, sets up args, calls
    // exc_handler.  Layout below RSP after 15 pushes (lowest addr first):
    //   [rsp + 0 ] rbx  [+ 8]  rbp  [+16] r15  [+24] r14
    //   [+32] r13  [+40] r12  [+48] r11  [+56] r10
    //   [+64] r9   [+72] r8   [+80] rdi  [+88] rsi
    //   [+96] rdx  [+104] rcx [+112] rax
    // After 15 pushes (no-ec case):
    //   [rsp + 15*8 +  0] = rip
    //   [rsp + 15*8 +  8] = cs
    //   [rsp + 15*8 + 16] = rflags

    ".macro exc_stub_no_ec vec",
    ".global exc_stub_\\vec",
    "exc_stub_\\vec:",
    "push rax", "push rcx", "push rdx", "push rsi", "push rdi",
    "push r8",  "push r9",  "push r10", "push r11",
    "push r12", "push r13", "push r14", "push r15",
    "push rbp", "push rbx",
    "mov rdi, \\vec",
    "xor rsi, rsi",
    "mov rdx, [rsp + 120]",  // rip  (15 * 8 = 120)
    "mov rcx, rsp",          // ctx pointer
    "call exc_handler",
    "2: hlt", "jmp 2b",
    ".endm",

    // ── Stubs with error code ─────────────────────────────────────────────
    // After 15 pushes (ec case):
    //   [rsp + 15*8 +  0] = error_code
    //   [rsp + 15*8 +  8] = rip
    //   [rsp + 15*8 + 16] = cs
    //   [rsp + 15*8 + 24] = rflags

    ".macro exc_stub_ec vec",
    ".global exc_stub_\\vec",
    "exc_stub_\\vec:",
    "push rax", "push rcx", "push rdx", "push rsi", "push rdi",
    "push r8",  "push r9",  "push r10", "push r11",
    "push r12", "push r13", "push r14", "push r15",
    "push rbp", "push rbx",
    "mov rdi, \\vec",
    "mov rsi, [rsp + 120]",  // error_code  (15 * 8 = 120)
    "mov rdx, [rsp + 128]",  // rip         (15 * 8 + 8 = 128)
    "mov rcx, rsp",          // ctx pointer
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

/// All GPRs as captured by the exception stub.  Memory order matches the push
/// order in the stub macros (lowest address = last pushed).
#[repr(C)]
pub struct ExcContext {
    pub rbx: u64,
    pub rbp: u64,
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9:  u64,
    pub r8:  u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rax: u64,
}

/// Diagnostic exception handler — prints register / stack context and halts.
///
/// Called from assembly stubs with System V AMD64 calling convention:
///   rdi = vector, rsi = error_code, rdx = faulting RIP, rcx = &ExcContext.
#[no_mangle]
pub extern "C" fn exc_handler(vec: u64, ec: u64, rip: u64, ctx: *const ExcContext) {
    let cr2: u64 = if vec == 14 {
        let v: u64;
        unsafe { core::arch::asm!("mov {:r}, cr2", out(reg) v, options(nomem, nostack)); }
        v
    } else {
        0
    };

    let ctx = unsafe { &*ctx };

    crate::println!(
        "[EXCEPTION] vec={} ec={:#x} rip={:#x} cr2={:#x}",
        vec, ec, rip, cr2
    );
    crate::println!(
        "[EXCEPTION] rax={:#x} rcx={:#x} rdx={:#x} rbx={:#x}",
        ctx.rax, ctx.rcx, ctx.rdx, ctx.rbx
    );
    crate::println!(
        "[EXCEPTION] rsi={:#x} rdi={:#x} rbp={:#x}  r8={:#x}",
        ctx.rsi, ctx.rdi, ctx.rbp, ctx.r8
    );
    crate::println!(
        "[EXCEPTION]  r9={:#x} r10={:#x} r11={:#x} r12={:#x}",
        ctx.r9, ctx.r10, ctx.r11, ctx.r12
    );
    crate::println!(
        "[EXCEPTION] r13={:#x} r14={:#x} r15={:#x}",
        ctx.r13, ctx.r14, ctx.r15
    );

    // Compute the trapping RSP from the saved-context address.  IDT entries
    // use IST=0 (same stack), CPL=0 (no priv change) → IRET frame is just
    // {error_code (if ec), rip, cs, rflags} pushed by the CPU.
    let ctx_addr  = ctx as *const ExcContext as u64;
    let stub_rsp  = ctx_addr + 15 * 8;        // RSP at stub entry
    let has_ec    = matches!(vec, 8 | 10 | 11 | 12 | 13 | 14 | 17);
    let ec_off    = if has_ec { 8 } else { 0 };
    let trap_rsp  = stub_rsp + ec_off + 24;   // skip ec, rip, cs, rflags

    // Read CS / RFLAGS from the IRET frame for completeness.
    let frame_base = stub_rsp + ec_off;
    let cs:     u64 = unsafe { *((frame_base +  8) as *const u64) };
    let rflags: u64 = unsafe { *((frame_base + 16) as *const u64) };
    crate::println!(
        "[EXCEPTION] cs={:#x} rflags={:#x} trap_rsp={:#x}",
        cs, rflags, trap_rsp
    );

    // Dump 16 qwords of the trapping stack.  These are the callee-saved
    // values popped by the unwinding epilogue (or zeros, if we fell off).
    crate::println!("[EXCEPTION] stack near trap_rsp:");
    for i in 0..16 {
        let addr = trap_rsp + (i as u64) * 8;
        let val  = unsafe { *(addr as *const u64) };
        crate::println!("  [{:#018x}] {:#018x}", addr, val);
    }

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

    unsafe { core::arch::asm!("cli", options(nomem, nostack)); }
    loop { unsafe { core::arch::asm!("hlt", options(nomem, nostack)); } }
}
