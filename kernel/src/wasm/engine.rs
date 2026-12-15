//! WASM execution engine — instance pool, host-function registry, and
//! task execution helpers.
//!
//! # Host-function registry
//!
//! Up to [`MAX_HOST_FUNCS`] host functions can be registered before any
//! module is spawned.  Call [`init_host_fns`] once at boot to register the
//! kernel built-ins, then optionally call [`register_host`] for any
//! application-specific imports.
//!
//! # Instance pool
//!
//! Up to [`MAX_INSTANCES`] modules can be live simultaneously.  Each slot
//! owns a dedicated [`MAX_MEM_PAGES`] × 64 KiB static memory region in
//! `SLOT_MEM`.  Use [`spawn`] / [`destroy`] to manage lifetimes, or the
//! convenience wrapper [`run`] for fire-and-forget execution.
//!
//! # Task execution
//!
//! [`start_task`] and [`resume_task`] integrate with the cooperative
//! scheduler: a module that calls `host_yield` or `sleep_ms` returns
//! [`TaskResult::Yielded`] rather than completing, and execution resumes
//! from the same point on the next call to [`resume_task`].

use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use super::loader::{load, find_export, read_memory_min_pages, for_each_func_import,
                    LoadError, read_u32_leb128};
use super::interp::{Interpreter, InterpError, HostFn, MAX_FUNCS, MAX_TYPES, MAX_TABLE,
                    STACK_DEPTH, read_i32_leb128};
use super::ipc;
use super::{console, gamepad, input, surface};
use alloc::vec::Vec;

// ── Per-task fiber stacks (cooperative coroutine switching) ───────────────────
//
// Each task slot has a private x86-64 stack.  When a task yields (host_yield /
// host_sleep_ms), `task_context_switch` saves the task RSP and restores the
// engine RSP.  On resume_task, the switch is reversed.  Because the task's
// native stack is preserved, the JIT call chain survives the yield/resume
// cycle transparently — no frame-state serialisation or JIT exclusion needed.

// 2 MiB per slot.  Normal task execution (WM, NES, console apps) uses well
// under 256 KiB, but `env.task_spawn` runs the *whole* spawn — `Interpreter::new`
// (~312 KiB frame of construction temporaries) plus `engine::spawn`'s own frame
// (~1.15 MiB: the stack-local `Interpreter` + the `Instance` move-temporary) —
// on the *calling task's* fiber.  A task-context spawn (the WM's icon click,
// `de_probe`) therefore peaks at ~1.46 MiB of stack.  The old 256 KiB stacks
// overflowed: Rust's stack-clash probe walks `rsp` down page-by-page *zeroing*
// each page, so the underflow marched past `TASK_STACKS[0]`'s base and stomped
// the adjacent BSS (`HOST_COUNT` and the fiber-state block) with zeros — the
// DE-epic "HOST_COUNT=0 / ImportNotFound on the 2nd task-context spawn" bug.
// 2 MiB covers the spawn peak with ~44% headroom; the 3 MiB kernel stack has
// always absorbed shell-context spawns for the same reason.  If `MAX_FUNCS`,
// `JUMP_SLOTS`, or the `Interpreter` layout grow, re-check this budget.
const TASK_STACK_SIZE: usize = 2 * 1024 * 1024; // 2 MiB per slot

#[derive(Copy, Clone)]
#[repr(C, align(16))]
struct TaskStack([u8; TASK_STACK_SIZE]);

const BLANK_TASK_STACK: TaskStack = TaskStack([0u8; TASK_STACK_SIZE]);

// SAFETY: single-threaded cooperative kernel; only one task runs at a time.
static mut TASK_STACKS: [TaskStack; MAX_INSTANCES] = [BLANK_TASK_STACK; MAX_INSTANCES];

/// Saved x86-64 RSP for each task when it is suspended inside a yield call.
///
/// `#[no_mangle]`: the timer ISR stub (`interrupts::handlers`) and the
/// preempt-resume trampoline below reference this symbol directly from asm.
#[no_mangle]
static mut TASK_RSP: [usize; MAX_INSTANCES] = [0; MAX_INSTANCES];

/// Engine RSP saved by start_task / resume_task before switching to a task.
///
/// `#[no_mangle]`: referenced from asm (see [`TASK_RSP`]).
#[no_mangle]
static mut ENGINE_RSP: usize = 0;

/// Pool slot index of the currently executing task.
///
/// `#[no_mangle]`: referenced from the timer ISR preempt path (asm).
#[no_mangle]
static mut CURRENT_TASK_SLOT: usize = 0;

/// Instance handle of the task that exclusively owns the framebuffer
/// ("GUI mode"), or `usize::MAX` when no task holds it.  Set by
/// [`host_gui_acquire`], cleared by [`host_gui_release`], and auto-cleared in
/// [`destroy`] when the owning task dies by any path — so a killed or
/// crashing WM can never strand the shell.  While set, `vga::_print` /
/// `vga::clear_screen` are muted (serial still logs everything).
static mut GUI_TASK_SLOT: usize = usize::MAX;

// ── Preemption watchdog ───────────────────────────────────────────────────────
//
// The scheduler is cooperative: a task that never calls `env.yield` (or gets
// stuck in a host-function spin) would otherwise wedge the whole kernel.  The
// PIT fires at 1 kHz; [`note_pit_tick`] tracks how long the current task has
// been running and, past [`QUANTUM_TICKS`], raises [`PREEMPT_FLAG`].  The
// timer ISR stub then performs a forced fiber switch: it freezes the task's
// registers/stack exactly where the interrupt landed (marked
// [`TASK_PREEMPTED`]) and returns to the engine as if the task had yielded.
// A later `resume_task` re-enters the task through `resume_preempted`, which
// pops the frozen frame and `iretq`s back into the middle of the task code.

/// Per-task time quantum before the watchdog force-suspends it (PIT ticks,
/// 1 tick = 1 ms).  50 ms comfortably exceeds a 16 ms NES frame, so
/// cooperative programs are never preempted; only non-yielding code is sliced.
pub const QUANTUM_TICKS: u64 = 50;

/// Set by [`note_pit_tick`] from the timer ISR; the ISR stub consumes it to
/// perform the preemptive context switch.
#[no_mangle]
static mut PREEMPT_FLAG: bool = false;

/// `true` while a task is executing on its fiber stack (set by start/resume
/// _task before the switch, cleared when control returns to the engine).
static mut TASK_RUNNING: bool = false;

/// Tick at which the current task execution began (watchdog baseline).
static mut TASK_START_TICK: [u64; MAX_INSTANCES] = [0; MAX_INSTANCES];

/// Set for a task that was force-suspended by the watchdog; its next
/// [`resume_task`] must go through the `resume_preempted` trampoline instead
/// of the normal yield-resume path.
static mut TASK_PREEMPTED: [bool; MAX_INSTANCES] = [false; MAX_INSTANCES];

/// Watchdog check, called from `pit_on_tick` (timer ISR context).
///
/// If the current task has run for [`QUANTUM_TICKS`] or more without
/// yielding, marks it preempted and raises [`PREEMPT_FLAG`]; the ISR stub
/// then switches back to the engine.
pub fn note_pit_tick(ticks: u64) {
    unsafe {
        if !TASK_RUNNING { return; }
        // E1 finding #7 (the DOOM shell-livelock): never force-suspend a
        // task that holds the VGA `WRITER` spinlock.  The shell's echo takes
        // the same lock from the main loop, and a spin-wait for it blocks
        // the scheduler — so suspending the holder mid-blit would freeze
        // every waiter and prevent the holder ever being resumed to release
        // the lock.  Lock hold times are ~1 ms (one frame blit) and a frame
        // always ends in a yield, so deferring the quantum by a few ticks is
        // free; the watchdog still wedges a task that never yields.
        if crate::vga::writer_held() { return; }
        let slot = CURRENT_TASK_SLOT;
        if ticks.wrapping_sub(TASK_START_TICK[slot]) >= QUANTUM_TICKS {
            save_task_jit_state(slot); // freeze JIT host-call state across the forced switch
            TASK_PREEMPTED[slot] = true;
            TASK_RUNNING = false;
            FIBER_DONE = false;   // engine sees a plain Yielded
            PREEMPT_FLAG = true;  // ISR stub performs the switch
        }
    }
}

/// The pool slot of the currently executing task, for diagnostics.
pub fn current_task_slot() -> usize {
    unsafe { CURRENT_TASK_SLOT }
}

/// `true` while a task fiber is executing (the watchdog's own guard).
pub fn task_running() -> bool {
    unsafe { TASK_RUNNING }
}

/// Debug accessor for the fiber-switch statics, read by the shell editor's
/// corruption canary (`command_line_editor.rs::insert_char`) when the
/// line-buffer `String` is found invalid — E1 finding #7's livelock.
pub fn debug_switch_state() -> (usize, usize, bool, usize, u64) {
    unsafe {
        (
            ENGINE_RSP,
            CURRENT_TASK_SLOT,
            TASK_RUNNING,
            TASK_RSP[CURRENT_TASK_SLOT.min(MAX_INSTANCES - 1)],
            crate::drivers::pit::ticks(),
        )
    }
}

// ── Per-slot JIT module context (IPC epic, Sprint 1) ─────────────────────────
//
// The JIT publishes its module state — fn tables, host-fn table, memory
// length, signature tables — into global statics at instantiation, and
// JIT-compiled code reads them back at runtime (fn table for JIT→JIT calls,
// `JIT_MEM_LEN` for bounds checks, host table for call_indirect routing).
// While only one JIT module was ever live, re-publishing per spawn was
// harmless; inter-task IPC runs two modules concurrently, so a second spawn
// re-published the tables over the first module's — a suspended task woke up
// dispatching through the WRONG module's code (its `add` call executing the
// other module's function, its `yield` executing the other module's
// `print_int`).  The fix: snapshot the full published set per pool slot at
// spawn, and re-publish it on every fiber switch-in (`start_task` /
// `resume_task`), so the globals always belong to the task that is running.
//
// The transient host-call marshalling state (`JIT_HOST_VSP` /
// `JIT_HOST_STATUS`) is per-task instead — see `JIT_TASK_VSP` in
// `jit/compile.rs` and `save_task_jit_state` below.

/// Everything `compile_jit` publishes to the JIT globals for one module.
#[derive(Clone, Copy)]
struct JitCtx {
    fn_table:          [usize; crate::jit::JIT_TABLE_SIZE],
    host_fn_table:     [usize; crate::jit::JIT_TABLE_SIZE],
    mem_len:           usize,
    current_pages:     u64,
    max_pages:         u64,
    wasm_table:        [u32; MAX_TABLE],
    wasm_table_size:   u32,
    all_func_types:    [u32; MAX_FUNCS],
    type_param_counts: [u32; MAX_TYPES],
    type_result_counts:[u32; MAX_TYPES],
}

/// Per-pool-slot snapshot of the JIT globals, taken at spawn.
static mut JIT_CTX: [Option<JitCtx>; MAX_INSTANCES] = [None; MAX_INSTANCES];

// ── DE epic: per-slot exit codes ───────────────────────────────────────────────
//
// A task's exit status, recorded when it ends so a launcher (the WM) can read
// it *after* the task is gone.  Same lifetime rule as the console rings: the
// record survives [`destroy`] and is cleared when [`spawn`] reuses the slot,
// which is exactly when the WM's exit scan runs.
//
// `None` means "no code": the task trapped, was killed (`task_kill` / Ctrl+C),
// or the slot has not run yet.  A code is recorded for the two paths that are
// genuine exits — `env.exit(code)` (which previously discarded its argument)
// and a normal return from the entry function.
static mut EXIT_CODES: [Option<i32>; MAX_INSTANCES] = [None; MAX_INSTANCES];

/// Record `code` as the exit status of the task at pool slot `handle`.
/// Out-of-range handles are ignored (the caller may be mid-teardown).
pub fn note_exit_code(handle: usize, code: i32) {
    if handle >= MAX_INSTANCES { return; }
    unsafe { EXIT_CODES[handle] = Some(code); }
}

/// The recorded exit code for pool slot `handle`, or `-1` when there is none
/// (trapped, killed, or never run).  Keyed by pool handle like every other
/// DE-epic fn, and valid after the task has died.
pub fn exit_code(handle: usize) -> i32 {
    if handle >= MAX_INSTANCES { return -1; }
    unsafe { EXIT_CODES[handle].unwrap_or(-1) }
}

/// Whether a code has already been recorded for pool slot `handle`.
///
/// Distinguishes "the task called `env.exit(code)`, and `host_exit` recorded
/// it" from "no code yet", which a plain `exit_code() == -1` check cannot: a
/// task may legitimately exit with `-1`.  `task_step` uses this so a normal
/// return does not clobber the code `env.exit` recorded.
pub fn exit_code_set(handle: usize) -> bool {
    if handle >= MAX_INSTANCES { return false; }
    unsafe { EXIT_CODES[handle].is_some() }
}

/// Read back the JIT globals published for the module just compiled.
///
/// SAFETY: caller must hold single-core exclusive access (spawn context).
unsafe fn snapshot_jit_ctx() -> JitCtx {
    JitCtx {
        fn_table:          crate::jit::JIT_FN_TABLE,
        host_fn_table:     crate::jit::JIT_HOST_FN_TABLE,
        mem_len:           crate::jit::compile::JIT_MEM_LEN,
        current_pages:     crate::jit::compile::JIT_CURRENT_PAGES,
        max_pages:         crate::jit::compile::JIT_MAX_PAGES,
        wasm_table:        crate::jit::compile::JIT_WASM_TABLE,
        wasm_table_size:   crate::jit::compile::JIT_WASM_TABLE_SIZE,
        all_func_types:    crate::jit::compile::JIT_ALL_FUNC_TYPES,
        type_param_counts: crate::jit::compile::JIT_TYPE_PARAM_COUNTS,
        type_result_counts:crate::jit::compile::JIT_TYPE_RESULT_COUNTS,
    }
}

/// Re-publish `slot`'s JIT state into the globals.  Called before any fiber
/// switch-in so the running task's JIT code sees its own module.  A slot
/// without a snapshot (should not happen for a live instance) is left alone.
unsafe fn restore_jit_ctx(slot: usize) {
    // `(*&raw mut …)` wraps: a plain reference to a `static mut` global
    // trips the `static_mut_refs` lint; single-core cooperative kernel
    // (see the SAFETY notes in `wasm/*`).
    if let Some(ctx) = &JIT_CTX[slot] {
        (*&raw mut crate::jit::JIT_FN_TABLE).copy_from_slice(&ctx.fn_table);
        (*&raw mut crate::jit::JIT_HOST_FN_TABLE).copy_from_slice(&ctx.host_fn_table);
        crate::jit::compile::JIT_MEM_LEN          = ctx.mem_len;
        crate::jit::compile::JIT_CURRENT_PAGES    = ctx.current_pages;
        crate::jit::compile::JIT_MAX_PAGES        = ctx.max_pages;
        (*&raw mut crate::jit::compile::JIT_WASM_TABLE).copy_from_slice(&ctx.wasm_table);
        crate::jit::compile::JIT_WASM_TABLE_SIZE  = ctx.wasm_table_size;
        (*&raw mut crate::jit::compile::JIT_ALL_FUNC_TYPES).copy_from_slice(&ctx.all_func_types);
        (*&raw mut crate::jit::compile::JIT_TYPE_PARAM_COUNTS).copy_from_slice(&ctx.type_param_counts);
        (*&raw mut crate::jit::compile::JIT_TYPE_RESULT_COUNTS).copy_from_slice(&ctx.type_result_counts);
    }
}

/// Write a `memory.grow` through to the running slot's snapshot (see
/// `jit_memory_grow`).  Public: called from `jit/compile.rs`.
pub fn note_jit_mem_grow(mem_len: usize, current_pages: u64) {
    unsafe {
        if CURRENT_TASK_SLOT < MAX_INSTANCES {
            if let Some(ctx) = &mut JIT_CTX[CURRENT_TASK_SLOT] {
                ctx.mem_len       = mem_len;
                ctx.current_pages = current_pages;
            }
        }
    }
}

/// Freeze the current task's JIT host-call marshalling state before a fiber
/// switch-out.  Switch-out points: `host_yield`, `host_sleep_ms`,
/// `host_ipc_call`, and the watchdog preempt branch of [`note_pit_tick`].
#[inline]
unsafe fn save_task_jit_state(slot: usize) {
    crate::jit::compile::JIT_TASK_VSP[slot]    = crate::jit::compile::JIT_HOST_VSP;
    crate::jit::compile::JIT_TASK_STATUS[slot] = crate::jit::compile::JIT_HOST_STATUS;
}

/// Re-publish the task's frozen host-call state at a fiber switch-in
/// (`start_task` / `resume_task`), so the emitted `emit_host_call_check`
/// epilogue after a blocking host call reads this task's own values.
#[inline]
unsafe fn restore_task_jit_state(slot: usize) {
    crate::jit::compile::JIT_HOST_VSP    = crate::jit::compile::JIT_TASK_VSP[slot];
    crate::jit::compile::JIT_HOST_STATUS = crate::jit::compile::JIT_TASK_STATUS[slot];
}

/// Absolute WASM function index to call when a fiber first starts.
static mut PENDING_FUNC_IDX: usize = 0;

// Fiber completion state — written by task_first_entry, read by fiber_outcome.
static mut FIBER_DONE:      bool       = false;
static mut FIBER_OK:        bool       = false;
static mut FIBER_HAS_VALUE: bool       = false;
static mut FIBER_VALUE:     i64        = 0;
static mut FIBER_ERR:       InterpError = InterpError::MalformedCode;

// ── Assembly context switch ───────────────────────────────────────────────────
//
// Saves the six System V callee-saved registers (RBP, RBX, R12–R15) plus RSP
// to `*save_rsp`, then loads `load_rsp` and pops the same layout.
//
// Calling convention (System V AMD64):
//   RDI = save_rsp (*mut usize)   RSI = load_rsp (usize)
core::arch::global_asm!(
    ".globl task_context_switch",
    "task_context_switch:",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "mov qword ptr [rdi], rsp",
    "mov rsp, rsi",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
);

unsafe extern "C" {
    /// Switch stacks: save callee-saved regs + RSP to `*save_rsp`, load `load_rsp`.
    fn task_context_switch(save_rsp: *mut usize, load_rsp: usize);
}

// ---------------------------------------------------------------------------
// Preempt-resume trampoline
// ---------------------------------------------------------------------------
//
// Counterpart to the timer ISR stub's preempt path (interrupts/handlers.rs).
// When the watchdog force-suspends a task, the stub pushes the six
// callee-saved registers (the task's live rbp/rbx/r12–r15), records that
// frame in TASK_RSP[slot], and switches to the engine.  The frozen frame,
// from TASK_RSP[slot] upward, is:
//
//   [r15][r14][r13][r12][rbx][rbp]      ← pushed by the ISR stub
//   [rax][rcx][rdx][rsi][rdi][r8]..[r11] ← pushed by the timer ISR stub
//   [rip][cs][rflags]                    ← CPU IRET frame at interrupt time
//
// `resume_preempted(slot)` rebuilds the engine-side frame (so a later
// host_yield can switch back exactly like a normal yield), restores the
// task's registers, and `iretq`s into the middle of the task code.
//
// Calling convention: rdi = slot.  Does not return to the caller directly;
// control comes back here (via the yield path) only when the task next
// yields or completes — at which point the `ret`-equivalent lands the engine
// back in `resume_task`.

core::arch::global_asm!(
    ".globl resume_preempted",
    "resume_preempted:",
    // Engine side: build the same 6-push frame task_context_switch would,
    // so host_yield's switch-back restores the engine's callee-saved regs
    // and returns into resume_task.
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "mov qword ptr [rip + ENGINE_RSP], rsp",
    // Task side: load the frozen preempt frame.
    "lea rax, [rip + TASK_RSP]",
    "mov rsp, [rax + rdi*8]",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    // Caller-saved: the timer stub pushed rax first (lowest slot of the nine
    // is r11), so restore in exact reverse — identical to the stub's own
    // normal-path pop sequence.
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

unsafe extern "C" {
    /// Re-enter a watchdog-preempted task: restores its frozen register
    /// frame and `iretq`s back into the task code.
    fn resume_preempted(slot: usize);
}

// ── Fiber entry point ─────────────────────────────────────────────────────────
//
// Called (via `ret` from task_context_switch) the first time a task fiber is
// entered.  Runs the WASM entry function on the task's private stack, records
// the outcome, then switches back to the engine stack.

unsafe extern "C" fn task_first_entry() {
    let slot     = CURRENT_TASK_SLOT;
    let func_idx = PENDING_FUNC_IDX;

    let inst = POOL[slot].inst.assume_init_mut();
    match inst.interp.call(func_idx) {
        Ok(()) => {
            FIBER_DONE      = true;
            FIBER_OK        = true;
            let top         = inst.interp.top();
            FIBER_HAS_VALUE = top.is_some();
            FIBER_VALUE     = top.unwrap_or(0);
        }
        Err(InterpError::Exited) => {
            FIBER_DONE      = true;
            FIBER_OK        = true;
            FIBER_HAS_VALUE = false;
        }
        Err(e) => {
            FIBER_DONE = true;
            FIBER_OK   = false;
            FIBER_ERR  = e;
        }
    }
    // Switch back to the engine.  TASK_RSP[slot] is written here but won't be
    // used again (the task is done); the engine reads FIBER_DONE / FIBER_OK.
    task_context_switch(&raw mut TASK_RSP[slot], ENGINE_RSP);
    unreachable!()
}

/// Decode the fiber outcome after a context switch back to the engine.
unsafe fn fiber_outcome() -> Result<TaskResult, RunError> {
    if !FIBER_DONE {
        return Ok(TaskResult::Yielded);
    }
    if FIBER_OK {
        let v = if FIBER_HAS_VALUE { Some(FIBER_VALUE) } else { None };
        Ok(TaskResult::Completed(v))
    } else {
        Err(RunError::Interp(FIBER_ERR))
    }
}

// ── Args buffer ──────────────────────────────────────────────────────────────
//
// Holds the raw argument string for the currently-running module so that
// `args_get` can copy it into linear memory.  Set by the shell `run` command
// before spawning; cleared to empty at the start of each spawn.

const ARGS_CAP: usize = 128;
static mut ARGS_BUF: [u8; ARGS_CAP] = [0u8; ARGS_CAP];
static mut ARGS_LEN: usize = 0;

pub fn set_args(args: &str) {
    unsafe {
        // Split the space-joined string back into individual args
        let individual_args: Vec<&str> = args.split_whitespace().collect();
        
        let mut offset = 0;
        for arg in individual_args {
            let bytes = arg.as_bytes();
            let len = bytes.len();
            
            if offset + len + 1 > ARGS_CAP {
                break; // Out of space
            }
            
            ARGS_BUF[offset..offset + len].copy_from_slice(bytes);
            offset += len;
            ARGS_BUF[offset] = 0; // null terminate this arg
            offset += 1;
        }
        
        // Add final double null
        if offset + 1 <= ARGS_CAP {
            ARGS_BUF[offset] = 0;
            ARGS_BUF[offset + 1] = 0;
            ARGS_LEN = offset + 2;
        } else if offset <= ARGS_CAP {
            ARGS_BUF[offset] = 0;
            ARGS_LEN = offset + 1;
        }
    }
}

// ── Cooperative yield channel ─────────────────────────────────────────────────

/// Set by `host_sleep_ms` when a task yields via sleep; consumed by
/// `task::task_step` to schedule the wake tick.  Zero means plain yield.
static PENDING_SLEEP_MS: AtomicU32 = AtomicU32::new(0);

/// Take the pending sleep duration (ms) set by the last `sleep_ms` call, if any.
/// Resets the global to 0. Called by `task::task_step` after a `Yielded` result.
pub fn take_pending_sleep_ms() -> u32 {
    PENDING_SLEEP_MS.swap(0, Ordering::Relaxed)
}

// ── Capacity limits ───────────────────────────────────────────────────────────

/// Maximum WASM pages (64 KiB each) any module may request.
pub const MAX_MEM_PAGES: u32  = 512;
/// Maximum simultaneously live instances.
///
/// Raised 2 → 8 in DE epic Sprint 0 (docs/DE_Agile_plan.md): the desktop WM
/// holds one slot, so 2 left room for exactly one app.  The cost is
/// `SLOT_MEM` — 8 × 32 MiB = 256 MiB of BSS — so QEMU must boot with at
/// least 1 GiB (`-m 1G` in `tools/run-qemu.sh` and `tools/mcp-qemu`).
pub const MAX_INSTANCES: usize = 8;
const PAGE_SIZE: usize = 65536;

// ── Per-slot memory pool ──────────────────────────────────────────────────────

/// Each pool slot owns a dedicated memory region so instances never share RAM.
/// Only the first `mem_pages * PAGE_SIZE` bytes of each slot are used.
// SAFETY: accessed only from the single kernel thread; no preemption.
static mut SLOT_MEM: [[u8; MAX_MEM_PAGES as usize * PAGE_SIZE]; MAX_INSTANCES] =
    [[0u8; MAX_MEM_PAGES as usize * PAGE_SIZE]; MAX_INSTANCES];

// ── Host function registry ────────────────────────────────────────────────────

/// Maximum number of host functions that can be registered.
/// Raised 48 → 64 in WM epic Sprint 1 (graphics fast paths + GUI mode),
/// 64 → 96 in DE epic Sprint 0 (task lifecycle, fs_list, console capture,
/// input routing — registry 54 → 63 with headroom for Sprint 3's surfaces).
pub const MAX_HOST_FUNCS: usize = 96;

#[derive(Clone, Copy)]
struct HostEntry {
    module: &'static str,
    name:   &'static str,
    func:   HostFn,
}

const EMPTY_ENTRY: Option<HostEntry> = None;
static mut HOST_REGISTRY: [Option<HostEntry>; MAX_HOST_FUNCS] = [EMPTY_ENTRY; MAX_HOST_FUNCS];
static mut HOST_COUNT:    usize = 0;

/// Register a named host function.  Called at boot before any module is run.
/// Silently ignores registration if the registry is full.
pub fn register_host(module: &'static str, name: &'static str, func: HostFn) {
    unsafe {
        if HOST_COUNT < MAX_HOST_FUNCS {
            HOST_REGISTRY[HOST_COUNT] = Some(HostEntry { module, name, func });
            HOST_COUNT += 1;
        }
    }
}

fn lookup_host(module: &str, name: &str) -> Option<HostFn> {
    unsafe {
        for i in 0..HOST_COUNT {
            if let Some(e) = HOST_REGISTRY[i] {
                if e.module == module && e.name == name {
                    return Some(e.func);
                }
            }
        }
    }
    None
}

// ── Error type ────────────────────────────────────────────────────────────────

/// Errors that can be returned by [`spawn`], [`start_task`], [`resume_task`],
/// or the convenience wrapper [`run`].
pub enum RunError {
    /// The WASM binary could not be parsed (see [`LoadError`]).
    Load(LoadError),
    /// A runtime trap occurred during execution (see [`InterpError`]).
    Interp(InterpError),
    /// The named export was not found in the module.
    EntryNotFound,
    /// The module requests more linear memory than [`MAX_MEM_PAGES`] pages.
    MemoryTooLarge,
    /// All [`MAX_INSTANCES`] pool slots are occupied.
    PoolFull,
    /// The module imports a function that is not in the host registry.
    ImportNotFound,
    /// Execution was terminated by a Ctrl+C kill request.
    Killed,
}

impl RunError {
    pub fn as_str(&self) -> &'static str {
        match self {
            RunError::Load(e)        => e.as_str(),
            RunError::Interp(e)      => e.as_str(),
            RunError::EntryNotFound  => "entry point not found in exports",
            RunError::MemoryTooLarge => "module requests more memory than the kernel allows",
            RunError::PoolFull       => "instance pool is full",
            RunError::ImportNotFound => "module imports an unregistered host function",
            RunError::Killed         => "killed (Ctrl-C)",
        }
    }
}

// ── Built-in host functions ───────────────────────────────────────────────────

/// `print(ptr: i32, len: i32)` — write UTF-8 bytes from linear memory.
fn host_print(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 2 { return Err(InterpError::StackUnderflow); }
    let len = vstack[*vsp - 1] as usize;
    let ptr = vstack[*vsp - 2] as usize;
    *vsp -= 2;
    let end = ptr.saturating_add(len).min(mem.len());

    if let Ok(s) = core::str::from_utf8(&mem[ptr..end]) {
        crate::print!("{}", s);
        // DE epic: mirror task output into the console capture ring.
        capture_console(s.as_bytes());
    }
    Ok(())
}

/// DE epic (Sprint 0): mirror a chunk of *task* output into the calling
/// task's console capture ring.  No-op unless the task was spawned with the
/// capture flag (`env.task_spawn` bit 0) — shell and kernel `print!` output
/// never passes through here, so only captured tasks' bytes land in rings.
fn capture_console(bytes: &[u8]) {
    let slot = unsafe { CURRENT_TASK_SLOT };
    crate::wasm::console::push(slot, bytes);
}

/// `println!` + console capture for one whole formatted line (the `fmt_*`
/// helpers and `print_int`/`print_i64`/`print_hex` all end in a newline).
fn print_line_capture(s: &str) {
    crate::println!("{}", s);
    capture_console(s.as_bytes());
    capture_console(b"\n");
}

/// `print_int(n: i32)` — print a decimal integer followed by a newline.
fn host_print_int(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let n = vstack[*vsp - 1] as i32;
    *vsp -= 1;
    fmt_i32(n);
    Ok(())
}

/// `yield()` — cooperatively surrender the CPU to the scheduler.
///
/// Switches from the task's private fiber stack to the engine stack.  The task
/// resumes transparently when `resume_task` switches back.  Because the native
/// call chain is frozen on the task stack, the JIT (and interpreter) see this
/// as a normal host-function return — no `Err(Yielded)` propagation needed.
fn host_yield(_vstack: &mut [i64], _vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    unsafe {
        save_task_jit_state(CURRENT_TASK_SLOT); // freeze JIT host-call state (IPC epic, Sprint 1)
        FIBER_DONE = false;
        task_context_switch(&raw mut TASK_RSP[CURRENT_TASK_SLOT], ENGINE_RSP);
    }
    Ok(())
}

/// Trap codes carried by JIT-emitted calls to [`jit_trap`].
///
/// Each trapping opcode bakes its code into the call site as an immediate, so
/// the stub picks the matching `InterpError` without a runtime lookup table.
pub const JIT_TRAP_UNREACHABLE: u64 = 0;
pub const JIT_TRAP_DIV_BY_ZERO: u64 = 1;
pub const JIT_TRAP_MEM_OOB:     u64 = 2;
pub const JIT_TRAP_UNCOMPILED:  u64 = 3;

/// Trap entry called from JIT'd code when the wasm body does something the
/// interpreter would trap on.  Mirrors the interpreter's `Err(InterpError)`:
/// mark the fiber failed and switch back to the engine, so `task_step`'s
/// `Err(_)` branch destroys the task and the shell prints `error: <message>`.
///
/// E1 Sprint 1 generalised this from a single `unreachable`-only stub.  The
/// JIT's *other* traps — zero divisor, out-of-bounds memory access, and a call
/// into a `JIT_FN_TABLE` slot the compiler rejected — each used to emit a plain
/// `return 0`, so a trapped module computed a wrong answer with no error and no
/// log line.  That is the bug class this whole stub exists to prevent; the
/// original `unreachable` case is why it was added at all (a userland `panic()`
/// — whose handler ends in `unreachable` — returned from the handler instead of
/// ending the task, and `gb-wasm` re-panicked in a loop until the guest
/// halted).
///
/// `detail` carries an opcode-specific payload: the absolute index of the
/// rejected function for [`JIT_TRAP_UNCOMPILED`], the failing effective address
/// for [`JIT_TRAP_MEM_OOB`], 0 otherwise.
#[no_mangle]
pub extern "C" fn jit_trap(code: u64, detail: u64) -> ! {
    let err = match code {
        JIT_TRAP_DIV_BY_ZERO => InterpError::DivisionByZero,
        JIT_TRAP_MEM_OOB     => {
            // `detail` is the failing effective address: the JIT leaves it in
            // RAX at the bounds check and `emit_trap` moves it across before
            // RAX is reused for the stub address.
            crate::println!("[jit] trap: memory access out of bounds (ea={:#x})", detail);
            InterpError::MemOutOfBounds
        }
        JIT_TRAP_UNCOMPILED  => {
            // Name the hole.  A silent `return 0` from an uncompiled slot is
            // indistinguishable from a callee that legitimately returns 0, so
            // the index has to reach the serial log or the trap is undiagnosable.
            crate::println!(
                "[jit] trap: call to uncompiled fn abs={} (rejected at load)", detail
            );
            InterpError::UncompiledFunction
        }
        _ => InterpError::Unreachable,
    };
    trap_fiber(err)
}

/// Mark the running fiber failed with `err` and switch back to the engine, so
/// `task_step`'s `Err(_)` branch destroys the task and the shell prints
/// `error: <message>`.  Never returns.
///
/// This is the Rust-side half of the trap path: [`jit_trap`] is the
/// `extern "C"` entry JIT-emitted code calls, but kernel code that already
/// knows the exact `InterpError` — the `call_indirect` dispatch trampoline, for
/// instance — calls this directly instead of round-tripping through a numeric
/// code.
///
/// E1 Sprint 1: the trampoline's failure paths used to set `JIT_YIELDED` and
/// `return 0`.  The yield flag made the engine *resume* the task, which re-ran
/// the identical failing call and yielded again — an infinite loop rather than
/// a trap, and with no error line at all.
pub fn trap_fiber(err: InterpError) -> ! {
    unsafe {
        FIBER_DONE = true;
        FIBER_OK   = false;
        FIBER_ERR  = err;
        task_context_switch(&raw mut TASK_RSP[CURRENT_TASK_SLOT], ENGINE_RSP);
    }
    // The switch above does not return to this fiber.  If it ever did, halting
    // is safer than resuming a task that just trapped.
    loop {
        core::hint::spin_loop();
    }
}
fn host_sleep_ms(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let ms = vstack[*vsp - 1] as i32;
    *vsp -= 1;
    PENDING_SLEEP_MS.store(ms.max(0) as u32, Ordering::Relaxed);
    unsafe {
        save_task_jit_state(CURRENT_TASK_SLOT); // freeze JIT host-call state (IPC epic, Sprint 1)
        FIBER_DONE = false;
        task_context_switch(&raw mut TASK_RSP[CURRENT_TASK_SLOT], ENGINE_RSP);
    }
    Ok(())
}

/// `print_i64(n: i64)` — print a signed 64-bit integer followed by a newline.
fn host_print_i64(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let n = vstack[*vsp - 1];
    *vsp -= 1;
    fmt_i64(n);
    Ok(())
}

/// `print_char(c: i32)` — print a single ASCII character (low byte of c).
fn host_print_char(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let c = (vstack[*vsp - 1] & 0xFF) as u8;
    *vsp -= 1;
    if let Ok(s) = core::str::from_utf8(core::slice::from_ref(&c)) {
        crate::print!("{}", s);
        capture_console(s.as_bytes());
    }
    Ok(())
}

/// `print_hex(n: i32)` — print i32 as zero-padded 8-digit hex (e.g. `0x0000002A`).
fn host_print_hex(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let n = vstack[*vsp - 1] as u32;
    *vsp -= 1;
    fmt_hex(n);
    Ok(())
}

/// `uptime_ms() → i32` — milliseconds since TSC calibration (sub-ms accurate).
fn host_uptime_ms(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let ms = crate::drivers::pit::uptime_ms().min(i32::MAX as i64);
    vstack[*vsp] = ms;
    *vsp += 1;
    Ok(())
}

/// `wasm_opcount() → i64` — total WASM opcodes dispatched since boot.
fn host_wasm_opcount(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    vstack[*vsp] = unsafe { crate::wasm::interp::OPCODE_COUNT as i64 };
    *vsp += 1;
    Ok(())
}

/// `jit_oob_count() → i64` — JIT OOB-trap fires since last module spawn.
fn host_jit_oob_count(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    #[cfg(feature = "kernel_jit")]
    { vstack[*vsp] = unsafe { crate::jit::compile::JIT_OOB_COUNT as i64 }; }
    #[cfg(not(feature = "kernel_jit"))]
    { vstack[*vsp] = 0; }
    *vsp += 1;
    Ok(())
}

/// `jit_ci_count() → i64` — total call_indirect dispatches.
fn host_jit_ci_count(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    #[cfg(feature = "kernel_jit")]
    { vstack[*vsp] = unsafe { crate::jit::compile::JIT_CALL_INDIRECT_COUNT as i64 }; }
    #[cfg(not(feature = "kernel_jit"))]
    { vstack[*vsp] = 0; }
    *vsp += 1;
    Ok(())
}

/// `jit_ci_no_jit_count() → i64` — call_indirect dispatches where callee wasn't JIT-compiled.
fn host_jit_ci_no_jit_count(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    #[cfg(feature = "kernel_jit")]
    { vstack[*vsp] = unsafe { crate::jit::compile::JIT_CI_NO_JIT_COUNT as i64 }; }
    #[cfg(not(feature = "kernel_jit"))]
    { vstack[*vsp] = 0; }
    *vsp += 1;
    Ok(())
}

/// `jit_miss_count() → i64` — interpreter entries for functions expected to be
/// JIT-compiled (reset at each module spawn).  Target for a fully JIT'd module:
/// zero.  A non-zero, growing value means a silent regression to interpreter
/// fallback that would otherwise be invisible without a debugger.
fn host_jit_miss_count(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    #[cfg(feature = "kernel_jit")]
    { vstack[*vsp] = unsafe { crate::jit::compile::JIT_MISS_COUNT as i64 }; }
    #[cfg(not(feature = "kernel_jit"))]
    { vstack[*vsp] = 0; }
    *vsp += 1;
    Ok(())
}

/// `func_call_count() → i64` — total WASM `call` dispatches handled by the
/// interpreter (sum of the per-function `FUNC_CALL_COUNT` table).  Calls that
/// go JIT→JIT through the function table never reach the interpreter and are
/// not counted, so a steady-state JIT'd module sits near zero; a large value
/// localises a hot interpreter path (e.g. an interpreted entry loop).
fn host_func_call_count(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let total: u64 = unsafe {
        // Raw-pointer read: avoids the `static_mut_refs` lint that `.iter()`
        // on a mutable static triggers (single kernel thread; the only writer
        // is interpreter dispatch on this same call chain).
        let arr = core::ptr::addr_of!(crate::wasm::interp::FUNC_CALL_COUNT) as *const u32;
        let mut sum = 0u64;
        for i in 0..MAX_FUNCS {
            sum += arr.add(i).read() as u64;
        }
        sum
    };
    vstack[*vsp] = total.min(i64::MAX as u64) as i64;
    *vsp += 1;
    Ok(())
}

/// `exit(code: i32)` — terminate the module cleanly (treated as normal return).
fn host_exit(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let code = vstack[*vsp - 1] as i32;
    *vsp -= 1;
    // DE epic: the caller's code is the task's exit status — record it for
    // `env.task_exit_code` (it used to be consumed and thrown away).
    // `CURRENT_TASK_SLOT` is this task's pool handle (set before its fiber runs).
    note_exit_code(unsafe { CURRENT_TASK_SLOT }, code);
    Err(InterpError::Exited)
}

/// `read_char() → i32` — non-blocking: returns the raw PS/2 scancode of a
/// pressed key, or 0 if no key is pending.
fn host_read_char(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    use crate::drivers::keyboard::{try_sc};

    // Pump the i8042 (sole reader of 0x60) so polling tasks see keys at
    // full immediacy — a task that polls without yielding is otherwise only
    // serviced between watchdog quanta.  Idle cost: one status-port read.
    crate::drivers::mouse::pump();

    let code: i32 = if let Some(k) = try_sc() {
        // E2 epic (Sprint 0): the raw-scancode input path also feeds the
        // global gamepad state — a synchronous-`run` app that polls
        // `read_char` per frame drives the gamepad API without any focus
        // routing.  (The focused path updates the state through the routing
        // hook instead; a focused task's `read_char` never sees a routed
        // key, so the two paths cannot double-update.)
        gamepad::press_scancode(k);
        k.into()
    } else {
        0
    };


    vstack[*vsp] = code as i64;
    *vsp += 1;
    Ok(())
}

/// `read_line(ptr: i32, cap: i32) → i32`
/// Read a line of keyboard input (terminated by Enter) into linear memory.
/// Characters are echoed to the screen. Backspace removes the last character.
/// Returns the number of bytes written (not including any terminator).
/// Returns -1 if `ptr+cap` exceeds memory bounds.
fn host_read_line(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 2 { return Err(InterpError::StackUnderflow); }
    let cap = vstack[*vsp - 1] as usize;
    let ptr = vstack[*vsp - 2] as usize;
    *vsp -= 2;

    let end = ptr.saturating_add(cap);
    if end > mem.len() {
        vstack[*vsp] = -1i64;
        *vsp += 1;
        return Ok(());
    }

    use crate::drivers::keyboard::{try_next_key, Key};
    let mut len = 0usize;
    loop {
        // Spin loop inside a task fiber: pump the i8042 here (the scheduler's
        // periodic pump doesn't run while this task owns the CPU) so PS/2
        // keys keep flowing into the keyboard queues.
        crate::drivers::mouse::pump();
        if let Some(key) = try_next_key(){
            match key {
                Key::Enter => {
                    crate::println!();
                    break;
                }
                Key::Backspace => {
                    if len > 0 {
                        len -= 1;
                        // Overwrite the last char on screen with a space.
                        crate::print!("\x08 \x08");
                    }
                }
                Key::Char(c) if (c as u32) < 128 => {
                    if len < cap {
                        mem[ptr + len] = c as u8;
                        len += 1;
                        crate::print!("{}", c);
                    }
                }
                Key::ArrowLeft => {},
                Key::ArrowRight => {},
                Key::ArrowUp => {},
                Key::ArrowDown => {},
                Key::Delete => {},
                Key::Home => {},
                Key::End => {},
                _ => {}
            }
        }
    }

    vstack[*vsp] = len as i64;
    *vsp += 1;
    Ok(())
}

/// `fs_read(name_ptr: i32, name_len: i32, buf_ptr: i32, buf_cap: i32) → i32`
/// Copy a file from the in-memory file table into linear memory.
/// Returns the number of bytes written, or -1 if the file is not found or the
/// buffer is too small / out of bounds.
fn host_fs_read(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 4 { return Err(InterpError::StackUnderflow); }
    let buf_cap  = vstack[*vsp - 1] as usize;
    let buf_ptr  = vstack[*vsp - 2] as usize;
    let name_len = vstack[*vsp - 3] as usize;
    let name_ptr = vstack[*vsp - 4] as usize;
    *vsp -= 4;

    let result: i64 = 'done: {
        // Validate name slice.
        let name_end = name_ptr.saturating_add(name_len);
        if name_end > mem.len() {
            crate::println!("[fs_read] name OOB: name_ptr={} name_len={} name_end={} mem_len={}", name_ptr, name_len, name_end, mem.len());
            break 'done -1;
        }
        let name = match core::str::from_utf8(&mem[name_ptr..name_end]) {
            Ok(s) => s,
            Err(_) => { crate::println!("[fs_read] name not utf8"); break 'done -1; }
        };
        // Look up the file.
        let data = match crate::fs::find_file(name) {
            Some(d) => d,
            None => { crate::println!("[fs_read] file not found: '{}'", name); break 'done -1; }
        };
        // Validate destination buffer fits within physically-allocated memory.
        // SLOT_MEM is statically allocated to MAX_MEM_PAGES * PAGE_SIZE bytes per
        // slot, so buf_end up to that limit is always backed by real memory even
        // when JIT_MEM_LEN/current_pages is smaller.  Some userland allocators
        // (notably wee_alloc with large allocations) hand out pointers past the
        // current memory.size after only a partial memory.grow; auto-extend the
        // visible WASM memory to cover the buffer rather than failing the read.
        let buf_end = buf_ptr.saturating_add(buf_cap);
        let max_bytes = MAX_MEM_PAGES as usize * PAGE_SIZE;
        if buf_end > max_bytes || data.len() > buf_cap {
            crate::println!("[fs_read] buf OOB or size mismatch: buf_ptr={} buf_cap={} buf_end={} max_bytes={} data_len={}", buf_ptr, buf_cap, buf_end, max_bytes, data.len());
            break 'done -1;
        }
        if buf_end > mem.len() {
            // Grow the WASM-visible memory to cover the buffer.  Physical
            // memory is already allocated, so we just bump the bookkeeping.
            let needed_pages = buf_end.div_ceil(PAGE_SIZE);
            let new_mem_len  = needed_pages * PAGE_SIZE;
            #[cfg(feature = "kernel_jit")]
            unsafe {
                if (needed_pages as u64) > crate::jit::compile::JIT_CURRENT_PAGES {
                    crate::jit::compile::JIT_CURRENT_PAGES = needed_pages as u64;
                    crate::jit::compile::JIT_MEM_LEN       = new_mem_len;
                }
            }
            // Use a raw pointer to write past mem.len(); the underlying SLOT_MEM
            // backs the full max range and the bookkeeping above is now in sync.
            let base = mem.as_mut_ptr();
            unsafe {
                core::ptr::copy_nonoverlapping(data.as_ptr(), base.add(buf_ptr), data.len());
            }
        } else {
            mem[buf_ptr..buf_ptr + data.len()].copy_from_slice(data);
        }
        data.len() as i64
    };

    vstack[*vsp] = result;
    *vsp += 1;
    Ok(())
}

/// `fs_write(name_ptr: i32, name_len: i32, buf_ptr: i32, buf_len: i32) → i32`
/// Write bytes from linear memory to the filesystem (in-memory table + FAT).
/// Returns 0 on success, -1 on failure (bad pointers, write pool exhausted, etc.).
fn host_fs_write(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 4 { return Err(InterpError::StackUnderflow); }
    let buf_len  = vstack[*vsp - 1] as usize;
    let buf_ptr  = vstack[*vsp - 2] as usize;
    let name_len = vstack[*vsp - 3] as usize;
    let name_ptr = vstack[*vsp - 4] as usize;
    *vsp -= 4;

    let result: i64 = 'done: {
        let name_end = name_ptr.saturating_add(name_len);
        let buf_end  = buf_ptr.saturating_add(buf_len);
        if name_end > mem.len() || buf_end > mem.len() { break 'done -1; }

        // Copy name out of (mutable) linear memory before we need to borrow `mem`.
        let mut name_buf = [0u8; 64];
        let nlen = name_len.min(64);
        name_buf[..nlen].copy_from_slice(&mem[name_ptr..name_ptr + nlen]);
        let name = match core::str::from_utf8(&name_buf[..nlen]) {
            Ok(s) => s, Err(_) => break 'done -1,
        };

        // Allocate a static write-pool slot and copy the data into it.
        let data = &mem[buf_ptr..buf_ptr + buf_len];
        let static_data = match crate::fs::alloc_write_buf(data) {
            Some(s) => s, None => break 'done -1,
        };

        // Remove any existing entry so the new one takes precedence.
        crate::fs::remove_file(name);
        crate::fs::register_file(name, static_data);

        // Best-effort flush to FAT (ignore errors — in-memory table is already updated).
        crate::fs::fat::fat_write_file(name, static_data);

        0i64
    };

    vstack[*vsp] = result;
    *vsp += 1;
    Ok(())
}

/// `args_get(buf_ptr: i32, buf_cap: i32) → i32`
/// Copy the current module's argument string into linear memory.  Each
/// argument is NUL-terminated and the string ends with a second NUL (see
/// [`set_args`]).  Returns the string's byte length; if the destination
/// buffer is out of bounds or too small, nothing is copied but the length
/// is still returned.
fn host_args_get(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 2 { return Err(InterpError::StackUnderflow); }
    let cap = vstack[*vsp - 1] as usize;
    let ptr = vstack[*vsp - 2] as usize;
    *vsp -= 2;

    let result: i64 = unsafe {
        let len = ARGS_LEN;
        let end = ptr.saturating_add(len);
        if end > mem.len() || len > cap {
            len as i64
        } else {
            mem[ptr..ptr + len].copy_from_slice(&ARGS_BUF[..len]);
            len as i64
        }
    };

    vstack[*vsp] = result;
    *vsp += 1;
    Ok(())
}

/// `fs_size(name_ptr: i32, name_len: i32) → i32`
/// Return the byte length of a file in the in-memory table, or -1 if not found.
fn host_fs_size(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 2 { return Err(InterpError::StackUnderflow); }
    let name_len = vstack[*vsp - 1] as usize;
    let name_ptr = vstack[*vsp - 2] as usize;
    *vsp -= 2;

    let result: i64 = {
        let name_end = name_ptr.saturating_add(name_len);
        if name_end > mem.len() {
            -1
        } else {
            match core::str::from_utf8(&mem[name_ptr..name_end]) {
                Ok(name) => match crate::fs::find_file(name) {
                    Some(data) => data.len() as i64,
                    None       => -1,
                },
                Err(_) => -1,
            }
        }
    };

    vstack[*vsp] = result;
    *vsp += 1;
    Ok(())
}

/// `fb_set_pixel(x: i32, y: i32, rgb: i32)` — write one pixel to the framebuffer.
///
/// `x` and `y` are pixel coordinates (top-left origin).  `rgb` is packed as
/// `0x00RRGGBB`.  The kernel converts to the actual pixel format (BGR or RGB)
/// automatically.  Out-of-bounds coordinates are silently ignored.
fn host_fb_set_pixel(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 3 { return Err(InterpError::StackUnderflow); }
    let rgb = vstack[*vsp - 1] as u32;
    let y   = vstack[*vsp - 2] as i32;
    let x   = vstack[*vsp - 3] as i32;
    *vsp -= 3;
    crate::vga::set_pixel(x, y, rgb);
    Ok(())
}

/// `fb_present()` — present the rendered frame to the display.  With the WM
/// holding GUI mode the framebuffer is double buffered, so this copies the
/// back buffer over the physical one in one shot; outside GUI mode it is a
/// no-op (draws go straight to the front buffer).
fn host_fb_present(_vstack: &mut [i64], _vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    crate::vga::present();
    Ok(())
}

/// `fb_present_area(x, y, w, h)` — present only the given rect of the render
/// target to the display.  Display memory is slow to write, so presenting the
/// whole frame on every damage redraw costs more than the redraw; this keeps
/// the present proportional to the region that actually changed.
fn host_fb_present_area(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 4 { return Err(InterpError::StackUnderflow); }
    let h = vstack[*vsp - 1] as i32;
    let w = vstack[*vsp - 2] as i32;
    let y = vstack[*vsp - 3] as i32;
    let x = vstack[*vsp - 4] as i32;
    *vsp -= 4;
    crate::vga::present_area(x, y, w, h);
    Ok(())
}

/// `mouse_state() → i64` — packed PS/2 cursor state (WM epic, Sprint 0):
/// bits 0–15 = x, bits 16–31 = y (absolute framebuffer pixels, clamped to
/// the screen), bits 32–34 = button mask (bit0 left, bit1 right, bit2
/// middle).  Updated by the scheduler's `mouse::pump()` every iteration.
fn host_mouse_state(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let (x, y, buttons, _packets) = crate::drivers::mouse::state();
    let packed = (x as u32 as i64)
        | ((y as u32 as i64) << 16)
        | ((buttons as i64) << 32);
    vstack[*vsp] = packed;
    *vsp += 1;
    Ok(())
}

// ── fb_blit instrumentation ──────────────────────────────────────────────────
//
// Cumulative TSC cycles and call count for `host_fb_blit`, exposed via the
// `fb_blit_us` host fn so a userland frame report can attribute part of its
// per-frame time to the framebuffer blit (Sprint 6 audit item).

/// Cumulative TSC cycles spent inside the blit call.
static FB_BLIT_CYCLES: AtomicU64 = AtomicU64::new(0);
/// Number of `fb_blit` calls since boot.
static FB_BLIT_CALLS: AtomicU64 = AtomicU64::new(0);

/// `fb_blit_us() → i64` — cumulative microseconds spent blitting the
/// framebuffer (TSC cycles / calibrated MHz).  Monotonic; take deltas in a
/// frame report to get µs/frame.
fn host_fb_blit_us(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let mhz = crate::drivers::pit::tsc_mhz().max(1);
    let us = FB_BLIT_CYCLES.load(Ordering::Relaxed) / mhz;
    vstack[*vsp] = us.min(i64::MAX as u64) as i64;
    *vsp += 1;
    Ok(())
}

/// `fb_blit_calls() → i64` — number of `fb_blit` calls since boot.
fn host_fb_blit_calls(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    vstack[*vsp] = FB_BLIT_CALLS.load(Ordering::Relaxed) as i64;
    *vsp += 1;
    Ok(())
}

/// DE epic (Sprint 5): GUI mode is held by a task other than `slot` — i.e. the
/// WM owns the screen — so an unattached `fb_blit` from `slot` would paint over
/// the desktop.  False when no task holds GUI mode (`task-run nes.wasm` with no
/// WM running keeps today's global path) or when `slot` holds it itself.
fn gui_owned_by_another(slot: usize) -> bool {
    unsafe { GUI_TASK_SLOT != usize::MAX && GUI_TASK_SLOT != slot }
}

/// One serial line per boot for a rejected unattached blit — a 60 fps app would
/// otherwise flood the console — then silence.  Serial is never muted, so the
/// rejection is visible even while the WM owns the screen.
static STOMP_NOTED: AtomicBool = AtomicBool::new(false);

fn note_unattached_blit(slot: usize) {
    if STOMP_NOTED.swap(true, Ordering::Relaxed) {
        return;
    }
    crate::println!(
        "[vga] fb_blit from task {} rejected: GUI mode is owned by another task (no window surface)",
        slot
    );
}

/// `fb_blit(ptr: i32, width: i32, height: i32)` — blit a packed 0x00RRGGBB
/// pixel buffer from WASM linear memory to the framebuffer in one lock cycle.
/// Pixels are stored as little-endian u32 values in WASM memory.
fn host_fb_blit(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 3 { return Err(InterpError::StackUnderflow); }
    let height = vstack[*vsp - 1] as usize;
    let width  = vstack[*vsp - 2] as usize;
    let ptr    = vstack[*vsp - 3] as usize;
    *vsp -= 3;

    let pixel_count = width.saturating_mul(height);
    let byte_count  = pixel_count.saturating_mul(4);
    let end = match ptr.checked_add(byte_count) {
        Some(e) if e <= mem.len() => e,
        _ => return Ok(()),
    };
    // Pass the raw byte slice — blit_rgb32 reads pixels via unaligned byte
    // accesses, so neither the WASM offset nor the host backing buffer need
    // any particular alignment.
    let t0 = crate::drivers::pit::rdtsc();
    // DE epic (Sprint 3): if this task owns a window surface, redirect the blit
    // into it (the WM composites the surface into a window); otherwise blit to
    // the global framebuffer exactly as before — `task-run nes` is unchanged.
    let slot = unsafe { CURRENT_TASK_SLOT };
    if let Some(idx) = crate::wasm::surface::surface_of_task(slot) {
        crate::wasm::surface::blit_frame(idx, &mem[ptr..end], width, height);
    } else if gui_owned_by_another(slot) {
        // DE epic (Sprint 5): GUI mode is held by another task (the WM) and this
        // one has no window surface, so blitting would paint straight over the
        // desktop — GUI mode mutes VGA *text*, not `fb_blit`.  Drop the blit and
        // log once instead of silently stomping (the app outside `GUI_APPS` in
        // the WM's table is the only way to get here; with the WM not running,
        // `gui_owned_by_another` is false and the global path is untouched).
        note_unattached_blit(slot);
    } else {
        crate::vga::blit_rgb32(&mem[ptr..end], width, height);
    }
    FB_BLIT_CYCLES.fetch_add(crate::drivers::pit::rdtsc().saturating_sub(t0), Ordering::Relaxed);
    FB_BLIT_CALLS.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

// ── WM epic, Sprint 1: graphics fast paths + GUI-mode ownership ───────────────

/// `fb_rect(x, y, w, h, rgb)` — fill a solid rectangle (`rgb` = `0x00RRGGBB`),
/// clipped to the screen.  One lock acquisition.
fn host_fb_rect(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 5 { return Err(InterpError::StackUnderflow); }
    let rgb = vstack[*vsp - 1] as u32;
    let h   = vstack[*vsp - 2] as i32;
    let w   = vstack[*vsp - 3] as i32;
    let y   = vstack[*vsp - 4] as i32;
    let x   = vstack[*vsp - 5] as i32;
    *vsp -= 5;
    crate::vga::fill_rect(x, y, w, h, rgb);
    Ok(())
}

/// `fb_text(x, y, ptr, len, fg, bg, scale)` — draw ASCII 32–126 from linear
/// memory at (`x`, `y`) using the kernel 8×8 FONT; non-printable bytes render
/// as space.  `fg`/`bg` are `0x00RRGGBB`; `scale` is clamped to 1 or 2.
fn host_fb_text(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 7 { return Err(InterpError::StackUnderflow); }
    let scale = vstack[*vsp - 1] as u32;
    let bg    = vstack[*vsp - 2] as u32;
    let fg    = vstack[*vsp - 3] as u32;
    let len   = vstack[*vsp - 4] as usize;
    let ptr   = vstack[*vsp - 5] as usize;
    let y     = vstack[*vsp - 6] as i32;
    let x     = vstack[*vsp - 7] as i32;
    *vsp -= 7;
    let end = ptr.saturating_add(len).min(mem.len());
    let s: &[u8] = if ptr <= end { &mem[ptr..end] } else { &[] };
    crate::vga::draw_text(x, y, s, fg, bg, scale);
    Ok(())
}

/// `fb_dims() → i64` — framebuffer `width | (height << 32)`.
fn host_fb_dims(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let (w, h) = crate::vga::dims();
    vstack[*vsp] = (w as u32 as i64) | ((h as u32 as i64) << 32);
    *vsp += 1;
    Ok(())
}

/// `fb_pixel(x, y) → i32` — read one pixel as `0x00RRGGBB`; 0 if out of
/// bounds.  WM-selftest golden-pixel assertion hook.
fn host_fb_pixel(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 2 { return Err(InterpError::StackUnderflow); }
    let y = vstack[*vsp - 1] as i32;
    let x = vstack[*vsp - 2] as i32;
    *vsp -= 2;
    // vstack slots are i64; the i32 result (0x00RRGGBB, top bit clear) is
    // zero-extended into the slot for the WASM caller to read as i32.
    vstack[*vsp] = crate::vga::get_pixel(x, y) as i64;
    *vsp += 1;
    Ok(())
}

/// `gui_acquire() → i32` — register the calling task as the exclusive screen
/// owner: while registered, kernel VGA text is suppressed (serial still logs
/// everything) and `clear` is gated.  Returns 0 on success, -1 if the screen
/// is already owned by another task.
fn host_gui_acquire(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let r = unsafe {
        if GUI_TASK_SLOT != usize::MAX {
            -1i64
        } else {
            GUI_TASK_SLOT = CURRENT_TASK_SLOT;
            crate::vga::set_gui_active(true);
            // Double buffer the display for the GUI owner: its draws land in the
            // back buffer and `fb_present` copies the frame over in one shot, so
            // the scanout never sees a partial (damage-only) repaint.
            crate::vga::begin_double_buffer();
            0i64
        }
    };
    vstack[*vsp] = r;
    *vsp += 1;
    Ok(())
}

/// `gui_release() → i32` — release the screen registration (owner only);
/// returns 0 on success, -1 otherwise.  Auto-release on task death makes this
/// optional cleanup.
fn host_gui_release(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let r = unsafe {
        if GUI_TASK_SLOT != usize::MAX && GUI_TASK_SLOT == CURRENT_TASK_SLOT {
            GUI_TASK_SLOT = usize::MAX;
            crate::vga::set_gui_active(false);
            // Back to single-buffered (draws go straight to the front) before
            // the wipe below, so the shell's terminal draws are visible.
            crate::vga::end_double_buffer();
            // Hand the screen back to the shell: wipe the WM frame so the
            // prompt redraws on a clean terminal instead of ghost pixels.
            crate::vga::clear_screen();
            0i64
        } else {
            -1i64
        }
    };
    vstack[*vsp] = r;
    *vsp += 1;
    Ok(())
}

fn host_net_listen(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let port = vstack[*vsp - 1] as u16;
    *vsp -= 1;

    let result = crate::drivers::netstack::with_network(|stack| {
        stack.tcp_listen(port)
    }).unwrap_or(None);

    vstack[*vsp] = match result {
        Some(idx) => idx as i64,
        None => -1i64,
    };
    *vsp += 1;
    Ok(())
}

fn host_net_connect(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 2 { return Err(InterpError::StackUnderflow); }
    let port = vstack[*vsp - 1] as u16;
    let ip_bytes = vstack[*vsp - 2] as u32;
    *vsp -= 2;

    let ip = crate::drivers::netstack::IpAddr::from_u32(ip_bytes);
    let result = crate::drivers::netstack::with_network(|stack| {
        stack.tcp_connect(ip, port)
    }).unwrap_or(None);

    vstack[*vsp] = match result {
        Some(idx) => idx as i64,
        None => -1i64,
    };
    *vsp += 1;
    Ok(())
}

fn host_net_send(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 3 { return Err(InterpError::StackUnderflow); }
    let len = vstack[*vsp - 1] as usize;
    let ptr = vstack[*vsp - 2] as usize;
    let handle = vstack[*vsp - 3] as usize;
    *vsp -= 3;

    let data = &mem[ptr..ptr.saturating_add(len)];
    let result = crate::drivers::netstack::with_network(|stack| {
        stack.tcp_send(handle, data)
    }).unwrap_or(Err(()));

    vstack[*vsp] = match result {
        Ok(n) => n as i64,
        Err(_) => -1i64,
    };
    *vsp += 1;
    Ok(())
}

fn host_net_recv(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 3 { return Err(InterpError::StackUnderflow); }
    let cap = vstack[*vsp - 1] as usize;
    let ptr = vstack[*vsp - 2] as usize;
    let handle = vstack[*vsp - 3] as usize;
    *vsp -= 3;

    let buf = &mut mem[ptr..ptr.saturating_add(cap)];
    let result = crate::drivers::netstack::with_network(|stack| {
        stack.tcp_recv(handle, buf)
    }).unwrap_or(Err(()));

    vstack[*vsp] = match result {
        Ok(n) => n as i64,
        Err(_) => -1i64,
    };
    *vsp += 1;
    Ok(())
}

fn host_net_close(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let handle = vstack[*vsp - 1] as usize;
    *vsp -= 1;

    let result = crate::drivers::netstack::with_network(|stack| {
        stack.tcp_close(handle)
    }).unwrap_or(Err(()));

    vstack[*vsp] = match result {
        Ok(()) => 0i64,
        Err(_) => -1i64,
    };
    *vsp += 1;
    Ok(())
}

fn host_net_set_ip(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let ip_bytes = vstack[*vsp - 1] as u32;
    *vsp -= 1;

    let ip = crate::drivers::netstack::IpAddr::from_u32(ip_bytes);
    crate::drivers::netstack::with_network(|stack| {
        stack.set_ip(ip);
    });

    vstack[*vsp] = 0i64;
    *vsp += 1;
    Ok(())
}

/// `net_accept(listen_handle: i32) → i32`
/// If the listening socket has completed a handshake, move the established
/// connection into a new slot, reset the listener, and return the new handle.
/// Returns -1 if the connection is not yet ready.
fn host_net_accept(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let handle = vstack[*vsp - 1] as usize;
    *vsp -= 1;

    let result = crate::drivers::netstack::with_network(|stack| {
        stack.tcp_accept(handle)
    }).unwrap_or(None);

    vstack[*vsp] = match result {
        Some(idx) => idx as i64,
        None      => -1i64,
    };
    *vsp += 1;
    Ok(())
}

/// `net_status(handle: i32) → i32`
/// Returns the current TCP socket state:
///   0 = closed/invalid, 1 = listening, 2 = handshaking, 3 = established,
///   4 = half-closed / teardown
fn host_net_status(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let handle = vstack[*vsp - 1] as usize;
    *vsp -= 1;

    let status = crate::drivers::netstack::with_network(|stack| {
        stack.tcp_status(handle)
    }).unwrap_or(0);

    vstack[*vsp] = status as i64;
    *vsp += 1;
    Ok(())
}

/// `net_get_ip() → i32`
/// Return the kernel's current IPv4 address as a u32 (little-endian octets,
/// same encoding as `net_connect`'s ip argument).  Returns 0 if DHCP has not
/// yet bound an address.
fn host_net_get_ip(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let ip = crate::drivers::netstack::with_network(|stack| stack.get_ip()).unwrap_or(0);
    vstack[*vsp] = ip as i64;
    *vsp += 1;
    Ok(())
}

/// `net_udp_bind(port: i32) → i32`
/// Bind a UDP socket to `port`.  Returns a handle (≥ 0) or -1 on failure.
fn host_net_udp_bind(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let port = vstack[*vsp - 1] as u16;
    *vsp -= 1;

    let result = crate::drivers::netstack::with_network(|stack| {
        stack.udp_bind(port)
    }).unwrap_or(None);

    vstack[*vsp] = match result {
        Some(idx) => idx as i64,
        None      => -1i64,
    };
    *vsp += 1;
    Ok(())
}

/// `net_udp_connect(handle: i32, ip: i32, port: i32) → i32`
/// Set the remote address/port for a bound UDP socket so `net_udp_send` knows
/// where to deliver datagrams.  Returns 0 on success, -1 on failure.
fn host_net_udp_connect(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 3 { return Err(InterpError::StackUnderflow); }
    let port     = vstack[*vsp - 1] as u16;
    let ip_bytes = vstack[*vsp - 2] as u32;
    let handle   = vstack[*vsp - 3] as usize;
    *vsp -= 3;

    let ip = crate::drivers::netstack::IpAddr::from_u32(ip_bytes);
    let result = crate::drivers::netstack::with_network(|stack| {
        stack.udp_connect(handle, ip, port)
    }).unwrap_or(Err(()));

    vstack[*vsp] = match result { Ok(()) => 0i64, Err(_) => -1i64 };
    *vsp += 1;
    Ok(())
}

/// `net_udp_send(handle: i32, ptr: i32, len: i32) → i32`
/// Send `len` bytes from linear memory via a UDP socket.
/// Returns bytes sent (≥ 0) or -1 on error.
fn host_net_udp_send(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 3 { return Err(InterpError::StackUnderflow); }
    let len    = vstack[*vsp - 1] as usize;
    let ptr    = vstack[*vsp - 2] as usize;
    let handle = vstack[*vsp - 3] as usize;
    *vsp -= 3;

    let end  = ptr.saturating_add(len).min(mem.len());
    let data = mem[ptr..end].to_vec();  // copy out before the closure borrows stack
    let result = crate::drivers::netstack::with_network(|stack| {
        stack.udp_send(handle, &data)
    }).unwrap_or(Err(()));

    vstack[*vsp] = match result { Ok(n) => n as i64, Err(_) => -1i64 };
    *vsp += 1;
    Ok(())
}

/// `net_udp_recv(handle: i32, ptr: i32, cap: i32) → i32`
/// Non-blocking receive into linear memory.
/// Returns bytes received, or 0 if no datagram is pending or an error
/// occurred.
fn host_net_udp_recv(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 3 { return Err(InterpError::StackUnderflow); }
    let cap    = vstack[*vsp - 1] as usize;
    let ptr    = vstack[*vsp - 2] as usize;
    let handle = vstack[*vsp - 3] as usize;
    *vsp -= 3;

    let end = ptr.saturating_add(cap).min(mem.len());
    let buf = &mut mem[ptr..end];
    let result = crate::drivers::netstack::with_network(|stack| {
        stack.udp_recv(handle, buf)
    }).unwrap_or(Err(()));

    vstack[*vsp] = match result { Ok(n) => n as i64, Err(_) => 0i64 };
    *vsp += 1;
    Ok(())
}

/// `net_udp_close(handle: i32) → i32`
/// Release a UDP socket slot.  Always returns 0.
fn host_net_udp_close(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let handle = vstack[*vsp - 1] as usize;
    *vsp -= 1;

    crate::drivers::netstack::with_network(|stack| stack.udp_close(handle));

    vstack[*vsp] = 0i64;
    *vsp += 1;
    Ok(())
}

// ── IPC host functions ("ipc" namespace) ──────────────────────────────────────
//
// Inter-task RPC (docs/IPC_Agile_plan.md).  The mailbox state machine lives
// in `super::ipc` (pure, host-side testable); these wrappers add the kernel
// couplings it deliberately avoids: bounds-checked copies out of the
// caller's linear memory, task-name / export resolution, the PIT deadline,
// and the fiber switch that blocks a caller.

/// Mailboxes are keyed by pool slot, so the IPC slot count must match the
/// engine pool.
const _: () = assert!(ipc::IPC_SLOTS == MAX_INSTANCES);

/// Bounds-checked `(ptr, len)` → slice of module linear memory.  Negative
/// ptr/len, arithmetic overflow, and out-of-range all yield `None`.
fn ipc_mem_slice<'a>(mem: &'a [u8], ptr: i64, len: i64) -> Option<&'a [u8]> {
    if ptr < 0 || len < 0 { return None; }
    let start = ptr as usize;
    let end = start.checked_add(len as usize)?;
    mem.get(start..end)
}

/// `ipc.call(callee_name_ptr, callee_name_len, func_name_ptr, func_name_len,
///           args_ptr, argc, timeout_ms) → i64`
///
/// Blocking inter-task RPC.  Fast-path failures (foreground context, argc,
/// bad pointers, unknown callee, self-call, missing export) return a
/// negative error code without blocking.  Otherwise the request is copied
/// into the callee's kernel mailbox and the task blocks through the same
/// fiber switch `env.yield` uses; it resumes — with the callee's result, a
/// timeout, or a dead-callee error — inside this host fn when the kernel
/// unblocks it.  `timeout_ms ≤ 0` blocks forever.
fn host_ipc_call(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 7 { return Err(InterpError::StackUnderflow); }
    let timeout_ms = vstack[*vsp - 1] as i32;
    let argc       = vstack[*vsp - 2];
    let args_ptr   = vstack[*vsp - 3];
    let fn_len     = vstack[*vsp - 4];
    let fn_ptr     = vstack[*vsp - 5];
    let cl_len     = vstack[*vsp - 6];
    let cl_ptr     = vstack[*vsp - 7];
    *vsp -= 7;

    let caller = unsafe { CURRENT_TASK_SLOT };

    // Fast-path error: record the status (for `ipc.status`), push the code.
    macro_rules! ipc_fail {
        ($code:expr) => {{
            ipc::note_error(caller, $code);
            if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
            vstack[*vsp] = $code as i64;
            *vsp += 1;
            return Ok(());
        }};
    }

    // Only registered tasks can block: a foreground `engine::run` module
    // executes inside the shell's poll turn, where the scheduler never steps
    // the callee — an RPC from that context could never be answered.
    if !crate::wasm::task::is_task_slot(caller) { ipc_fail!(ipc::ERR_FOREGROUND); }
    if argc < 0 || argc > ipc::MAX_IPC_ARGS as i64 { ipc_fail!(ipc::ERR_ARGC); }

    // Callee name → live task → pool slot.
    let callee_name = match ipc_mem_slice(mem, cl_ptr, cl_len) {
        Some(s) => s, None => ipc_fail!(ipc::ERR_BAD_PTR),
    };
    let callee = match crate::wasm::task::find_by_name(callee_name)
        .and_then(crate::wasm::task::instance_of)
    {
        Some(h) => h, None => ipc_fail!(ipc::ERR_NO_TASK),
    };
    if callee == caller { ipc_fail!(ipc::ERR_SELF); }

    // Function name + i32 arg array, copied out of caller memory.
    let func_name = match ipc_mem_slice(mem, fn_ptr, fn_len) {
        Some(s) => s, None => ipc_fail!(ipc::ERR_BAD_PTR),
    };
    let argc_us = argc as usize;
    let args_mem = match ipc_mem_slice(mem, args_ptr, argc_us as i64 * 4) {
        Some(s) => s, None => ipc_fail!(ipc::ERR_BAD_PTR),
    };
    let mut arg_vals = [0i32; ipc::MAX_IPC_ARGS];
    for i in 0..argc_us {
        arg_vals[i] = i32::from_le_bytes([
            args_mem[i * 4], args_mem[i * 4 + 1], args_mem[i * 4 + 2], args_mem[i * 4 + 3],
        ]);
    }

    // Validate the export against the callee module before blocking, so the
    // callee never sees a request it can't dispatch (`start_task` re-parses
    // exports the same way).
    {
        let bytes  = unsafe { POOL[callee].inst.assume_init_ref().bytes };
        let module = match load(bytes) { Ok(m) => m, Err(_) => ipc_fail!(ipc::ERR_NO_EXPORT) };
        let fname  = match core::str::from_utf8(func_name) {
            Ok(s) => s, Err(_) => ipc_fail!(ipc::ERR_NO_EXPORT),
        };
        if find_export(&module, fname).is_none() { ipc_fail!(ipc::ERR_NO_EXPORT); }
    }

    // Deadline (absolute PIT tick; `sleep_ms`'s +1-tick slack convention).
    let deadline = if timeout_ms > 0 {
        crate::drivers::pit::ticks() + timeout_ms as u64 + 1
    } else {
        ipc::NO_DEADLINE
    };

    let status = ipc::submit(caller, callee, func_name, &arg_vals[..argc_us], deadline);
    if status != ipc::OK { ipc_fail!(status); }

    // Block: the exact `host_yield` mechanism.  The task's native stack —
    // interpreter and JIT frames alike — freezes here and resumes inside
    // this host fn when the kernel unblocks it.
    unsafe {
        save_task_jit_state(caller); // freeze JIT host-call state (IPC epic, Sprint 1)
        FIBER_DONE = false;
        task_context_switch(&raw mut TASK_RSP[caller], ENGINE_RSP);
    }

    // Resumed: callee responded, deadline expired, or callee died.
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let (status, result) = ipc::take_response(caller);
    vstack[*vsp] = if status == ipc::OK { result } else { status as i64 };
    *vsp += 1;
    Ok(())
}

/// `ipc.recv() → i32` — `1` if a request is pending for this task, `0` if
/// none.  Peek; the request survives until `ipc.respond`.  The callee
/// dispatches via normal wasm calls (name via `ipc.func_name`).
fn host_ipc_recv(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let r = if ipc::recv_pending(unsafe { CURRENT_TASK_SLOT }) { 1 } else { 0 };
    vstack[*vsp] = r as i64;
    *vsp += 1;
    Ok(())
}

/// `ipc.argc() → i32` — arg count of the pending request (`0` if none).
fn host_ipc_argc(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    vstack[*vsp] = ipc::argc(unsafe { CURRENT_TASK_SLOT }) as i64;
    *vsp += 1;
    Ok(())
}

/// `ipc.arg(i) → i32` — arg `i` of the pending request (`0` if out of range).
fn host_ipc_arg(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let i = vstack[*vsp - 1];
    *vsp -= 1;
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    vstack[*vsp] = if i < 0 { 0 } else { ipc::arg(unsafe { CURRENT_TASK_SLOT }, i as usize) } as i64;
    *vsp += 1;
    Ok(())
}

/// `ipc.func_name(dst, cap) → i32` — copy the pending request's function
/// name into callee memory `(dst, cap)`; returns bytes copied (truncated to
/// `cap`), or `-1` if no request is pending or `dst` is out of bounds.
fn host_ipc_func_name(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 2 { return Err(InterpError::StackUnderflow); }
    let cap = vstack[*vsp - 1];
    let dst = vstack[*vsp - 2];
    *vsp -= 2;
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let r = if dst < 0 || cap < 0 {
        -1
    } else {
        let start = dst as usize;
        match start.checked_add(cap as usize).and_then(|end| mem.get_mut(start..end)) {
            Some(slice) => ipc::copy_func_name(unsafe { CURRENT_TASK_SLOT }, slice),
            None => -1,
        }
    };
    vstack[*vsp] = r as i64;
    *vsp += 1;
    Ok(())
}

/// `ipc.respond(result) → i32` — complete the pending request with `result`
/// and unblock the caller.  `0` on success, `-1` if no request is pending.
fn host_ipc_respond(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let result = vstack[*vsp - 1];
    *vsp -= 1;
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    vstack[*vsp] = ipc::respond(unsafe { CURRENT_TASK_SLOT }, result) as i64;
    *vsp += 1;
    Ok(())
}

/// `ipc.caller() → i32` — pool slot of the task whose request this task last
/// peeked (`ipc.recv` / `argc` / `arg` / `func_name`), or `-1` if nothing is
/// peeked or that request has left the queue.  E7 Sprint 3: a service can tell
/// *who* asked, so it can keep per-caller state or answer one specific caller.
fn host_ipc_caller(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let c = ipc::peeked_caller(unsafe { CURRENT_TASK_SLOT });
    vstack[*vsp] = c.map(|s| s as i64).unwrap_or(-1);
    *vsp += 1;
    Ok(())
}

/// `ipc.status() → i32` — the last `ipc.call` status for this task (`0` ok,
/// negative error code).  Disambiguates a legitimately-negative result.
fn host_ipc_status(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    vstack[*vsp] = ipc::last_status(unsafe { CURRENT_TASK_SLOT }) as i64;
    *vsp += 1;
    Ok(())
}

// ── DE-epic host functions ("env" namespace) ───────────────────────────────────
//
// Desktop-environment plumbing (docs/DE_Agile_plan.md, Sprint 0): task
// lifecycle from wasm (spawn/kill/list), FAT enumeration for desktop icons,
// console capture rings, and the per-task input queues + keyboard focus.
//
// Addressing currency: these fns take/return **engine pool handles** (the
// slot index `engine::spawn` returns) — the same currency the IPC mailboxes
// use — *not* task-queue ids.  Two reasons: handles stay valid while a dead
// task's console ring is still being drained (rings survive `destroy` until
// slot reuse), and every DE host fn then needs no id↔handle translation.
// The shell's `task-kill <id>` keeps its task-id semantics (it predates this
// epic and matches `tasks`/`ps` output).

/// Console rings and input queues are keyed by pool slot, so their slot
/// counts must match the engine pool (same contract as the IPC assert).
const _: () = assert!(console::CONSOLE_SLOTS == MAX_INSTANCES);
const _: () = assert!(input::INPUT_SLOTS == MAX_INSTANCES);
// DE epic (Sprint 3): the surface redirect map is per-task-slot too.
const _: () = assert!(surface::TASK_SLOTS == MAX_INSTANCES);

/// `task_spawn(name_ptr, name_len, args_ptr, argc, flags) → i32`
///
/// Spawn `<name>.wasm` from disk as a new background task.  A name without a
/// `.wasm` suffix gets one appended (matches the shell command path).  `args`
/// is a pointer to `argc` little-endian i32 values forwarded to `main`
/// (≤ 8, same limit as the shell).  `flags` bit0 enables console capture
/// (the task's `env.print*` output is mirrored into its ring for
/// `console_read`).
///
/// Returns the new task's **pool handle** (≥ 0), or:
/// -1 file not found · -2 pool full · -3 bad pointer/length/name ·
/// -4 bad argc · -10 foreground (`run`) context — only registered tasks
/// may spawn (same guard as `ipc.call`).
fn host_task_spawn(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 5 { return Err(InterpError::StackUnderflow); }
    let flags    = vstack[*vsp - 1];
    let argc     = vstack[*vsp - 2];
    let args_ptr = vstack[*vsp - 3];
    let name_len = vstack[*vsp - 4];
    let name_ptr = vstack[*vsp - 5];
    *vsp -= 5;

    // Foreground guard: only task-context modules may spawn.
    let cur = unsafe { CURRENT_TASK_SLOT };
    if !crate::wasm::task::is_task_slot(cur) {
        return push_result(vstack, vsp, -10);
    }

    // Name: bounds-checked, normalized to a full `<name>.wasm`.
    let name_slice = match ipc_mem_slice(mem, name_ptr, name_len) {
        Some(s) if !s.is_empty() && s.len() <= 42 => s,
        _ => return push_result(vstack, vsp, -3),
    };
    let mut full = [0u8; 48];
    let has_wasm = name_slice.ends_with(b".wasm");
    let flen = name_slice.len() + if has_wasm { 0 } else { 5 };
    full[..name_slice.len()].copy_from_slice(name_slice);
    if !has_wasm { full[name_slice.len()..flen].copy_from_slice(b".wasm"); }
    let name = match core::str::from_utf8(&full[..flen]) {
        Ok(n) => n,
        Err(_) => return push_result(vstack, vsp, -3),
    };

    // Args: argc little-endian i32 values out of the caller's memory.
    if argc < 0 || argc > 8 { return push_result(vstack, vsp, -4); }
    let mut args = [0i32; 8];
    for i in 0..argc as usize {
        let off = args_ptr as i64 + i as i64 * 4;
        let slice = match ipc_mem_slice(mem, off, 4) {
            Some(s) => s,
            None => return push_result(vstack, vsp, -3),
        };
        args[i] = i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
    }

    // File lookup (the in-memory table loaded from FAT at boot).
    let data = match crate::fs::find_file(name) {
        Some(d) => d,
        None => return push_result(vstack, vsp, -1),
    };

    // Spawn; console capture on the flag bit.
    match crate::wasm::task::spawn_task_full(name, data, &args) {
        Ok((_id, handle)) => {
            if flags & 1 != 0 { console::enable(handle); }
            push_result(vstack, vsp, handle as i64)
        }
        Err(e) => {
            if matches!(e, RunError::PoolFull) { push_result(vstack, vsp, -2) }
            else { push_result(vstack, vsp, -1) }
        }
    }
}

/// `task_kill(handle) → i32` — kill the task in pool slot `handle` (same
/// `destroy` funnel as the shell's `task-kill` / Ctrl+C: GUI auto-release,
/// IPC waiter cancel, focus clear).  0 on success, -1 if no live task.
fn host_task_kill(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let handle = vstack[*vsp - 1] as usize;
    *vsp -= 1;
    let ok = handle < MAX_INSTANCES && crate::wasm::task::kill_by_instance(handle);
    push_result(vstack, vsp, if ok { 0 } else { -1 })
}

/// One `task_list` record, 48 bytes, little-endian:
/// `handle u32 | name[32] NUL-padded | state u32 | uptime_ms u32 | flags u32`.
/// state: 0 ready · 1 running · 2 suspended · 3 sleeping.  flags bit0:
/// console capture enabled.
const TASK_LIST_RECORD: usize = 48;

/// `task_list(dst, cap) → i32` — copy up to `cap` live-task records into
/// caller memory; returns the number written (-3 on a bad pointer).
fn host_task_list(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 2 { return Err(InterpError::StackUnderflow); }
    let cap = vstack[*vsp - 1] as usize;
    let dst = vstack[*vsp - 2] as usize;
    *vsp -= 2;

    let avail = match mem.get(dst..) {
        Some(s) => s.len(),
        None => return push_result(vstack, vsp, -3),
    };
    let max_entries = cap.min(avail / TASK_LIST_RECORD);

    let mut written = 0usize;
    let mut buf = [0u8; TASK_LIST_RECORD];
    crate::wasm::task::for_each_task_with_tick(|id, name, state, spawned| {
        if written >= max_entries { return; }
        buf.fill(0);
        let handle = crate::wasm::task::instance_of(id).unwrap_or(usize::MAX);
        buf[..4].copy_from_slice(&(handle as u32).to_le_bytes());
        let nb = name.as_bytes();
        let nl = nb.len().min(32);
        buf[4..4 + nl].copy_from_slice(&nb[..nl]);
        let state_code = match state {
            crate::wasm::task::TaskState::Ready     => 0u32,
            crate::wasm::task::TaskState::Running   => 1,
            crate::wasm::task::TaskState::Suspended => 2,
            crate::wasm::task::TaskState::Sleeping(_) => 3,
        };
        buf[36..40].copy_from_slice(&state_code.to_le_bytes());
        let uptime = (crate::drivers::pit::ticks().saturating_sub(spawned))
            .min(u32::MAX as u64) as u32;
        buf[40..44].copy_from_slice(&uptime.to_le_bytes());
        let flags = if console::is_enabled(handle) { 1u32 } else { 0 };
        buf[44..48].copy_from_slice(&flags.to_le_bytes());
        mem[dst + written * TASK_LIST_RECORD..][..TASK_LIST_RECORD].copy_from_slice(&buf);
        written += 1;
    });
    push_result(vstack, vsp, written as i64)
}

/// One `fs_list` record, 40 bytes, little-endian:
/// `name[32] NUL-padded | size u32 | flags u32` (bit0 is_dir — always 0,
/// the boot table holds files only; bit1 is_wasm).  E9: names inside
/// subdirectories are **path-qualified** (`"apps/hello.wasm"`), so a caller
/// derives directories from the prefixes — there is no dir entry to report.
const FS_LIST_RECORD: usize = 40;

/// `fs_list(dst, cap) → i32` — copy up to `cap` directory entries (the
/// in-memory table loaded from FAT at boot — the same source `find_file`
/// and the shell's command discovery use) into caller memory; returns the
/// number written (-3 on a bad pointer).
fn host_fs_list(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 2 { return Err(InterpError::StackUnderflow); }
    let cap = vstack[*vsp - 1] as usize;
    let dst = vstack[*vsp - 2] as usize;
    *vsp -= 2;

    let avail = match mem.get(dst..) {
        Some(s) => s.len(),
        None => return push_result(vstack, vsp, -3),
    };
    let max_entries = cap.min(avail / FS_LIST_RECORD);

    let mut written = 0usize;
    let mut buf = [0u8; FS_LIST_RECORD];
    crate::fs::for_each_file(|name, size| {
        if written >= max_entries { return; }
        buf.fill(0);
        let nb = name.as_bytes();
        let nl = nb.len().min(32);
        buf[..nl].copy_from_slice(&nb[..nl]);
        buf[32..36].copy_from_slice(&((size as u32).min(u32::MAX)).to_le_bytes());
        let mut flags = 0u32;
        if name.ends_with(".wasm") { flags |= 2; }
        buf[36..40].copy_from_slice(&flags.to_le_bytes());
        mem[dst + written * FS_LIST_RECORD..][..FS_LIST_RECORD].copy_from_slice(&buf);
        written += 1;
    });
    push_result(vstack, vsp, written as i64)
}

/// `console_read(handle, dst, cap, clear) → i32` — drain up to `cap` bytes
/// from a task's console capture ring into caller memory (FIFO); returns the
/// byte count (0 = empty), -1 invalid handle, -3 bad pointer.  `clear`
/// truncates the ring after the read.  Rings survive task death until the
/// slot is reused, so a console window can always show a finished app's
/// final output.
fn host_console_read(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 4 { return Err(InterpError::StackUnderflow); }
    let clear = vstack[*vsp - 1] != 0;
    let cap   = vstack[*vsp - 2];
    let dst   = vstack[*vsp - 3];
    let handle = vstack[*vsp - 4] as usize;
    *vsp -= 4;

    if handle >= MAX_INSTANCES { return push_result(vstack, vsp, -1); }
    if cap < 0 { return push_result(vstack, vsp, -3); }
    let dst = dst as usize;
    let dst_end = match dst.checked_add(cap as usize) {
        Some(e) if e <= mem.len() => e,
        _ => return push_result(vstack, vsp, -3),
    };

    let n = console::len(handle).min(cap as usize);
    let got = if n == 0 {
        if clear { console::read(handle, &mut [], true); 0 } else { 0 }
    } else {
        console::read(handle, &mut mem[dst..dst_end][..n], clear)
    };
    push_result(vstack, vsp, got as i64)
}

/// `task_self() → i32` — the calling task's own pool handle (the currency
/// `console_read`/`input_push`/`input_focus`/`task_kill` use), or -10 in a
/// foreground (`run`) context.  The WM uses this to focus itself, filter its
/// own name out of `task_list`, etc.
fn host_task_self(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    let cur = unsafe { CURRENT_TASK_SLOT };
    if !crate::wasm::task::is_task_slot(cur) {
        return push_result(vstack, vsp, -10);
    }
    push_result(vstack, vsp, cur as i64)
}

/// `task_exit_code(handle) → i32` — the exit status recorded for the task that
/// occupied pool slot `handle`: the code passed to `env.exit`, or the entry
/// function's return value (0 when it returns nothing).  Returns `-1` when
/// there is no code — the task trapped, was killed, or the slot was reused.
///
/// Like [`host_console_read`], the record **survives task death** until the slot
/// is reused, so a launcher can read the outcome after the task has dropped out
/// of `task_list` (that is how the WM builds its "process exited (code N)"
/// banner).  Read-only; no mailbox interaction.
fn host_task_exit_code(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let handle = vstack[*vsp - 1] as usize;
    *vsp -= 1;
    push_result(vstack, vsp, exit_code(handle) as i64)
}

// ── DE epic (Sprint 3): GUI window surfaces ───────────────────────────────────
//
// A GUI app (nes/gb/doom) renders full frames via `env.fb_blit`.  When the WM
// attaches a surface to the app's slot (`win_attach`), `host_fb_blit` redirects
// those frames into the surface; the WM then composites the surface into its
// window (`win_blit`, scaled nearest-neighbour) and polls `win_version` to know
// when a new frame has landed.  The app is never modified.

/// `win_attach(handle, w, h) → i32` — attach a GUI window surface of logical
/// size `w × h` to the task at pool handle `handle`.  Returns the surface index
/// (≥ 0), or -1 when the handle/size is invalid or the surface pool is full (the
/// WM shows an alert).  See [`surface::SurfaceState::attach`].
fn host_win_attach(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 3 { return Err(InterpError::StackUnderflow); }
    let h      = vstack[*vsp - 1] as usize;
    let w      = vstack[*vsp - 2] as usize;
    let handle = vstack[*vsp - 3] as usize;
    *vsp -= 3;
    // E4 epic, Sprint 2: validate **liveness**, as `input_focus` and
    // `input_push` already do.  Without this a surface could be attached to a
    // dead or never-spawned slot — one that is never composited and never
    // detached, so the slot is lost for the boot.  (`surface::attach` only
    // checks the range.)
    if handle >= MAX_INSTANCES || !crate::wasm::task::is_task_slot(handle) {
        return push_result(vstack, vsp, -1);
    }
    // The wrapper maps pool-exhaustion / bad args to -1.
    push_result(vstack, vsp, surface::attach(handle, w, h) as i64)
}

/// `win_present() → i32` — `1` if a window server is present (some task holds
/// GUI mode), else `0`.
///
/// This is what makes an app's own `win_open` **safe**: attaching with no
/// desktop would redirect the app's `fb_blit` into a surface nobody composites,
/// so `task-run nes.wasm` would render *nothing* at all.  An app probes first
/// and falls back to the plain global blit path — byte-for-byte today's
/// behaviour — when there is no desktop.  Reads the same `GUI_TASK_SLOT` the
/// GUI-stomp guard uses.
fn host_win_present(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    let owned = unsafe { GUI_TASK_SLOT != usize::MAX };
    push_result(vstack, vsp, if owned { 1 } else { 0 })
}

/// `win_open(w, h) → i32` — attach a surface of logical size `w × h` to the
/// **calling** task (self resolved from `CURRENT_TASK_SLOT`, like `task_self`)
/// and make its `env.fb_blit` redirect into it.
///
/// | returns | meaning |
/// |---|---|
/// | `≥ 0` | surface index; `fb_blit` is now redirected into it |
/// | `-1` | no window server present, or zero/oversized dims |
/// | `-2` | surface pool full (4 slots) |
/// | `-3` | not a task slot — foreground `run` context |
///
/// Fails **loudly** rather than returning a fabricated index (the E1 rule).
/// `-3` matters because `win_attach` has no such guard: a foreground module
/// must never own a surface.  See docs/E4_Window_server_protocol.md §3.
fn host_win_open(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 2 { return Err(InterpError::StackUnderflow); }
    let h = vstack[*vsp - 1] as usize;
    let w = vstack[*vsp - 2] as usize;
    *vsp -= 2;

    let cur = unsafe { CURRENT_TASK_SLOT };
    if !crate::wasm::task::is_task_slot(cur) {
        return push_result(vstack, vsp, -3);
    }
    // No window server: see `host_win_present`.  Refusing here is what keeps
    // `task-run nes.wasm` rendering to the real framebuffer.
    if unsafe { GUI_TASK_SLOT } == usize::MAX {
        return push_result(vstack, vsp, -1);
    }
    if w == 0 || h == 0 || w > surface::SURF_MAX_W || h > surface::SURF_MAX_H {
        return push_result(vstack, vsp, -1);
    }
    // Dims, liveness and GUI presence are all validated above, so the only
    // remaining failure `attach` can report is a full pool.
    let idx = surface::attach(cur, w, h);
    push_result(vstack, vsp, if idx < 0 { -2 } else { idx as i64 })
}

/// One `win_list` record, 16 bytes, little-endian:
/// `handle u32 | surf u32 | native_w u16 | native_h u16`.
const WIN_LIST_RECORD: usize = 16;

/// `win_list(dst, cap) → i32` — copy up to `cap` records of **windowed** tasks
/// into caller memory; returns the count.  Mirrors `task_list` / `fs_list`
/// (read-only snapshot, no mailbox contention).
///
/// This is the window server's discovery source and what retires the WM's
/// hardcoded `GUI_APPS` table: the desktop enumerates windowed tasks instead of
/// matching names.  Only live tasks appear — a dying task's surface is detached
/// in the `destroy` funnel, so it drops out of the list by itself.
fn host_win_list(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 2 { return Err(InterpError::StackUnderflow); }
    let cap = vstack[*vsp - 1] as usize;
    let dst = vstack[*vsp - 2] as usize;
    *vsp -= 2;

    let avail = match mem.get(dst..) {
        Some(s) => s.len(),
        None => return push_result(vstack, vsp, -3),
    };
    let max_entries = cap.min(avail / WIN_LIST_RECORD);

    let mut written = 0usize;
    let mut buf = [0u8; WIN_LIST_RECORD];
    for task in 0..MAX_INSTANCES {
        if written >= max_entries { break; }
        // Surfaces detach on task death, so this is live tasks only.
        let Some(idx) = surface::surface_of_task(task) else { continue; };
        let (sw, sh) = surface::dims(idx);
        buf.fill(0);
        buf[..4].copy_from_slice(&(task as u32).to_le_bytes());
        buf[4..8].copy_from_slice(&(idx as u32).to_le_bytes());
        buf[8..10].copy_from_slice(&(sw as u16).to_le_bytes());
        buf[10..12].copy_from_slice(&(sh as u16).to_le_bytes());
        mem[dst + written * WIN_LIST_RECORD..][..WIN_LIST_RECORD].copy_from_slice(&buf);
        written += 1;
    }
    push_result(vstack, vsp, written as i64)
}

/// `win_blit(surf, dx, dy, dw, dh) → i32` — composite GUI surface `surf` into
/// the global framebuffer at the destination rect `(dx, dy, dw, dh)`, scaled
/// nearest-neighbour and clipped to the screen (one lock).  Aspect ratio is the
/// WM's job — it passes the letterboxed rect.  0 on success, -1 invalid surface.
fn host_win_blit(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 5 { return Err(InterpError::StackUnderflow); }
    let dh   = vstack[*vsp - 1] as usize;
    let dw   = vstack[*vsp - 2] as usize;
    let dy   = vstack[*vsp - 3] as i32;
    let dx   = vstack[*vsp - 4] as i32;
    let surf = vstack[*vsp - 5] as usize;
    *vsp -= 5;
    let (sw, sh) = surface::dims(surf);
    if sw == 0 || sh == 0 { return push_result(vstack, vsp, -1); }
    match surface::buffer(surf) {
        Some(buf) => {
            // The surface is stored at a fixed SURF_MAX_W stride, not packed.
            let stride = surface::SURF_MAX_W * surface::SURF_BPP;
            crate::vga::blit_scaled_nearest(buf, sw, sh, stride, dx, dy, dw, dh);
            push_result(vstack, vsp, 0)
        }
        None => push_result(vstack, vsp, -1),
    }
}

/// `win_version(surf) → i32` — the surface's version counter, bumped on every
/// redirected blit.  The WM compares this to its last-seen value to decide when
/// to re-composite; it is the only sync between the app's blit cadence and the
/// WM's redraw (no locks are held across tasks).
fn host_win_version(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let surf = vstack[*vsp - 1] as usize;
    *vsp -= 1;
    push_result(vstack, vsp, surface::version(surf) as i64)
}

/// `input_focus(handle) → i32` — set the keyboard-routing target to pool
/// handle `handle` (the WM sets this to the frontmost app window).  A
/// negative handle clears focus (the shell keeps keys again).  The handle
/// must name a **live** task — focusing a dead slot would route keys into
/// a queue nobody drains (the shell would starve).  Focus also clears
/// automatically when the focused task dies.  0 on success, -1 invalid.
fn host_input_focus(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let handle = vstack[*vsp - 1];
    *vsp -= 1;
    if handle < 0 {
        input::clear_focus_any();
        return push_result(vstack, vsp, 0);
    }
    let handle = handle as usize;
    if handle >= MAX_INSTANCES || !crate::wasm::task::is_task_slot(handle) {
        return push_result(vstack, vsp, -1);
    }
    input::set_focus(handle);
    push_result(vstack, vsp, 0)
}

/// `input_push(handle, kind, a, b) → i32` — inject an event into a **live**
/// task's input queue (the WM pushes window-local mouse events; kind 2 =
/// move with x/y in a/b, kind 3 = button with mask in a and 1/0
/// press/release in b).  0 on success, -1 invalid or dead handle (a no-op —
/// the WM closes the window instead), -2 queue full (event dropped).
///
/// E2 epic (Sprint 0): kind 4 ([`input::EV_GAMEPAD`]) injects controller
/// input into the *global* gamepad state instead — `a` = a single button
/// bit (`gamepad::BTN_*`), `b` = 1 press / 0 release.  The handle is still
/// validated for liveness (the ABI is uniform), but the state is not
/// per-task; an argument that is not a single button bit is -3.  Gamepad
/// events are state, never queued.
fn host_input_push(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 4 { return Err(InterpError::StackUnderflow); }
    let b = vstack[*vsp - 1] as u16;
    let a = vstack[*vsp - 2] as u16;
    let kind = vstack[*vsp - 3] as u16;
    let handle = vstack[*vsp - 4] as usize;
    *vsp -= 4;
    if handle >= MAX_INSTANCES || !crate::wasm::task::is_task_slot(handle) {
        return push_result(vstack, vsp, -1);
    }
    if kind == input::EV_GAMEPAD {
        // A single button bit: 1..=0x80 with exactly one bit set.
        if a == 0 || a > 0x80 || (a & (a - 1)) != 0 {
            return push_result(vstack, vsp, -3);
        }
        gamepad::inject(a as u8, b != 0);
        return push_result(vstack, vsp, 0);
    }
    let ok = input::push(handle, input::Event { kind, a, b });
    push_result(vstack, vsp, if ok { 0 } else { -2 })
}

/// `input_next() → i64` — pop the next queued input event for the calling
/// task: `(kind << 32) | (a << 16) | b` (kind 1 = key: a = keycode — ASCII
/// for printable chars, `input::KEY_*` for specials, b = modifier mask
/// bit0 Shift / bit1 Ctrl; kinds 2/3 = mouse move/button).  0 = queue empty.
/// Non-blocking (the `net.recv` polling pattern).
fn host_input_next(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    let cur = unsafe { CURRENT_TASK_SLOT };
    let packed = input::pop(cur).map(|ev| ev.pack()).unwrap_or(0);
    push_result(vstack, vsp, packed)
}

/// The keyboard routing hook (DE epic, installed by `init_host_fns`): route
/// the decoded key through the DE focus queues **and** update the global
/// gamepad state (E2 epic, Sprint 0).  `input::route_key` returns `true`
/// when a focus consumed the event; a release (`MOD_RELEASE` in `b`) is
/// never queued and only clears the held button bit.  A press updates the
/// gamepad only when focused — with no focus the shell keeps everything
/// (the synchronous-`run` path feeds the state from `read_char` instead).
fn route_key_hook(a: u16, b: u16) -> bool {
    let consumed = input::route_key(a, b);
    gamepad::apply_key(a, b, consumed);
    consumed
}

// ── E2 epic (Sprint 0): gamepad host API ──────────────────────────────────────
//
// The controller-state layer (`wasm::gamepad`) exposed to apps: one global
// bitmask in the `stdctl` layout, fed by the keyboard routing hook, by
// `read_char`'s raw-scancode path, and by `EV_GAMEPAD` injection.  Emulator
// and game code consumes these fns instead of raw keys — the epic's design
// principle.

/// `gamepad_state() → i32` — the held controller-button bitmask: `stdctl`-
/// shaped bits (A = 1<<0 … RIGHT = 1<<7, NULL = 0).  Pumps the i8042 like
/// `read_char` so a polling task sees keys at full immediacy under the
/// synchronous `run` path (the scheduler pumps it under `task-run` anyway).
fn host_gamepad_state(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    crate::drivers::mouse::pump();
    push_result(vstack, vsp, gamepad::state() as i64)
}

/// `gamepad_held(bit) → i32` — 1 if the given single button bit
/// (`gamepad::BTN_*`, 1<<n) is held, else 0; -1 when the argument is not a
/// single button bit (fail loud, the E1 philosophy — a typo'd constant
/// must not silently read as "not held").
fn host_gamepad_held(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let bit = vstack[*vsp - 1];
    *vsp -= 1;
    if bit < 1 || bit > 0x80 || (bit & (bit - 1)) != 0 {
        return push_result(vstack, vsp, -1);
    }
    // Pump like `gamepad_state` — an app may poll per-button without the
    // bitmask read.
    crate::drivers::mouse::pump();
    push_result(vstack, vsp, if gamepad::held(bit as u8) { 1 } else { 0 })
}

/// `gamepad_present() → i32` — the connected-button mask: which buttons the
/// current source supports (0 = no controller connected).  The keyboard
/// source maps all 8 (`gamepad::BTN_ALL`); a future USB/Bluetooth gamepad
/// sets its own button set.
fn host_gamepad_present(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    push_result(vstack, vsp, gamepad::present() as i64)
}

/// Push an i64 result (DE host fns are all result-returning).
fn push_result(vstack: &mut [i64], vsp: &mut usize, value: i64) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    vstack[*vsp] = value;
    *vsp += 1;
    Ok(())
}

// ── E3 epic (Sprint 1): audio host API ────────────────────────────────────────
//
// The driver (`drivers::audio`) exposes two sinks: the PC-speaker tone (PIT
// channel 2 gated to port 0x61) and a PCM ring for sampled audio.  These host
// fns are the ABI apps consume instead of touching ports themselves.

/// `audio.tone(freq_hz, ms) → i32` — play a square-wave tone on the PC speaker.
///
/// Programs PIT channel 2 for `freq_hz` and gates the speaker.  `ms > 0`
/// schedules an automatic stop (the tone lasts `ms` milliseconds); `ms <= 0`
/// starts the tone and leaves it on until `audio.tone(0, …)` or `audio.mute()`.
/// Returns the PIT divisor written, or -1 for an invalid frequency.
fn host_audio_tone(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 2 { return Err(InterpError::StackUnderflow); }
    let ms     = vstack[*vsp - 1];
    let freq   = vstack[*vsp - 2] as u32;
    *vsp -= 2;

    if freq == 0 || freq > 20_000 {
        return push_result(vstack, vsp, -1);
    }
    let divisor = crate::drivers::audio::tone_set_freq(freq);
    if ms > 0 {
        // Schedule the stop: the scheduler's audio pump clears the tone once
        // the deadline passes.  Stored in the tone state's deadline field.
        crate::drivers::audio::tone_stop_at(crate::drivers::pit::uptime_ms() + ms as i64);
    }
    push_result(vstack, vsp, divisor as i64)
}

/// `audio.play(ptr, len, sample_rate) → i32` — queue a PCM buffer for playback.
///
/// `ptr`/`len` address a buffer of **little-endian i16 mono samples** in the
/// caller's linear memory; `sample_rate` is the rate the samples were produced
/// at (Hz).  The samples are copied into the kernel PCM ring, which the
/// scheduler's mixer pump drains to the audio device.  Returns the number of
/// samples queued, or -1 for a bad pointer/length.
fn host_audio_play(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 3 { return Err(InterpError::StackUnderflow); }
    let rate = vstack[*vsp - 1];
    let len  = vstack[*vsp - 2] as usize;
    let ptr  = vstack[*vsp - 3] as usize;
    *vsp -= 3;

    // Each sample is 2 bytes.  Validate the source slice against wasm memory.
    let end = ptr.saturating_add(len.saturating_mul(2));
    if end > mem.len() {
        crate::println!("[audio.play] src OOB: ptr={} len={} end={} mem_len={}", ptr, len, end, mem.len());
        return push_result(vstack, vsp, -1);
    }
    let src = &mem[ptr..end];
    // Copy samples into the ring (drop-newest on overflow).
    let mut queued = 0usize;
    let mut i = 0;
    while i + 1 < src.len() {
        let s = i16::from_le_bytes([src[i], src[i + 1]]);
        if !crate::drivers::audio::pcm_push(s) {
            break; // ring full
        }
        queued += 1;
        i += 2;
    }
    // Record the rate so the mixer paces the drain correctly.
    crate::drivers::audio::pcm_set_rate(rate as u32);
    push_result(vstack, vsp, queued as i64)
}

/// `audio.volume(level) → i32` — set the master volume (0–100).  Returns 0.
///
/// Levels outside the range are clamped.  The mixer applies the gain when it
/// drains PCM samples; the PC-speaker tone is unaffected (a square wave has no
/// amplitude to scale).
fn host_audio_volume(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let level = vstack[*vsp - 1];
    *vsp -= 1;
    crate::drivers::audio::set_volume(level.clamp(0, 100) as u8);
    push_result(vstack, vsp, 0)
}

/// `audio.mute() → i32` — silence all output (tone + PCM).  Returns 0.
fn host_audio_mute(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    crate::drivers::audio::mute();
    push_result(vstack, vsp, 0)
}

/// `audio.active() → i32` — 1 if any sound is currently playing (a tone is on
/// or the PCM ring is non-empty), else 0.
fn host_audio_active(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let active = crate::drivers::audio::is_active();
    push_result(vstack, vsp, if active { 1 } else { 0 })
}

/// `audio.pcm_len() → i32` — the number of PCM samples buffered in the ring.
fn host_audio_pcm_len(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    push_result(vstack, vsp, crate::drivers::audio::pcm_len() as i64)
}

// ── E6 epic: system host API ("sys") + the desktop pattern fill ───────────────
//
// The desktop's Shut Down / Restart items, the settings window's mouse-speed
// and key-repeat rows, and its Date & Time readout.  Registry 81 → 87 of 96.

/// `sys.reboot()` — hard-reset the machine (keyboard-controller pulse).
/// Diverges: on QEMU with `-no-reboot` the emulator exits instead.
fn host_sys_reboot(_vstack: &mut [i64], _vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    crate::drivers::power::reboot()
}

/// `sys.shutdown()` — ACPI soft-off.  Diverges: on QEMU the guest stops at
/// the shutdown request (and `-no-shutdown` keeps the emulator itself alive).
fn host_sys_shutdown(_vstack: &mut [i64], _vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    crate::drivers::power::shutdown()
}

/// `sys.mouse_speed(n) → i32` — set (n ≥ 0, percent, clamped 25..400) or
/// read (n < 0) the cursor movement scale; returns the current value either
/// way.  Driven by the settings window's Mouse Speed row.
fn host_sys_mouse_speed(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let n = vstack[*vsp - 1];
    *vsp -= 1;
    if n >= 0 {
        crate::drivers::mouse::set_speed(n as i32);
    }
    push_result(vstack, vsp, crate::drivers::mouse::speed() as i64)
}

/// `sys.key_repeat(ms) → i32` — set (ms ≥ 0; 0 = off, otherwise clamped
/// 30..500 ms between repeats) or read (ms < 0) the auto-repeat interval;
/// returns the current interval (0 = off).  The settings window's Key Repeat
/// row steps through a preset list.
fn host_sys_key_repeat(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 1 { return Err(InterpError::StackUnderflow); }
    let ms = vstack[*vsp - 1];
    *vsp -= 1;
    if ms >= 0 {
        crate::drivers::keyboard::set_repeat_interval(ms as u64);
    }
    push_result(vstack, vsp, crate::drivers::keyboard::repeat_interval() as i64)
}

/// `sys.now() → i64` — the CMOS wall clock, packed little-endian:
/// `sec | min<<8 | hour<<16 | mday<<24 | mon<<32 | year2k<<40 | dow<<48 |
/// valid<<56`, where `year2k` is the **2000-based** year byte (0..=99 — the
/// consumer adds 2000 back) and bit 56 set means the decode was sane.  The
/// settings window's Date & Time row; the `date` shell command reads the
/// same driver directly.
fn host_sys_now(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
    let t = crate::drivers::rtc::read();
    let packed = t.sec as i64
        | (t.min as i64) << 8
        | (t.hour as i64) << 16
        | (t.mday as i64) << 24
        | (t.mon as i64) << 32
        // The 2000-based CMOS byte (0..=99), not `year % 256`: the consumer
        // adds 2000 back, so 2026 must arrive as 26, not 234.
        | ((t.year % 100) as i64) << 40
        | (t.dow as i64) << 48
        | (t.valid as i64) << 56;
    push_result(vstack, vsp, packed)
}

/// `fb_pattern(x, y, w, h, fg, bg)` — fill a clipped rect with a 2×2
/// checkerboard dither (`fg` squares on `bg`); the desktop pattern setting
/// (E6 epic, WM plan item 6.20).  No return value.
fn host_fb_pattern(vstack: &mut [i64], vsp: &mut usize, _mem: &mut [u8]) -> Result<(), InterpError> {
    if *vsp < 6 { return Err(InterpError::StackUnderflow); }
    let bg  = vstack[*vsp - 1] as u32;
    let fg  = vstack[*vsp - 2] as u32;
    let h   = vstack[*vsp - 3] as i32;
    let w   = vstack[*vsp - 4] as i32;
    let y   = vstack[*vsp - 5] as i32;
    let x   = vstack[*vsp - 6] as i32;
    *vsp -= 6;
    crate::vga::fill_pattern(x, y, w, h, fg, bg);
    Ok(())
}

/// Register the kernel's built-in host functions.  Call once at boot before
/// running any module.
pub fn init_host_fns() {
    // BSS may not be zeroed by the bootloader — reset the registry explicitly.
    unsafe {
        HOST_COUNT    = 0;
        HOST_REGISTRY = [EMPTY_ENTRY; MAX_HOST_FUNCS];
    }
    register_host("env", "print",      host_print);
    register_host("env", "print_int",  host_print_int);
    register_host("env", "print_i64",  host_print_i64);
    register_host("env", "print_char", host_print_char);
    register_host("env", "print_hex",  host_print_hex);
    register_host("env", "yield",    host_yield);
    register_host("env", "sleep_ms", host_sleep_ms);
    register_host("env", "uptime_ms",   host_uptime_ms);
    register_host("env", "wasm_opcount",   host_wasm_opcount);
    register_host("env", "jit_oob_count",        host_jit_oob_count);
    register_host("env", "jit_ci_count",          host_jit_ci_count);
    register_host("env", "jit_ci_no_jit_count",   host_jit_ci_no_jit_count);
    register_host("env", "jit_miss_count",        host_jit_miss_count);
    register_host("env", "func_call_count",       host_func_call_count);
    register_host("env", "exit",       host_exit);
    register_host("env", "read_char",  host_read_char);
    register_host("env", "read_line",  host_read_line);
    register_host("env", "fs_read",    host_fs_read);
    register_host("env", "fs_write",   host_fs_write);
    register_host("env", "fs_size",    host_fs_size);
    register_host("env", "args_get",   host_args_get);

    register_host("env", "fb_set_pixel", host_fb_set_pixel);
    register_host("env", "fb_present",   host_fb_present);
    register_host("env", "fb_present_area", host_fb_present_area);
    register_host("env", "fb_blit",      host_fb_blit);
    register_host("env", "fb_blit_us",      host_fb_blit_us);
    register_host("env", "fb_blit_calls",   host_fb_blit_calls);
    register_host("env", "mouse_state",  host_mouse_state);
    // WM epic, Sprint 1: graphics fast paths + GUI-mode exclusive ownership.
    register_host("env", "fb_rect",     host_fb_rect);
    register_host("env", "fb_text",     host_fb_text);
    register_host("env", "fb_dims",     host_fb_dims);
    register_host("env", "fb_pixel",    host_fb_pixel);
    register_host("env", "gui_acquire", host_gui_acquire);
    register_host("env", "gui_release", host_gui_release);

    // DE epic (Sprint 0): install the keyboard focus-routing hook so decoded
    // keys reach the focused task's input queue (driver stays pure — the
    // hook is `None` in host-side test builds).  E2 epic (Sprint 0): the
    // hook also updates the global gamepad state (see `route_key_hook`).
    crate::drivers::keyboard::set_route_hook(Some(route_key_hook));

    // DE epic (Sprint 0): task lifecycle, disk enumeration, console
    // capture, input routing — registry 54 → 63 of 96.
    register_host("env", "task_spawn",   host_task_spawn);
    register_host("env", "task_kill",    host_task_kill);
    register_host("env", "task_list",    host_task_list);
    register_host("env", "task_self",    host_task_self);
    register_host("env", "task_exit_code", host_task_exit_code);
    // DE epic (Sprint 3): GUI window surfaces.
    register_host("env", "win_attach",  host_win_attach);
    register_host("env", "win_blit",    host_win_blit);
    register_host("env", "win_version", host_win_version);
    // E4 epic (Sprint 2): the app↔WM window protocol's declare plane —
    // registry 78 → 81 of 96.  See docs/E4_Window_server_protocol.md §3.
    register_host("env", "win_present", host_win_present);
    register_host("env", "win_open",    host_win_open);
    register_host("env", "win_list",    host_win_list);
    register_host("env", "fs_list",      host_fs_list);
    register_host("env", "console_read", host_console_read);
    register_host("env", "input_focus",  host_input_focus);
    register_host("env", "input_push",   host_input_push);
    register_host("env", "input_next",   host_input_next);

    // E2 epic (Sprint 0): gamepad host API — registry 67 → 70 of 96.
    register_host("env", "gamepad_state",   host_gamepad_state);
    register_host("env", "gamepad_held",    host_gamepad_held);
    register_host("env", "gamepad_present", host_gamepad_present);

    // E3 epic (Sprint 1): audio host API — registry 70 → 76 of 96.
    register_host("audio", "tone",   host_audio_tone);
    register_host("audio", "play",   host_audio_play);
    register_host("audio", "volume", host_audio_volume);
    register_host("audio", "mute",   host_audio_mute);
    register_host("audio", "active", host_audio_active);
    register_host("audio", "pcm_len", host_audio_pcm_len);

    register_host("net", "listen",      host_net_listen);
    register_host("net", "connect",     host_net_connect);
    register_host("net", "send",        host_net_send);
    register_host("net", "recv",        host_net_recv);
    register_host("net", "close",       host_net_close);
    register_host("net", "set_ip",      host_net_set_ip);
    register_host("net", "accept",      host_net_accept);
    register_host("net", "status",      host_net_status);
    register_host("net", "get_ip",      host_net_get_ip);
    register_host("net", "udp_bind",    host_net_udp_bind);
    register_host("net", "udp_connect", host_net_udp_connect);
    register_host("net", "udp_send",    host_net_udp_send);
    register_host("net", "udp_recv",    host_net_udp_recv);
    register_host("net", "udp_close",   host_net_udp_close);

    // IPC epic: inter-task RPC (docs/IPC_Agile_plan.md).
    register_host("ipc", "call",      host_ipc_call);
    register_host("ipc", "status",    host_ipc_status);
    register_host("ipc", "recv",      host_ipc_recv);
    register_host("ipc", "argc",      host_ipc_argc);
    register_host("ipc", "arg",       host_ipc_arg);
    register_host("ipc", "func_name", host_ipc_func_name);
    register_host("ipc", "respond",   host_ipc_respond);
    register_host("ipc", "caller",    host_ipc_caller);

    // E6 epic: system host API + the desktop pattern fill — registry 81 → 87
    // of 96.  See the section above for the fn semantics.
    register_host("env", "fb_pattern", host_fb_pattern);
    register_host("sys", "reboot",     host_sys_reboot);
    register_host("sys", "shutdown",   host_sys_shutdown);
    register_host("sys", "mouse_speed", host_sys_mouse_speed);
    register_host("sys", "key_repeat", host_sys_key_repeat);
    register_host("sys", "now",        host_sys_now);
}

/// Print an i32 as decimal followed by a newline, without heap allocation.
fn fmt_i32(n: i32) {
    let mut buf = [0u8; 11];
    let mut pos = buf.len();
    let negative = n < 0;
    let mut val: u32 = if n == i32::MIN { 2147483648 }
                       else if negative { (-n) as u32 }
                       else             { n as u32 };
    if val == 0 { print_line_capture("0"); return; }
    while val > 0 {
        pos -= 1;
        buf[pos] = b'0' + (val % 10) as u8;
        val /= 10;
    }
    if negative { pos -= 1; buf[pos] = b'-'; }
    if let Ok(s) = core::str::from_utf8(&buf[pos..]) {
        print_line_capture(s);
    }
}

/// Print an i64 as decimal followed by a newline, without heap allocation.
fn fmt_i64(n: i64) {
    let mut buf = [0u8; 20];
    let mut pos = buf.len();
    let negative = n < 0;
    let mut val: u64 = if n == i64::MIN { 9223372036854775808 }
                       else if negative { (-n) as u64 }
                       else             { n as u64 };
    if val == 0 { print_line_capture("0"); return; }
    while val > 0 {
        pos -= 1;
        buf[pos] = b'0' + (val % 10) as u8;
        val /= 10;
    }
    if negative { pos -= 1; buf[pos] = b'-'; }
    if let Ok(s) = core::str::from_utf8(&buf[pos..]) {
        print_line_capture(s);
    }
}

/// Print a u32 as `0x` + 8 uppercase hex digits, followed by a newline.
fn fmt_hex(n: u32) {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut buf = [0u8; 10]; // "0x" + 8 digits
    buf[0] = b'0';
    buf[1] = b'x';
    for i in 0..8 {
        buf[9 - i] = HEX[((n >> (i * 4)) & 0xF) as usize];
    }
    if let Ok(s) = core::str::from_utf8(&buf) {
        print_line_capture(s);
    }
}

// ── Memory initialisation ─────────────────────────────────────────────────────

fn init_memory(data_section: &[u8], mem: &mut [u8]) -> bool {
    let mut cur = 0usize;
    let (count, n) = match read_u32_leb128(data_section) {
        Some(x) => x, None => return false,
    };
    cur += n;

    for _ in 0..count as usize {
        let (kind, n) = match read_u32_leb128(&data_section[cur..]) {
            Some(x) => x, None => return false,
        };
        cur += n;

        if kind == 0 {
            if cur >= data_section.len() || data_section[cur] != 0x41 { return false; }
            cur += 1;
            let (offset, n) = match read_i32_leb128(&data_section[cur..]) {
                Some(x) => x, None => return false,
            };
            cur += n;
            if cur >= data_section.len() || data_section[cur] != 0x0B { return false; }
            cur += 1;

            let (data_len, n) = match read_u32_leb128(&data_section[cur..]) {
                Some(x) => x, None => return false,
            };
            cur += n;
            let data_len = data_len as usize;
            if cur + data_len > data_section.len() { return false; }

            let dst = offset as usize;
            let dst_end = dst.saturating_add(data_len).min(mem.len());
            let copy_len = dst_end - dst;
            mem[dst..dst_end].copy_from_slice(&data_section[cur..cur + copy_len]);
            cur += data_len;
        }
    }
    true
}

// ── Import counting ───────────────────────────────────────────────────────────

/// Count the number of function imports in `import_section`.
///
/// Returns `0` if the section is `None` or malformed.  Used during
/// [`spawn`] to determine the import/defined split in the function index space.
pub fn count_func_imports(import_section: Option<&[u8]>) -> usize {
    let bytes = match import_section { Some(b) => b, None => return 0 };
    let mut cur = 0usize;
    let (count, n) = match read_u32_leb128(bytes) { Some(x) => x, None => return 0 };
    cur += n;

    let mut func_count = 0usize;
    for _ in 0..count as usize {
        let (mod_len, n) = match read_u32_leb128(&bytes[cur..]) { Some(x) => x, None => return func_count };
        cur += n + mod_len as usize;
        if cur > bytes.len() { return func_count; }

        let (name_len, n) = match read_u32_leb128(&bytes[cur..]) { Some(x) => x, None => return func_count };
        cur += n + name_len as usize;
        if cur > bytes.len() { return func_count; }

        if cur >= bytes.len() { return func_count; }
        let kind = bytes[cur]; cur += 1;

        match kind {
            0 => {
                let (_, n) = match read_u32_leb128(&bytes[cur..]) { Some(x) => x, None => return func_count };
                cur += n;
                func_count += 1;
            }
            1 => {
                cur += 1;
                if cur >= bytes.len() { return func_count; }
                let flag = bytes[cur]; cur += 1;
                let (_, n) = match read_u32_leb128(&bytes[cur..]) { Some(x) => x, None => return func_count };
                cur += n;
                if flag != 0 {
                    let (_, n) = match read_u32_leb128(&bytes[cur..]) { Some(x) => x, None => return func_count };
                    cur += n;
                }
            }
            2 => {
                if cur >= bytes.len() { return func_count; }
                let flag = bytes[cur]; cur += 1;
                let (_, n) = match read_u32_leb128(&bytes[cur..]) { Some(x) => x, None => return func_count };
                cur += n;
                if flag != 0 {
                    let (_, n) = match read_u32_leb128(&bytes[cur..]) { Some(x) => x, None => return func_count };
                    cur += n;
                }
            }
            3 => { cur += 2; }
            _  => return func_count,
        }
    }
    func_count
}

// ── Instance ──────────────────────────────────────────────────────────────────

/// A live, instantiated WASM module.
/// The lifetime `'a` is tied to the byte slice the module was loaded from;
/// for pool instances the bytes live in the filesystem's static buffers,
/// so `'a` is `'static`.
pub struct Instance<'a> {
    bytes:  &'a [u8],
    interp: Interpreter<'a>,
}

// ── Instance pool ─────────────────────────────────────────────────────────────

const MAX_INST_NAME: usize = 32;

struct PoolSlot {
    active:    bool,
    name:      [u8; MAX_INST_NAME],
    name_len:  usize,
    mem_pages: usize,
    inst:      MaybeUninit<Instance<'static>>,
}

impl PoolSlot {
    const fn blank() -> Self {
        Self {
            active:    false,
            name:      [0u8; MAX_INST_NAME],
            name_len:  0,
            mem_pages: 0,
            inst:      MaybeUninit::uninit(),
        }
    }
}

const BLANK_SLOT: PoolSlot = PoolSlot::blank();
static mut POOL: [PoolSlot; MAX_INSTANCES] = [BLANK_SLOT; MAX_INSTANCES];

// Sprint 3 (E1 finding 1.13): `spawn` routes its module parse and interpreter
// construction into a per-slot bounded arena (`memory/allocator.rs`, the
// TASK_ARENA section) and resets it on task death, so a spawn-heavy session
// stops walking the global heap forward monotonically.  The owner window is
// held open by an `ArenaOwnerGuard`, whose Drop clears it on every spawn exit
// path; nothing in the engine needs to remember watermarks any more.

/// Instantiate a WASM module into the first free pool slot.
///
/// Returns the pool slot index (the *handle*) on success.  The handle is
/// used with [`start_task`], [`resume_task`], [`destroy`], and
/// [`for_each_instance`].
///
/// # Steps performed
///
/// 1. Find a free slot; fail with [`RunError::PoolFull`] if none available.
/// 2. Parse `bytes` with [`loader::load`].
/// 3. Validate `min_pages <= MAX_MEM_PAGES`; fail with [`RunError::MemoryTooLarge`] otherwise.
/// 4. Zero the slot's `SLOT_MEM` region.
/// 5. Resolve all function imports against the host registry; fail with
///    [`RunError::ImportNotFound`] if any import is unregistered.
/// 6. Construct an [`Interpreter`](crate::wasm::interp::Interpreter) and
///    apply the data section initializers to linear memory.
/// 7. Mark the slot as active.
pub fn spawn(name: &str, bytes: &'static [u8]) -> Result<usize, RunError> {
    // Find a free slot.
    let slot = unsafe {
        (*core::ptr::addr_of!(POOL)).iter().position(|s| !s.active).ok_or(RunError::PoolFull)?
    };

    // Sprint 3 (E1 finding 1.13): route this spawn's allocations — the module
    // parse, the interpreter and its Vecs — into the slot's bounded arena, so
    // `destroy` can reclaim the whole span when the task dies.  The guard
    // clears the owner on *every* exit path below (including the `?`s and the
    // early returns), so a failed spawn can never leave the arena pointing at
    // a slot that never existed.  Reset first so a reused slot starts clean
    // even if a previous spawn failed part-way through.
    crate::memory::allocator::arena_reset(slot);
    let _arena_guard = crate::memory::allocator::ArenaOwnerGuard::new(slot);

    // E1 1.14: route this spawn's JIT code into the slot's code region so
    // `destroy` reclaims it when the task dies (the buffer's small-module churn
    // no longer walks forward forever).  Keyed on the local `slot` — *not*
    // CURRENT_TASK_SLOT, which at `compile_jit` below is the caller's slot (the
    // mid-task-spawn trap the restore at the end of this fn exists for).  The
    // guard sets the region owner for the duration of the spawn and clears it on
    // every exit path, so a failed spawn can never leave the owner pointing at a
    // slot that never ran.  Reset first so a reused slot starts clean.
    crate::jit::jit_region_reset(slot);
    let _jit_guard = crate::jit::JitRegionGuard::new(slot);

    let module = load(bytes).map_err(RunError::Load)?;

    let min_pages = module.memory_section
        .map(read_memory_min_pages)
        .unwrap_or(0);
    if min_pages > MAX_MEM_PAGES { return Err(RunError::MemoryTooLarge); }

    // Zero the entire slot so memory.grow pages are already clean.
    // SAFETY: single-threaded kernel; slot is verified free above.
    let mem: &'static mut [u8] = unsafe {
        SLOT_MEM[slot].fill(0);
        &mut SLOT_MEM[slot][..]
    };

    let import_count = count_func_imports(module.import_section);

    // Resolve each function import against the host registry.
    let mut host_fns: [Option<HostFn>; MAX_FUNCS] = [None; MAX_FUNCS];
    let mut idx = 0usize;
    let mut missing = false;
    if let Some(sec) = module.import_section {
        for_each_func_import(sec, &mut |module_name, func_name| {
            if idx < MAX_FUNCS {
                if let Some(fp) = lookup_host(module_name, func_name) {
                    host_fns[idx] = Some(fp);
                } else {
                    missing = true;
                }
                idx += 1;
            }
        });
    }
    if missing {
        return Err(RunError::ImportNotFound);
    }

    let mut interp = Interpreter::new(&module, import_count, mem, host_fns, min_pages)
        .map_err(RunError::Interp)?;

    if let Some(data) = module.data_section {
        if !init_memory(data, &mut interp.mem) {
            return Err(RunError::Interp(InterpError::MalformedCode));
        }
    }

    // JIT-compile all function bodies that the compiler supports.
    // Functions that fall back to the interpreter are silently skipped.
    interp.compile_jit();
    #[cfg(feature = "kernel_jit")]
    crate::jit::compile::print_jit_reject_stats();

    // Snapshot this module's published JIT state for per-slot restore on
    // fiber switches (IPC epic, Sprint 1) — see the JitCtx section.
    unsafe { JIT_CTX[slot] = Some(snapshot_jit_ctx()); }

    // DE epic Sprint 0: `compile_jit` above published the *new* module's
    // tables into the shared JIT globals — but if spawn was called from
    // *inside a running task* (`env.task_spawn`, the WM's icon click),
    // that task's compiled code is still live and keeps referencing its
    // own `JIT_FN_TABLE`; without this restore its next internal call
    // hits a NULL slot.  The IPC-epic per-slot snapshots cover fiber
    // switch-in/out (`restore_jit_ctx` in start/resume_task) but not
    // mid-task spawns — every IPC-epic spawn came from the shell.
    // Re-publish the caller's snapshot when it is a live task.
    let cur = unsafe { CURRENT_TASK_SLOT };
    if crate::wasm::task::is_task_slot(cur) {
        unsafe { restore_jit_ctx(cur); }
    }

    // Reset the DE-epic per-slot input queue, console ring and exit code: a
    // reused slot starts clean (capture disabled until `task_spawn`'s flag bit
    // re-enables it; focus and the previous task's exit code were cleared by
    // `destroy`).  The exit code is the one record that must be cleared *here*
    // rather than in `destroy`, because the launcher reads it after death.
    console::reset(slot);
    input::reset_slot(slot);
    unsafe { EXIT_CODES[slot] = None; }

    // Write instance into the pool slot.
    unsafe {
        let s = &mut POOL[slot];
        let nb = name.as_bytes();
        let nl = nb.len().min(MAX_INST_NAME);
        s.name[..nl].copy_from_slice(&nb[..nl]);
        s.name_len  = nl;
        s.mem_pages = min_pages as usize;
        s.inst.write(Instance { bytes, interp });
        s.active = true;
    }

    Ok(slot)
}

/// Free a pool slot, drop the instance, and zero its linear memory.
///
/// No-op if `handle >= MAX_INSTANCES` or the slot is already inactive.
pub fn destroy(handle: usize) {
    if handle >= MAX_INSTANCES { return; }
    unsafe {
        let s = &mut POOL[handle];
        if !s.active { return; }
        // Auto-release GUI mode if the dying task exclusively owned the
        // screen — every task-exit path (task_step completion/error, kill,
        // env.exit) funnels through here, so a killed or crashing WM can
        // never strand the shell (WM epic, Sprint 1).
        if GUI_TASK_SLOT == handle {
            GUI_TASK_SLOT = usize::MAX;
            crate::vga::set_gui_active(false);
            // Back to single-buffered (draws go straight to the front) before
            // the wipe below, so the shell's terminal draws are visible.
            crate::vga::end_double_buffer();
            // Hand the screen back to the shell: wipe the WM frame so the
            // prompt redraws on a clean terminal instead of ghost pixels.
            crate::vga::clear_screen();
        }
        // Unblock tasks waiting on this slot's response (IPC epic) — same
        // funnel logic as the GUI auto-release: a killed callee can never
        // strand a blocked caller, and a killed caller's outgoing request
        // can never be answered into a reused slot.
        crate::wasm::ipc::cancel_waiters_for(handle);
        // DE epic: drop the dying task's input queue and clear keyboard focus
        // if it held one — the shell must regain keys immediately.  The
        // console ring deliberately survives (the WM drains a dead app's
        // final output for its exit banner); `spawn` resets it on slot reuse.
        crate::wasm::input::slot_died(handle);
        // DE epic (Sprint 3): detach any window surface this task owned, so a
        // dead GUI app stops redirecting its (now-gone) blits and its slot can
        // be reused.  The WM notices the task is gone via `task_list` and stops
        // compositing; the surface buffer is overwritten on the next attach.
        crate::wasm::surface::detach_task(handle);
        // Drop the slot's JIT ctx snapshot (IPC epic, Sprint 1) — a reused
        // slot snapshots afresh at spawn.
        JIT_CTX[handle] = None;
        s.inst.assume_init_drop();
        s.active = false;
        // Sprint 3 (E1 finding 1.13): reclaim the slot's spawn-time arena.
        // The instance is dropped first so nothing live can reference arena
        // memory afterwards; every byte the task's spawn handed out lives in
        // that arena (overflowed allocations stay on the global heap and are
        // not reclaimed — partial reclaim, never a wrong address).
        crate::memory::allocator::arena_reset(handle);
        // E1 1.14: reclaim the slot's JIT code region.  Same ordering rule as
        // the arena above — the instance is dropped first and its JIT_CTX
        // snapshot cleared (above), so nothing live references the region
        // afterwards.  The tail's top block goes back too when it belongs to
        // this slot (`jit_tail_reclaim`); a spill buried under a live slot's
        // block stays lost (partial reclaim, the accepted trade-off).
        crate::jit::jit_tail_reclaim(handle);
        crate::jit::jit_region_reset(handle);
        SLOT_MEM[handle].fill(0);
        // A killed task may have been frozen mid-flight by the watchdog;
        // drop any stale preempt state for the slot.
        TASK_RUNNING = false;
        TASK_PREEMPTED[handle] = false;
    }
}

/// Copy the pool slot's instance name into `out` (truncated to fit);
/// returns the number of bytes copied, or 0 if the slot is inactive.
/// Used by the `ipc dump` shell command (IPC epic, Sprint 2).
pub fn instance_name(handle: usize, out: &mut [u8]) -> usize {
    if handle >= MAX_INSTANCES { return 0; }
    unsafe {
        let s = &POOL[handle];
        if !s.active { return 0; }
        let n = s.name_len.min(out.len());
        out[..n].copy_from_slice(&s.name[..n]);
        n
    }
}

/// Call `f(handle, name, mem_pages)` for each active pool slot.
///
/// Used by the `ps` shell command to display running instances.
pub fn for_each_instance<F: FnMut(usize, &str, usize)>(mut f: F) {
    unsafe {
        for (i, s) in (*core::ptr::addr_of!(POOL)).iter().enumerate() {
            if s.active {
                let name = core::str::from_utf8(&s.name[..s.name_len]).unwrap_or("?");
                f(i, name, s.mem_pages);
            }
        }
    }
}

/// Number of live pool slots (read by the `mem` shell command).
pub fn instance_count() -> usize {
    let mut n = 0;
    for_each_instance(|_, _, _| n += 1);
    n
}

// ── Task execution helpers ────────────────────────────────────────────────────

/// Outcome of a single execution step for a cooperative task.
#[allow(dead_code)]
pub enum TaskResult {
    /// The entry function returned normally; holds the top-of-stack value
    /// (the function's return value), if any.
    Completed(Option<i64>),
    /// The module called `env.yield` or `env.sleep_ms` and surrendered the CPU.
    /// Call [`resume_task`] to continue execution from the same point.
    Yielded,
}

/// Begin executing the export named `entry` on an already-spawned instance.
///
/// Pushes `args` onto the value stack before calling.  Returns
/// [`TaskResult::Yielded`] if the module calls `env.yield` or `env.sleep_ms`
/// before returning; call [`resume_task`] to continue from where it stopped.
///
/// Execution runs on the task's dedicated fiber stack so that JIT call chains
/// are preserved intact across yield/resume cycles.
pub fn start_task(handle: usize, entry: &str, args: &[i32]) -> Result<TaskResult, RunError> {
    if handle >= MAX_INSTANCES { return Err(RunError::EntryNotFound); }
    unsafe {
        if !POOL[handle].active { return Err(RunError::EntryNotFound); }
    }

    let bytes = unsafe { POOL[handle].inst.assume_init_ref().bytes };
    let module   = load(bytes).map_err(RunError::Load)?;
    let func_idx = find_export(&module, entry)
        .ok_or(RunError::EntryNotFound)? as usize;

    {
        let inst = unsafe { POOL[handle].inst.assume_init_mut() };
        inst.interp.reset_for_call();
        for &arg in args {
            if inst.interp.vsp >= STACK_DEPTH {
                return Err(RunError::Interp(InterpError::StackOverflow));
            }
            inst.interp.vstack[inst.interp.vsp] = arg as i64;
            inst.interp.vsp += 1;
        }
        // Zero-pad missing entry args up to the export's parameter count:
        // `task-run mod` (no args) must work when `main` declares params —
        // both execution paths hard-fail on an underflowed entry (IPC epic,
        // Sprint 1: `ipc_srv` mode dispatch reads its mode param).
        let n_params = inst.interp.param_count(func_idx);
        while inst.interp.vsp < n_params {
            if inst.interp.vsp >= STACK_DEPTH {
                return Err(RunError::Interp(InterpError::StackOverflow));
            }
            inst.interp.vstack[inst.interp.vsp] = 0;
            inst.interp.vsp += 1;
        }
    }

    unsafe {
        CURRENT_TASK_SLOT = handle;
        PENDING_FUNC_IDX  = func_idx;
        FIBER_DONE        = false;
        TASK_PREEMPTED[handle] = false;

        // This task's JIT module context + host-call state must be live
        // before its fiber runs (IPC epic, Sprint 1).
        restore_jit_ctx(handle);
        restore_task_jit_state(handle);

        // Set up a fresh fiber stack.  The layout (growing downward from
        // stack_top = 16n) after the context switch pops 6 saved-regs + ret:
        //   RSP = stack_top - 8   (16n - 8, correct System V entry alignment)
        //   Execution jumps to task_first_entry.
        let base      = TASK_STACKS[handle].0.as_mut_ptr();
        let stack_top = ((base as usize + TASK_STACK_SIZE) & !15) as *mut usize;
        // Slot layout (8 bytes each, index from stack_top downward):
        //   [-1]: unused padding   [-2]: task_first_entry (ret addr)
        //   [-3..=-8]: 0 (r15..rbp callee-saved regs)
        // Initial TASK_RSP points at the r15 slot (index -8, i.e. -64 bytes).
        let rsp_init = stack_top.sub(8); // points at r15 slot
        // Zero the 6 callee-saved slots.
        core::ptr::write_bytes(rsp_init as *mut u8, 0, 48);
        // Write task_first_entry as the return address (slot -2 from stack_top).
        *stack_top.sub(2) = task_first_entry as *const () as usize;
        TASK_RSP[handle] = rsp_init as usize;

        // Arm the preemption watchdog, then switch to the task fiber.
        // Returns when the task yields, completes, or is preempted.
        TASK_START_TICK[handle] = crate::drivers::pit::ticks();
        TASK_RUNNING = true;
        task_context_switch(&raw mut ENGINE_RSP, TASK_RSP[handle]);
        TASK_RUNNING = false;

        fiber_outcome()
    }
}

/// Continue a suspended task from the exact point it yielded.
///
/// The task's fiber stack is restored, resuming execution transparently inside
/// the yield call that originally suspended it.
///
/// If the task was force-suspended by the preemption watchdog (it ran past
/// [`QUANTUM_TICKS`] without yielding), its frame is a frozen interrupt
/// context rather than a yield call site, so execution resumes through the
/// `resume_preempted` trampoline instead: registers are popped from the
/// frozen frame and `iretq` drops back into the middle of the task code.
pub fn resume_task(handle: usize) -> Result<TaskResult, RunError> {
    if handle >= MAX_INSTANCES { return Err(RunError::EntryNotFound); }
    unsafe {
        if !POOL[handle].active { return Err(RunError::EntryNotFound); }
        CURRENT_TASK_SLOT = handle;
        FIBER_DONE        = false;

        // This task's JIT module context + host-call state must be live
        // before its fiber runs — including across the preempt trampoline
        // (IPC epic, Sprint 1: another task's spawn/fiber may have run in
        // between, re-publishing the JIT globals over this one's).
        restore_jit_ctx(handle);
        restore_task_jit_state(handle);

        // Arm the preemption watchdog, then switch to the task fiber.
        TASK_START_TICK[handle] = crate::drivers::pit::ticks();
        TASK_RUNNING = true;
        if TASK_PREEMPTED[handle] {
            TASK_PREEMPTED[handle] = false;
            // Trampoline: does not return normally — control comes back here
            // (via the yield path) when the task next yields or completes.
            resume_preempted(handle);
        } else {
            task_context_switch(&raw mut ENGINE_RSP, TASK_RSP[handle]);
        }
        TASK_RUNNING = false;

        fiber_outcome()
    }
}

// ── Convenience wrapper ───────────────────────────────────────────────────────

/// Convenience wrapper: spawn, execute `entry` to completion, then destroy.
///
/// Cooperative yields (`env.yield`, `env.sleep_ms`) are drained synchronously —
/// the module is immediately resumed after each yield.  This is suitable for
/// short synchronous invocations from the shell (`run` command); long-running
/// or truly concurrent modules should use [`spawn`] + [`start_task`] +
/// [`task`](crate::wasm::task) instead.
#[allow(dead_code)]
pub fn run(bytes: &'static [u8], entry: &str, args: &[i32]) -> Result<Option<i64>, RunError> {
    let handle = spawn("", bytes)?;
    let mut result = start_task(handle, entry, args);
    // Drain cooperative yields: keep resuming until completion or a real
    // error.  A Ctrl+C kill request aborts the drain (the preemptive
    // watchdog guarantees `Yielded` comes back even from non-yielding code).
    while let Ok(TaskResult::Yielded) = result {
        if crate::wasm::task::take_kill_request() {
            destroy(handle);
            return Err(RunError::Killed);
        }
        result = resume_task(handle);
    }
    let final_result = match result {
        Ok(TaskResult::Completed(v)) => Ok(v),
        Ok(TaskResult::Yielded)      => unreachable!(),
        Err(e)                       => Err(e),
    };
    destroy(handle);
    final_result
}

