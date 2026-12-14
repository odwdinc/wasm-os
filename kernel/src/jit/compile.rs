// jit/compile.rs — WASM→x86-64 JIT compiler: function bodies, control flow,
// calls, and memory ops.  Functions using unsupported opcodes are not
// compiled; the interpreter runs those as a per-function fallback.
//
// Calling convention (System V AMD64):
//   RDI → R15 = linear memory base   (*mut u8)
//   RSI → R14 = globals base          (*mut i64)
//   RDX → R13 = locals base           (*mut i64, caller-provided; params pre-filled)
//   R12        = WASM operand-stack base (value of RSP after prologue)
//
// WASM operand stack IS the x86 RSP stack.  `push`/`pop` map directly.
//
// JIT→JIT calls:
//   Callee locals are allocated on the x86 stack (sub rsp, n*8) before the call.
//   The callee receives `rdx = rsp` (the allocated locals area).
//   After return, the caller does `add rsp, n*8` + optionally `push rax`.
//   The x86 `call` instruction pushes the return address *below* the WASM TOS,
//   so existing WASM values are undisturbed.
//
// JIT→host calls:
//   Args are marshalled via static JIT_HOST_VSTACK / JIT_HOST_VSP.
//   A Rust trampoline (jit_call_host) handles the call and Result<>.
//   On yield: sets JIT_YIELDED and returns 0; the JIT code emits an early
//   return, and the engine detects JIT_YIELDED after the outermost JIT call.
//
// Recursive calls:
//   JIT code loads the callee fn-ptr from JIT_FN_TABLE[idx] at runtime (not
//   embedded at compile time), so self-calls and mutual recursion work after
//   the table is populated by compile_jit.

use super::emit::{CodeBuf, Cond, Reg};
use crate::wasm::loader::read_u32_leb128;
use crate::wasm::interp::{read_i32_leb128, read_i64_leb128, HostFn, InterpError, MAX_FUNCS, MAX_LOCALS, MAX_TABLE, MAX_TYPES};
use crate::wasm::opcode;
use core::ptr::addr_of_mut;

// ── Runtime statics ───────────────────────────────────────────────────────────

/// Marshalling stack for JIT → host calls.  Args are popped from the WASM x86
/// stack into this buffer; the result (if any) is read from here after the call.
pub static mut JIT_HOST_VSTACK: [i64; 64] = [0i64; 64];
/// Virtual stack pointer into JIT_HOST_VSTACK.  Set to n_args before each host call.
pub static mut JIT_HOST_VSP: usize = 0;
/// Per-task snapshots of the JIT host-call marshalling state, across fiber
/// switches (IPC epic, Sprint 1).
///
/// A task's `JIT_HOST_VSP` / `JIT_HOST_STATUS` are part of its execution
/// context: a blocking host fn (`env.yield`, `env.sleep_ms`, `ipc.call`) or a
/// watchdog preemption switches to another task, whose host calls clobber
/// these globals before the frozen task resumes and its emitted code reads
/// them back (`emit_host_call_check`).  Saved at the switch-out points
/// (`host_yield` / `host_sleep_ms` / `host_ipc_call` / `note_pit_tick` in
/// engine.rs); restored at the switch-in points (`start_task` / `resume_task`).
pub static mut JIT_TASK_VSP: [usize; crate::wasm::engine::MAX_INSTANCES] =
    [0; crate::wasm::engine::MAX_INSTANCES];
/// Per-task `JIT_HOST_STATUS` counterpart of [`JIT_TASK_VSP`].
pub static mut JIT_TASK_STATUS: [i32; crate::wasm::engine::MAX_INSTANCES] =
    [0; crate::wasm::engine::MAX_INSTANCES];
/// Status set by jit_call_host: 0 = ok, 1 = yielded, 2 = error/trap.
pub static mut JIT_HOST_STATUS: i32 = 0;
/// Set to true when a host call returns Yielded; propagated up JIT call chain.
pub static mut JIT_YIELDED: bool = false;
/// Set to true when a host call returns Exited (env.exit); checked by interpreter after JIT_YIELDED.
pub static mut JIT_EXITED: bool = false;

/// Per-opcode rejection counts: incremented when jit_compile_body hits `_ => return false`.
/// Index = opcode byte value. Printed by compile_jit after compilation.
pub static mut JIT_REJECT_OPS: [u32; 256] = [0u32; 256];
/// Functions rejected because result_count > 1.
pub static mut JIT_REJECT_MULTIRET: u32 = 0;
// Commented out: never incremented — call_indirect is compiled and
// dispatched at runtime through `jit_call_indirect_dispatch`, and forward
// calls compile (an empty JIT_FN_TABLE slot is diagnosed via
// `jit_null_slot_dbg` instead).
// /// Rejection counter for OP_CALL_INDIRECT.
// pub static mut JIT_REJECT_CALL_INDIRECT: u32 = 0;
// /// Rejection counter for direct calls to not-yet-compiled callees.
// pub static mut JIT_REJECT_FWD_CALL: u32 = 0;
/// Functions rejected because n_params + n_declared_locals > MAX_LOCALS.
/// The caller-side locals area is fixed at MAX_LOCALS slots; exceeding it
/// would let the prologue's zero-init loop scribble over the caller's
/// saved-regs / return-address slots.
pub static mut JIT_REJECT_TOO_MANY_LOCALS: u32 = 0;
/// Functions rejected because the CPU lacks a feature the emitted instruction
/// needs (E1 finding #1): `roundss`/`roundsd` need SSE4.1, `popcnt` needs
/// SSE4.2.  Without the gate these faulted `#UD` (vec 6) — a guest crash, not a
/// trap — on a CPU without the feature.  Rejecting leaves an empty
/// `JIT_FN_TABLE` slot, so the function traps loudly on a JIT→JIT call
/// (`JIT_TRAP_UNCOMPILED`) or falls back to the interpreter's software path
/// when interpreter-dispatched.  Counted separately from `JIT_REJECT_OPS`
/// (the reason is a missing CPU feature, not an unsupported opcode); printed
/// in `compile_jit`'s reject summary.
pub static mut JIT_REJECT_NO_CPU_FEATURE: u32 = 0;

/// Active WASM linear memory byte length — updated by compile_jit and jit_memory_grow.
pub static mut JIT_MEM_LEN: usize = 0;
/// Active WASM memory page count (64 KiB pages) — kept in sync with interpreter.
pub static mut JIT_CURRENT_PAGES: u64 = 0;
/// Maximum allowed pages — set once at module instantiation.
pub static mut JIT_MAX_PAGES: u64 = 0;

/// WASM function table (element section), indexed by indirect call index → absolute function index.
/// u32::MAX = null (uninitialised).
pub static mut JIT_WASM_TABLE: [u32; MAX_TABLE] = [u32::MAX; MAX_TABLE];
/// Number of valid entries in JIT_WASM_TABLE.
pub static mut JIT_WASM_TABLE_SIZE: u32 = 0;

/// Signature index for every function, indexed by absolute function index
/// (imports first, then defined).  Mirrors the interpreter's `all_func_types`.
/// Published so `jit_call_indirect_dispatch` can perform the runtime type
/// check that the interpreter does (`IndirectCallTypeMismatch`) — without it
/// the JIT silently calls a table entry whose signature does not match the
/// call site, marshalling arguments for the wrong layout.
pub static mut JIT_ALL_FUNC_TYPES: [u32; MAX_FUNCS] = [u32::MAX; MAX_FUNCS];
/// Parameter count per signature index.  Mirrors the interpreter's
/// `type_param_counts`.
pub static mut JIT_TYPE_PARAM_COUNTS: [u32; MAX_TYPES] = [0u32; MAX_TYPES];
/// Result count per signature index.  Mirrors the interpreter's
/// `type_result_counts`.
pub static mut JIT_TYPE_RESULT_COUNTS: [u32; MAX_TYPES] = [0u32; MAX_TYPES];
/// Number of `call_indirect` dispatches rejected for a signature mismatch.
pub static mut JIT_REJECT_TYPE_MISMATCH: u32 = 0;

/// Number of times a defined WASM function was dispatched via the interpreter instead of JIT.
pub static mut JIT_MISS_COUNT: u64 = 0;

/// Number of JIT OOB memory-access traps fired (bounds check failed → early return 0).
pub static mut JIT_OOB_COUNT: u64 = 0;

/// When true, the JIT's out-of-bounds trap path calls `jit_oob_dbg` to report
/// the failing effective address.  Costs ~35 bytes per memory access, so turn
/// it off once the trap is understood.
const JIT_OOB_TRACE: bool = false;

/// call_indirect dispatch counter — incremented each time the runtime dispatcher fires.
pub static mut JIT_CALL_INDIRECT_COUNT: u64 = 0;
/// call_indirect no-jit counter — target not compiled, call skipped.
pub static mut JIT_CI_NO_JIT_COUNT: u64 = 0;

/// Trampoline called from JIT code when invoking a host function.
///
/// # Safety
/// Called from emitted machine code with a validated host fn pointer.
/// JIT_HOST_VSTACK and JIT_HOST_VSP must be set up by the caller.
#[no_mangle]
pub unsafe extern "C" fn jit_call_host(fn_ptr: usize, mem_ptr: *mut u8, mem_len: usize) -> i64 {
    let host_fn: HostFn = core::mem::transmute(fn_ptr);
    let mem = core::slice::from_raw_parts_mut(mem_ptr, mem_len);
    JIT_HOST_STATUS = 0;
    
    // Create raw pointers to the statics
    let stack_ptr = &raw mut JIT_HOST_VSTACK;
    let sp_ptr = &raw mut JIT_HOST_VSP;
    
    // Convert raw pointers back to references for the host_fn call
    // SAFETY: We have exclusive access to these statics during this function call
    match host_fn(&mut *stack_ptr, &mut *sp_ptr, mem) {
        Ok(()) => {
            if *sp_ptr > 0 {
                (*stack_ptr)[*sp_ptr - 1]
            } else {
                0
            }
        }
        Err(InterpError::Yielded) => {
            JIT_YIELDED = true;
            JIT_HOST_STATUS = 1;
            0
        }
        Err(InterpError::Exited) => {
            JIT_EXITED = true;
            JIT_HOST_STATUS = 2;
            0
        }
        // A real host error must not look like `Exited`.  Both used to set
        // `JIT_HOST_STATUS = 2`, which `emit_host_call_check` answers with a
        // fabricated 0 and an unwound stack — so a failing host call was
        // indistinguishable from a successful one returning 0 (E1 finding
        // #2).  Trap with the interpreter's own error instead, the same way
        // the uncompiled-slot path traps for `call_indirect` below.
        Err(e) => crate::wasm::engine::trap_fiber(e),
    }
}

/// The JIT code address of the most recent `call_indirect` dispatch, recorded
/// by `jit_ic_dispatch_stub` so the OOB trap in `jit_call_indirect_dispatch`
/// can name the trapping call site (nearest `JIT_FN_TABLE` entry below it).
#[no_mangle]
pub static mut JIT_IC_RA: u64 = 0;

unsafe extern "C" {
    fn jit_ic_dispatch_stub();
}

core::arch::global_asm!(
    ".text",
    ".globl jit_ic_dispatch_stub",
    "jit_ic_dispatch_stub:",
    "    lea r11, [rip + JIT_IC_RA]",
    "    mov r10, [rsp]",
    "    mov [r11], r10",
    "    jmp jit_call_indirect_dispatch",
);

/// Trampoline called from JIT code for every `call_indirect`.
///
/// Performs the runtime table lookup and dispatches to either:
///   - the JIT-compiled function (if `JIT_FN_TABLE[abs_fn_idx] != 0`), or
///   - the host import (if `JIT_HOST_FN_TABLE[abs_fn_idx] != 0`), or
///   - traps via JIT_YIELDED if neither is available.
///
/// `locals_ptr` is the pre-filled locals area on the caller's x86 stack
/// (params occupy slots `[0, n_params)`; declared locals beyond that are
/// already zeroed by the caller).
///
/// # Safety
/// Called from emitted machine code.  All pointers must be valid for the
/// duration of the call; the static tables must be initialised.
#[no_mangle]
pub unsafe extern "C" fn jit_call_indirect_dispatch(
    table_idx:     u32,
    expected_type: u32,
    n_results:     u32,
    locals_ptr:    *mut i64,
    mem_ptr:       *mut u8,
    globals_ptr:   *mut i64,
) -> i64 {
    JIT_CALL_INDIRECT_COUNT += 1;

    // Arity is derived from the call site's signature index rather than passed
    // separately, so the second argument slot carries `expected_type` and the
    // type check below can compare type indices directly.
    let n_params: u32 = if (expected_type as usize) < MAX_TYPES {
        JIT_TYPE_PARAM_COUNTS[expected_type as usize]
    } else {
        0
    };

    // Every failure path below **traps**.  They used to set `JIT_YIELDED` and
    // `return 0`, which made the engine resume the task — re-running the
    // identical failing call and yielding again, forever.  That is an infinite
    // loop with no error line, i.e. the "quieter still" half of E1 Sprint 1
    // item 1.4.  The errors match what the interpreter raises for the same
    // conditions (`interp.rs`, `OP_CALL_INDIRECT`).
    let tbl_size = JIT_WASM_TABLE_SIZE;
    if table_idx >= tbl_size {
        // Name the trapping call site: `jit_ic_dispatch_stub` recorded the JIT
        // code address that dispatched this call; report the nearest compiled
        // function start at or below it (`caller_fn_abs`) so the site maps back
        // to a wasm function via the module's function list.
        let ra = unsafe { JIT_IC_RA } as usize;
        let jit_tbl = &raw const crate::jit::JIT_FN_TABLE;
        let mut best_code = 0usize;
        let mut best_fn = usize::MAX;
        for i in 0..crate::jit::JIT_TABLE_SIZE {
            let p = unsafe { (*jit_tbl)[i] };
            if p != 0 && p <= ra && p > best_code {
                best_code = p;
                best_fn = i;
            }
        }
        crate::println!(
            "[jit] indirect call OOB: idx={} >= size={} ra={:#x} caller_fn_abs={} caller_code={:#x}",
            table_idx, tbl_size, ra, best_fn, best_code
        );
        crate::wasm::engine::trap_fiber(InterpError::IndirectCallNull);
    }

    let table_ptr = &raw const JIT_WASM_TABLE;
    let abs_fn_idx = (*table_ptr)[table_idx as usize];
    if abs_fn_idx == u32::MAX {
        crate::println!("[jit] indirect call to null entry, idx={}", table_idx);
        crate::wasm::engine::trap_fiber(InterpError::IndirectCallNull);
    }
    let abs = abs_fn_idx as usize;
    if abs >= crate::jit::JIT_TABLE_SIZE {
        crate::println!("[jit] indirect call: abs_idx={} out of range", abs);
        crate::wasm::engine::trap_fiber(InterpError::FuncIndexOutOfRange);
    }

    // Runtime signature check — mirrors the interpreter's
    // `IndirectCallTypeMismatch`, which compares type *indices*, not arity.
    // The emitted code marshals arguments according to the call site's
    // signature; a table entry with a different (even structurally identical)
    // type index means the callee would read its params from the wrong slots.
    // Comparing indices directly is the spec-correct check and is strictly
    // stronger than comparing param/result counts.
    let sig = JIT_ALL_FUNC_TYPES[abs];
    if sig != expected_type {
        crate::println!(
            "[jit] indirect call type mismatch: idx={} abs={} expected_type={} actual_type={}",
            table_idx, abs, expected_type, sig
        );
        JIT_REJECT_TYPE_MISMATCH += 1;
        crate::wasm::engine::trap_fiber(InterpError::IndirectCallTypeMismatch);
    }

    // Try JIT path first.
    let jit_tbl = &raw const crate::jit::JIT_FN_TABLE;
    let jit_ptr = (*jit_tbl)[abs];
    if jit_ptr != 0 {
        let fn_ptr: crate::jit::emit::JitFn = core::mem::transmute(jit_ptr);
        return fn_ptr(mem_ptr, globals_ptr, locals_ptr);
    }

    // Try host path.
    let host_tbl = &raw const crate::jit::JIT_HOST_FN_TABLE;
    let host_ptr = (*host_tbl)[abs];
    if host_ptr != 0 {
        let np = n_params as usize;
        let stack_ptr = &raw mut JIT_HOST_VSTACK;
        let sp_ptr    = &raw mut JIT_HOST_VSP;
        // Marshal params from locals[0..n_params] → JIT_HOST_VSTACK[0..n_params].
        for i in 0..np {
            (*stack_ptr)[i] = *locals_ptr.add(i);
        }
        *sp_ptr = np;

        let host_fn: HostFn = core::mem::transmute(host_ptr);
        let mem = core::slice::from_raw_parts_mut(mem_ptr, JIT_MEM_LEN);
        JIT_HOST_STATUS = 0;
        match host_fn(&mut *stack_ptr, &mut *sp_ptr, mem) {
            Ok(()) => {
                if n_results > 0 && *sp_ptr > 0 {
                    (*stack_ptr)[*sp_ptr - 1]
                } else {
                    0
                }
            }
            Err(InterpError::Yielded) => {
                JIT_YIELDED     = true;
                JIT_HOST_STATUS = 1;
                0
            }
            Err(InterpError::Exited) => {
                JIT_EXITED      = true;
                JIT_HOST_STATUS = 2;
                JIT_YIELDED     = true;
                0
            }
            // Same as `jit_call_host`: trap with the real error rather than
            // setting `JIT_YIELDED` and fabricating a 0 (E1 finding #2).
            Err(e) => crate::wasm::engine::trap_fiber(e),
        }
    } else {
        // The target is in the WASM table but was never compiled and is not a
        // host import — the indirect twin of `emit_jit_call`'s empty-slot path.
        // Trap and name it rather than returning 0.  E1 Sprint 1, item 1.4.
        JIT_CI_NO_JIT_COUNT += 1;
        crate::println!("[jit] indirect call: abs={} not dispatchable (jit=0, host=0)", abs);
        crate::wasm::engine::trap_fiber(InterpError::UncompiledFunction);
    }
}

/// Called from JIT code to implement `memory.grow`.
///
/// # Safety
/// `mem_ptr` must be the WASM linear memory base (R15 in JIT calling convention).
/// `JIT_CURRENT_PAGES` / `JIT_MAX_PAGES` / `JIT_MEM_LEN` must be initialised.
#[no_mangle]
pub unsafe extern "C" fn jit_memory_grow(delta: u64, mem_ptr: *mut u8) -> i64 {
    let delta = delta as u32;
    let old   = JIT_CURRENT_PAGES as u32;
    if (old as u64).saturating_add(delta as u64) <= JIT_MAX_PAGES {
        let old_bytes = old as usize * 65536;
        let new_bytes = (old + delta) as usize * 65536;
        // Zero-fill the newly allocated region.
        core::slice::from_raw_parts_mut(mem_ptr.add(old_bytes), new_bytes - old_bytes).fill(0);
        JIT_CURRENT_PAGES = (old + delta) as u64;
        JIT_MEM_LEN       = new_bytes;
        // Keep the running pool slot's JIT ctx snapshot in sync (IPC epic,
        // Sprint 1): the ctx is re-published on every fiber switch, so a grow
        // not written through would silently revert this module's bounds
        // checks on resume.
        crate::wasm::engine::note_jit_mem_grow(JIT_MEM_LEN, JIT_CURRENT_PAGES);
        old as i64
    } else {
        // Value copy: a format argument would capture a *reference* to the
        // `static mut` and trip the `static_mut_refs` lint.
        let max_pages = JIT_MAX_PAGES;
        crate::println!("[jit_memory_grow] FAIL: {} + {} > max {}", old, delta, max_pages);
        -1
    }
}

/// Called from JIT code to implement `memory.copy`.
/// Stack order (TOS first): count, src, dst  → args: dst, src, count, mem_ptr.
///
/// All three operands are narrowed to `u32` first.  The JIT does not mask the
/// values it pushes for i32 (see `emit_zext_addr_rax`), so a slot's high half
/// can be garbage; WASM's addresses and lengths are `u32`, and checking the
/// raw 64-bit value would compare a huge number against `JIT_MEM_LEN` and
/// silently drop the copy.
#[no_mangle]
pub unsafe extern "C" fn jit_memory_copy(dst: u64, src: u64, count: u64, mem_ptr: *mut u8) {
    let n = (count as u32) as usize;
    if n == 0 { return; }
    let d = (dst as u32) as usize;
    let s = (src as u32) as usize;
    if d.saturating_add(n) <= JIT_MEM_LEN && s.saturating_add(n) <= JIT_MEM_LEN {
        core::ptr::copy(mem_ptr.add(s), mem_ptr.add(d), n);
    }
}

/// Called from JIT code to implement `memory.fill`.
/// Stack order (TOS first): count, val, dst  → args: dst, val, count, mem_ptr.
/// Narrowed to `u32` for the same reason as `jit_memory_copy`.
#[no_mangle]
pub unsafe extern "C" fn jit_memory_fill(dst: u64, val: u64, count: u64, mem_ptr: *mut u8) {
    let n = (count as u32) as usize;
    if n == 0 { return; }
    let d = (dst as u32) as usize;
    if d.saturating_add(n) <= JIT_MEM_LEN {
        core::ptr::write_bytes(mem_ptr.add(d), val as u8, n);
    }
}


pub fn print_jit_reject_stats() {
    #[allow(static_mut_refs)]
    unsafe {
        crate::println!("[jit] reject stats:");
        for (op, &count) in JIT_REJECT_OPS.iter().enumerate() {
            if count > 0 {
                crate::println!("  op 0x{:02X}: {}", op, count);
            }
        }
    }
}

/// Reject the function being compiled because the CPU lacks a feature the next
/// instruction would need (E1 finding #1).  Bumps [`JIT_REJECT_NO_CPU_FEATURE`],
/// names the reason on serial (mirroring the `too_many_locals` reject), and
/// returns `false` so `jit_compile_body` leaves an empty `JIT_FN_TABLE` slot —
/// the function then traps loudly on a JIT→JIT call (`JIT_TRAP_UNCOMPILED`) or
/// falls back to the interpreter's software path when interpreter-dispatched,
/// instead of faulting `#UD` on a CPU without the feature.
fn reject_no_cpu_feature(reason: &str, op: u8, func_abs_idx: usize) -> bool {
    unsafe { JIT_REJECT_NO_CPU_FEATURE += 1; }
    crate::println!(
        "[jit] fn abs={} REJECT no_cpu_feature: {} (op=0x{:02X})",
        func_abs_idx, reason, op,
    );
    false
}

// ── Control-flow compilation structures ──────────────────────────────────────

// Control-flow capacity.  Both were sized for hand-written wasm and are far
// too small for LLVM-compiled Rust: rustc lowers a large `match` into a chain
// of nested `block`s (one per arm) and a jump-table `br_table`.  Measured on
// `gb.wasm` (rgy): `Cpu::decode` nests **495** blocks and its `br_table`s carry
// up to **257** labels, which put 371 forward-branch patches on a single block.
// With the old 64/48 limits those functions were rejected, left an empty
// `JIT_FN_TABLE` slot, and every direct call into them silently returned 0 —
// the emulator then diverged and trapped.
const MAX_JIT_CTRL: usize = 512;
const MAX_PATCHES: usize  = 512; // forward-branch patch sites per block
/// Largest `br_table` (entries + default) the JIT will compile.
const MAX_BR_TABLE: usize = 512;

#[derive(Clone, Copy, PartialEq, Debug)]
enum JitBlockKind { Block, Loop, If }

#[derive(Clone, Copy)]
struct JitCtrl {
    kind:        JitBlockKind,
    /// For Loop: x86 byte offset of the first instruction inside the loop body.
    loop_start:  usize,
    /// For If: byte offset of the jz operand (4 bytes to patch with else/end target).
    else_patch:  usize,
    /// True when we've emitted the `if` jz but haven't seen `else` yet.
    has_else_patch: bool,
    /// Byte offsets (start of rel32 operand) for all forward `jmp`/`jcc` in this block.
    patches:     [usize; MAX_PATCHES],
    patch_count: usize,
}

const BLANK_CTRL: JitCtrl = JitCtrl {
    kind: JitBlockKind::Block,
    loop_start: 0, else_patch: 0, has_else_patch: false,
    patches: [0usize; MAX_PATCHES], patch_count: 0,
};

/// Control-frame stack, in BSS rather than on the compile stack.
///
/// `JitCtrl` is ~4 KiB at `MAX_PATCHES = 512`, and a body can nest
/// `MAX_JIT_CTRL` frames deep (LLVM emits one `block` per `match` arm — 495 in
/// rgy's `Cpu::decode`), so an on-stack array would be a ~2 MiB frame.  That is
/// the entire 2 MiB task-fiber budget DE Sprint 0 had to raise after a
/// stack-clash underflow (`docs/de_work.md` Bug 2/3).  Compilation runs once
/// per function at spawn, single-threaded and non-reentrant, so BSS is safe —
/// and being all-zero it costs nothing in the image.
///
/// Every field is written by `ctrl_push!` before it is read, so the array does
/// not need re-zeroing between functions.
static mut JIT_CTRL: [JitCtrl; MAX_JIT_CTRL] = [BLANK_CTRL; MAX_JIT_CTRL];

// ── Call-target info (passed from compile_jit) ────────────────────────────────

/// Per-function call dispatch info, indexed by absolute function index.
#[derive(Clone, Copy)]
pub struct CallTarget {
    /// Raw function pointer (HostFn or JitFn) cast to usize.  0 = not available.
    pub fn_ptr:   usize,
    pub n_params:  usize,
    pub n_results: usize,
    pub is_host:   bool,
    /// Host function may return Yielded (sleep_ms, yield).
    #[allow(dead_code)]
    pub may_yield: bool,
}

#[allow(dead_code)]
const BLANK_TARGET: CallTarget = CallTarget {
    fn_ptr: 0, n_params: 0, n_results: 0, is_host: false, may_yield: false,
};

// ── Address helpers ───────────────────────────────────────────────────────────

#[inline(always)]
fn jit_host_vstack_addr() -> u64 {
    addr_of_mut!(JIT_HOST_VSTACK) as u64
}
#[inline(always)]
fn jit_host_vsp_addr() -> u64 {
    addr_of_mut!(JIT_HOST_VSP) as u64
}
#[inline(always)]
fn jit_host_status_addr() -> u64 {
   addr_of_mut!(JIT_HOST_STATUS) as u64 
}
#[inline(always)]
fn jit_yielded_addr() -> u64 {
    addr_of_mut!(JIT_YIELDED) as u64
}
#[inline(always)]
fn jit_fn_table_addr() -> u64 {
    addr_of_mut!(crate::jit::JIT_FN_TABLE) as u64
}
/// Address of the engine's trap stub, called from JIT'd code for every wasm
/// trap — `unreachable`, integer divide by zero, out-of-bounds memory access,
/// and a call into a `JIT_FN_TABLE` slot the compiler rejected.
fn jit_trap_addr() -> u64 {
    crate::wasm::engine::jit_trap as *const () as usize as u64
}

/// Where `engine::jit_trap`'s second argument comes from.
enum TrapDetail {
    /// A compile-time immediate (a function index, or 0 for "no payload").
    Imm(u64),
    /// The value already in RAX — the out-of-bounds effective address.  Using
    /// this avoids a redundant move, and more importantly avoids clobbering RAX
    /// before the stub has read it.
    Rax,
}

/// Emit a call to `engine::jit_trap(code, detail)`.
///
/// The stub marks the fiber failed and switches back to the engine, so it
/// never returns to this fiber.  The RSP dance mirrors the original
/// `OP_UNREACHABLE` stub: the WASM operand stack *is* the x86 stack and is not
/// guaranteed 16-byte aligned at an arbitrary opcode, so park it in RBX
/// (callee-saved, restored by the epilogue), align, call, restore.  RBX is
/// already used this way at every other JIT→Rust call site (`memory.grow`,
/// `memory.copy`, host calls), so clobbering it here is consistent.
fn emit_trap(buf: &mut CodeBuf, code: u64, detail: TrapDetail) {
    buf.emit_mov_rr(Reg::Rbx, Reg::Rsp);   // save WASM stack ptr
    buf.emit_and_rsp_align16();
    buf.emit_mov_ri64(Reg::Rdi, code);
    match detail {
        TrapDetail::Imm(v) => buf.emit_mov_ri64(Reg::Rsi, v),
        // RAX holds the payload; move it into the argument register before RAX
        // is overwritten with the stub address.
        TrapDetail::Rax    => buf.emit_mov_rr(Reg::Rsi, Reg::Rax),
    }
    buf.emit_mov_ri64(Reg::Rax, jit_trap_addr());
    buf.emit_call_r(Reg::Rax);
    buf.emit_mov_rr(Reg::Rsp, Reg::Rbx);   // dead; keeps the trampoline shape
}

/// Emit a complete WASM integer divide or remainder.
///
/// On entry the operands are already popped: **divisor in RCX, dividend in
/// RAX**.  Two things must hold before the hardware divides, and both used to
/// be "handled" by returning 0 instead:
///
///  1. **The divisor is non-zero** → trap `DivisionByZero`, matching the
///     interpreter.  This guard used to emit `mov rsp, r12; xor rax, rax; ret`
///     — a silent 0 indistinguishable from a real quotient (E1 Sprint 1).
///  2. **The signed case is not `INT_MIN / -1`.**  x86 `idiv` raises #DE when
///     the quotient does not fit the destination, which is exactly
///     `i32::MIN / -1` and `i64::MIN / -1`.  That is a *fault*, not a trap, so
///     before this fix those two divisions crashed the guest outright.  WASM
///     defines them as wrapping rather than trapping (`x / -1 == -x`,
///     `x % -1 == 0`), so they are computed here.  The interpreter already
///     agreed for i32 and for the i64 remainder; E1 Sprint 1 removed its stray
///     `i64.div_s` trap so the two match.
///
/// `signed`/`res64` pick the x86 form; `want_rem` selects the remainder (whose
/// result lands in RDX, and which is always 0 for a `-1` divisor).
///
/// The zero-divisor trap block is emitted *inline* between the guard and the
/// division, skipped by a forward `JNZ` — the same shape the original guard
/// used, but rel32 instead of rel8.  The rel8 form silently truncated when the
/// trap block grew past 127 bytes, turning a forward jump into a backward one.
fn emit_div_rem(buf: &mut CodeBuf, signed: bool, res64: bool, want_rem: bool) {
    // ── Guard 1: zero divisor ──────────────────────────────────────────────
    if res64 {
        buf.emit_test_rr(Reg::Rcx);            // test rcx, rcx
    } else {
        buf.emit_u8(0x85); buf.emit_u8(0xC9);  // test ecx, ecx
    }
    buf.emit_u8(0x0F); buf.emit_u8(0x85);      // JNZ rel32 → .normal
    let jnz_patch = buf.emit_rel32_placeholder();

    // .trap: divisor == 0.  Reached by fall-through only; never returns.
    emit_trap(buf, crate::wasm::engine::JIT_TRAP_DIV_BY_ZERO, TrapDetail::Imm(0));
    let normal = buf.pos();
    buf.patch_rel32(jnz_patch, jnz_patch + 4, normal);

    // ── Guard 2 (signed only): divisor == -1 must never reach idiv ─────────
    let mut minus_one_patch: Option<usize> = None;
    if signed {
        if res64 { buf.emit_rex_w(); }
        buf.emit_u8(0x81); buf.emit_u8(0xF9); // cmp rcx/ecx, imm32
        buf.emit_u32(0xFFFF_FFFF);            // -1 (imm32 sign-extends to 64)
        buf.emit_u8(0x0F); buf.emit_u8(0x84); // JZ rel32 → .minus_one
        let p = buf.emit_rel32_placeholder();
        minus_one_patch = Some(p);
    }

    // .normal: the real division.
    if signed {
        if res64 { buf.emit_rex_w(); buf.emit_u8(0x99); } // cqo
        else     { buf.emit_u8(0x99); }                   // cdq
    } else if res64 {
        buf.emit_xor_rr(Reg::Rdx, Reg::Rdx);              // xor rdx, rdx
    } else {
        buf.emit_u8(0x31); buf.emit_u8(0xD2);             // xor edx, edx
    }
    if res64 { buf.emit_rex_w(); }
    buf.emit_u8(0xF7);
    buf.emit_u8(if signed { 0xF9 } else { 0xF1 });        // idiv / div  ecx
    buf.emit_push(if want_rem { Reg::Rdx } else { Reg::Rax });
    buf.emit_u8(0xE9);                                   // JMP rel32 → .done
    let jmp_patch = buf.emit_rel32_placeholder();

    // .minus_one: `x / -1 == -x` and `x % -1 == 0` in two's-complement
    // wrapping — including x == INT_MIN, where `-x` wraps back to INT_MIN,
    // which is exactly the WASM-defined result.
    let minus_one = buf.pos();
    if want_rem {
        buf.emit_xor_rr(Reg::Rax, Reg::Rax);              // 0
    } else if res64 {
        buf.emit_neg(Reg::Rax);                           // neg rax
    } else {
        // 32-bit form, mirroring the `idiv ecx` width above.  The upper half of
        // RAX is left as the dividend had it; every consumer of an i32 result
        // masks to 32 bits, so this matches the surrounding convention without
        // pretending to normalise it.  (Normalising i32 results at all is a
        // separate, pre-existing question — see the E1 notes.)
        buf.emit_u8(0xF7); buf.emit_u8(0xD8);             // neg eax
    }
    buf.emit_push(Reg::Rax);

    let done = buf.pos();
    buf.patch_rel32(jmp_patch, jmp_patch + 4, done);
    if let Some(p) = minus_one_patch {
        buf.patch_rel32(p, p + 4, minus_one);
    }
}

// E1 Sprint 1 removed `jit_null_slot_dbg` and `JIT_NULL_SLOT_COUNT`.  A direct
// call into an empty `JIT_FN_TABLE` slot no longer prints-and-returns-0; it
// traps via `emit_trap(JIT_TRAP_UNCOMPILED, idx)`, whose stub prints the same
// line (`[jit] trap: call to uncompiled fn abs=N`) before ending the task.  A
// counter could only ever reach 1 before the fiber died, so it carried no
// information the trap line did not.

/// Diagnostic: opcode byte and body offset of the last instruction
/// `jit_compile_body` decoded, so a `false` return can be localised.
pub static mut JIT_LAST_OP: u32 = 0;
pub static mut JIT_LAST_IP: usize = 0;

/// When this holds a function's absolute index, the JIT emits entry/exit
/// tracing for that function alone.  `u32::MAX` disables tracing.
///
/// Used to answer "does this function return early, or return a wrong value?"
/// without guessing — the trace prints RSP at entry and RAX/RSP at exit.
pub static mut JIT_TRACE_FN: u32 = u32::MAX; // disabled

/// When this holds a function's absolute index, `interp.rs` prints that
/// function's WASM body bytes and signature before compiling it.  `u32::MAX`
/// disables the dump.  Pair with `JIT_TRACE_FN` to relate emitted behaviour
/// back to the source bytecode.
pub static mut JIT_DUMP_FN: u32 = u32::MAX; // disabled

/// Cap on trace lines.  The traced function is usually called in the inner
/// loop, so uncapped printing would bury the run in serial output.
const JIT_TRACE_LIMIT: u64 = 60;
static mut JIT_TRACE_COUNT: u64 = 0;

/// Print on entry to a traced JIT function.  RSP here is the WASM operand-stack
/// depth at the top of the function frame; `l0`/`l1` are the first two entries
/// of the caller-provided locals area, i.e. param[0] and param[1].
#[no_mangle]
pub extern "C" fn jit_trace_entry(fn_idx: u64, rsp: u64, l0: u64, l1: u64) {
    unsafe { JIT_TRACE_COUNT += 1; }
    if unsafe { JIT_TRACE_COUNT } <= JIT_TRACE_LIMIT {
        crate::println!(
            "[jit-trace] fn={} ENTER rsp={:#x} p0={:#x} p1={:#x}",
            fn_idx, rsp, l0, l1
        );
    }
}

/// Print on exit from a traced JIT function.  `rax` is the value that will be
/// returned to the caller.
#[no_mangle]
pub extern "C" fn jit_trace_ret(fn_idx: u64, rsp: u64, rax: u64) {
    unsafe { JIT_TRACE_COUNT += 1; }
    if unsafe { JIT_TRACE_COUNT } <= JIT_TRACE_LIMIT {
        crate::println!(
            "[jit-trace] fn={} EXIT  rsp={:#x} rax={:#x} yielded={} exited={} oob={}",
            fn_idx, rsp, rax,
            unsafe { JIT_YIELDED }, unsafe { JIT_EXITED },
            unsafe { JIT_OOB_COUNT },
        );
    }
}

/// Diagnostic: called from the JIT's out-of-bounds memory-access trap path.
///
/// The trap path returns 0, which is indistinguishable from a callee that
/// legitimately returns 0.  This prints the failing effective address and the
/// current linear-memory length (first 20 occurrences) so a trapping load can
/// be identified from the serial log.
static mut JIT_OOB_TRACE_COUNT: u64 = 0;

#[no_mangle]
pub extern "C" fn jit_oob_dbg(ea: u64, mem_len: u64) {
    unsafe { JIT_OOB_TRACE_COUNT += 1; }
    if unsafe { JIT_OOB_TRACE_COUNT } <= 20 {
        crate::println!(
            "[jit-oob] #{} ea={:#x} mem_len={:#x} oob_count={}",
            unsafe { JIT_OOB_TRACE_COUNT }, ea, mem_len, unsafe { JIT_OOB_COUNT }
        );
    }
}

#[inline(always)]
fn jit_oob_dbg_addr() -> u64 {
    jit_oob_dbg as *const () as usize as u64
}

#[inline(always)]
fn jit_trace_entry_addr() -> u64 {
    jit_trace_entry as *const () as usize as u64
}

#[inline(always)]
fn jit_trace_ret_addr() -> u64 {
    jit_trace_ret as *const () as usize as u64
}
#[inline(always)]
fn jit_call_host_addr() -> u64 {
    jit_call_host as *const () as usize as u64
}
#[inline(always)]
fn jit_mem_len_addr() -> u64 {
    addr_of_mut!(JIT_MEM_LEN) as u64
}
#[inline(always)]
fn jit_oob_count_addr() -> u64 {
    addr_of_mut!(JIT_OOB_COUNT) as u64
}
#[inline(always)]
#[allow(dead_code)]
fn jit_call_indirect_count_addr() -> u64 {
    addr_of_mut!(JIT_CALL_INDIRECT_COUNT) as u64
}
#[inline(always)]
#[allow(dead_code)]
fn jit_ci_no_jit_count_addr() -> u64 {
    addr_of_mut!(JIT_CI_NO_JIT_COUNT) as u64
}
#[inline(always)]
fn jit_current_pages_addr() -> u64 {
    addr_of_mut!(JIT_CURRENT_PAGES) as u64
}
#[inline(always)]
fn jit_memory_grow_fn_addr() -> u64 {
    jit_memory_grow as *const () as usize as u64
}
#[inline(always)]
fn jit_call_indirect_dispatch_addr() -> u64 {
    // Emitted code calls the stub, which records the return address into
    // JIT_IC_RA and then jumps to the trampoline — so an OOB trap can name
    // the trapping call site.
    jit_ic_dispatch_stub as *const () as usize as u64
}
#[inline(always)]
#[allow(dead_code)]
fn jit_wasm_table_addr() -> u64 {
    addr_of_mut!(JIT_WASM_TABLE) as u64
}
#[inline(always)]
#[allow(dead_code)]
fn jit_wasm_table_size_addr() -> u64 {
    addr_of_mut!(JIT_WASM_TABLE_SIZE) as u64
}
#[inline(always)]
fn jit_memory_copy_fn_addr() -> u64 {
    jit_memory_copy as *const () as usize as u64
}
#[inline(always)]
fn jit_memory_fill_fn_addr() -> u64 {
    jit_memory_fill as *const () as usize as u64
}

// ── Saturating float→int truncation (0xFC sub 0–7) ────────────────────────────

/// Emit code for the `0xFC` trunc_sat family.
///
/// Sub-opcode map (verified against the spec and `wat2wasm`):
///   0 `i32.trunc_sat_f32_s`  1 `i32.trunc_sat_f32_u`
///   2 `i32.trunc_sat_f64_s`  3 `i32.trunc_sat_f64_u`
///   4 `i64.trunc_sat_f32_s`  5 `i64.trunc_sat_f32_u`
///   6 `i64.trunc_sat_f64_s`  7 `i64.trunc_sat_f64_u`
///
/// Boundary classification runs in the integer domain on the IEEE-754 bit
/// pattern (monotonic for same-sign values), matching the interpreter
/// bit-for-bit:
///   s variants: NaN→0, ≥+T→MAX, <−T→MIN, else truncate toward zero
///   u variants: NaN or <0→0, ≥2·T→unsigned MAX, else truncate
/// with T = 2^31/2^63 (result width).  The in-range truncation is a single
/// `cvttss2si`/`cvttsd2si`.  For the u64 variants an input in
/// [2^63, 2^64) overflows the 64-bit convert (INT64_MIN sentinel); the
/// fixup computes `a − 2^63` — exact in both formats — converts it, and
/// re-sets the top bit.
///
/// Registers: rax (bits → result), rdx (bits), rcx (magnitude), r8/r9
/// (constants), xmm0 (convert), xmm1 + edi/rcx (u64 fixup).  R12–R15
/// (WASM stack base, locals, globals, memory) are untouched.
fn emit_trunc_sat(buf: &mut CodeBuf, sub: u32) {
    let is_f32 = matches!(sub, 0 | 1 | 4 | 5);
    let is_u   = sub & 1 == 1;
    let res64  = sub >= 4;

    // IEEE-754 bit patterns for the classification thresholds.
    let (mag_mask, nan_thresh) = if is_f32 {
        (0x0000_0000_7FFF_FFFFu64, 0x0000_0000_7F80_0000u64) // |bits| mask, +inf
    } else {
        (0x7FFF_FFFF_FFFF_FFFFu64, 0x7FF0_0000_0000_0000u64)
    };
    // s variants: +T / −T as raw bit patterns (T = 2^31/2^63).
    let (t_pos, t_neg) = match sub {
        0 => (0x4F00_0000u64, 0xCF00_0000u64),                     // ±2^31 as f32
        2 => (0x41E0_0000_0000_0000u64, 0xC1E0_0000_0000_0000u64), // ±2^31 as f64
        4 => (0x5F00_0000u64, 0xDF00_0000u64),                     // ±2^63 as f32
        6 => (0x43E0_0000_0000_0000u64, 0xC3E0_0000_0000_0000u64), // ±2^63 as f64
        _ => (0, 0),
    };
    // u variants: upper bound 2·T as a raw bit pattern.
    let t_u = match sub {
        1 => 0x4F80_0000u64,            // 2^32 as f32
        3 => 0x41F0_0000_0000_0000u64,  // 2^32 as f64
        5 => 0x5F80_0000u64,            // 2^64 as f32
        7 => 0x43F0_0000_0000_0000u64,  // 2^64 as f64
        _ => 0,
    };

    // Forward-jump patch sites: (rel32 operand offset, label id).
    const L_ZERO: u8 = 0; // NaN / negative → 0
    const L_MAX:  u8 = 1; // signed MAX or unsigned MAX
    const L_NEG:  u8 = 2; // negative-overflow check (s variants)
    const L_MIN:  u8 = 3; // signed MIN (s variants)
    const L_FIX:  u8 = 4; // u64 bias fixup (sub 5/7)
    const L_END:  u8 = 5; // end of the constant blocks (skip target)
    let mut ppos = [usize::MAX; 5];
    let mut plab = [0u8; 5];
    let mut pn = 0usize;
    // Block start positions, captured during emission and patched at the end.
    // l_zero/l_max are assigned unconditionally; the rest only on their arm.
    let l_zero: usize;
    let l_max: usize;
    let mut l_neg = 0usize;
    let mut l_min = 0usize;
    let mut l_fix = 0usize;
    macro_rules! fwd_jcc {
        ($cc:expr, $lab:expr) => {{
            buf.emit_u8(0x0F);
            buf.emit_u8($cc);
            ppos[pn] = buf.pos();
            buf.emit_u32(0);
            plab[pn] = $lab;
            pn += 1;
        }};
    }
    // `cmp dst, src` (CMP r64, r/m64 — reg field is dst; REX.R/REX.B must
    // match, so this is emitted directly rather than via emit_cmp_rr).
    macro_rules! cmp64 {
        ($dst:expr, $src:expr) => {{
            buf.emit_rex_rr($dst, $src);
            buf.emit_u8(0x3B);
            buf.emit_modrm_rr($dst, $src);
        }};
    }

    // Pop the value; copy the bits for the sign test and the conversion.
    buf.emit_pop(Reg::Rax);
    buf.emit_mov_rr(Reg::Rdx, Reg::Rax);
    buf.emit_mov_rr(Reg::Rcx, Reg::Rax);

    // NaN test: |bits| > +inf bits (quiet and signaling, both signs).
    buf.emit_mov_ri64(Reg::R8, mag_mask);
    buf.emit_and_rr(Reg::Rcx, Reg::R8);
    buf.emit_mov_ri64(Reg::R9, nan_thresh);
    cmp64!(Reg::Rcx, Reg::R9);
    fwd_jcc!(0x87, L_ZERO); // ja zero

    // Sign bit: f32 in bit 31 (upper slot half is zero), f64 in bit 63.
    if is_f32 {
        buf.emit_u8(0x85); // test edx, edx (32-bit)
        buf.emit_modrm_rr(Reg::Rdx, Reg::Rdx);
    } else {
        buf.emit_test_rr(Reg::Rdx);
    }

    if is_u {
        fwd_jcc!(0x88, L_ZERO); // js zero (negative → 0; -0.0 included)
        buf.emit_mov_ri64(Reg::R9, t_u);
        cmp64!(Reg::Rdx, Reg::R9);
        fwd_jcc!(0x83, L_MAX); // jae umax (≥ 2^32/2^64)
    } else {
        fwd_jcc!(0x88, L_NEG); // js neg
        buf.emit_mov_ri64(Reg::R9, t_pos);
        cmp64!(Reg::Rdx, Reg::R9);
        fwd_jcc!(0x83, L_MAX); // jae max (≥ +2^31/2^63)
        l_neg = buf.pos();
        buf.emit_mov_ri64(Reg::R9, t_neg);
        cmp64!(Reg::Rdx, Reg::R9);
        fwd_jcc!(0x87, L_MIN); // ja min (< −2^31/2^63)
        // In-range negatives fall through to the conversion below.
    }

    // ── Conversion (reached only for in-range values) ──
    // Always the 64-bit form.  The 32-bit cvttss2si/cvttsd2si store the
    // integer indefinite value (80000000h) when the source overflows the
    // signed destination — which i32.trunc_sat_*_u hits for inputs in
    // [2^31, 2^32) that the classification above lets through.  The 64-bit
    // form is exact for every in-range input and already yields the
    // sign-/zero-extended i64 the interpreter pushes, so no extension is
    // needed after it.
    if is_f32 {
        buf.emit_u8(0x66); buf.emit_u8(0x0F); buf.emit_u8(0x6E); buf.emit_u8(0xC2); // movd xmm0, edx
        buf.emit_u8(0xF3); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0x2C); buf.emit_u8(0xC0); // cvttss2si rax, xmm0
    } else {
        buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0x6E); buf.emit_u8(0xC2); // movq xmm0, rdx
        buf.emit_u8(0xF2); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0x2C); buf.emit_u8(0xC0); // cvttsd2si rax, xmm0
    }
    if sub == 5 || sub == 7 {
        // u64: an input ≥ 2^63 overflows the signed 64-bit convert → the
        // integer indefinite value (negative) → take the bias-fixup path.
        buf.emit_test_rr(Reg::Rax);
        fwd_jcc!(0x88, L_FIX);
    }

    let l_done = buf.pos();
    buf.emit_push(Reg::Rax);
    // The conversion path falls through here — skip the constant blocks
    // (patched to l_end below).  Without this it would run into the ZERO
    // block and push a second time.
    buf.emit_u8(0xE9);
    ppos[pn] = buf.pos();
    buf.emit_u32(0);
    plab[pn] = L_END;
    pn += 1;
    macro_rules! jmp_done {
        () => {{
            let rel = (l_done as i64 - (buf.pos() as i64 + 5)) as i32;
            buf.emit_jmp_rel32(rel);
        }};
    }

    // ── Constant-result blocks ──
    l_zero = buf.pos();
    buf.emit_xor_rr(Reg::Rax, Reg::Rax); // NaN / negative → 0
    jmp_done!();

    l_max = buf.pos();
    if is_u {
        if res64 { buf.emit_mov_ri64(Reg::Rax, 0xFFFF_FFFF_FFFF_FFFFu64); } // u64::MAX
        else     { buf.emit_mov_ri32(Reg::Rax, 0xFFFF_FFFF); }              // u32::MAX
    } else {
        if res64 { buf.emit_mov_ri64(Reg::Rax, 0x7FFF_FFFF_FFFF_FFFFu64); } // i64::MAX
        else     { buf.emit_mov_ri32(Reg::Rax, 0x7FFF_FFFF); }              // i32::MAX
    }
    jmp_done!();

    if !is_u {
        l_min = buf.pos();
        if res64 {
            buf.emit_mov_ri64(Reg::Rax, 0x8000_0000_0000_0000u64); // i64::MIN
        } else {
            buf.emit_mov_ri32(Reg::Rdi, 0x8000_0000);       // i32::MIN bits
            buf.emit_movsxd_r64_r32(Reg::Rax, Reg::Rdi);    // sign-extend
        }
        jmp_done!();
    }

    if sub == 5 || sub == 7 {
        // u64 fixup: (a − 2^63) is exact for a ∈ [2^63, 2^64) in both
        // formats; convert it and re-set the top bit.
        l_fix = buf.pos();
        if is_f32 {
            buf.emit_mov_ri32(Reg::Rdi, 0x5F00_0000); // +2^63 as f32
            buf.emit_u8(0x66); buf.emit_u8(0x0F); buf.emit_u8(0x6E); buf.emit_u8(0xCF);       // movd xmm1, edi
            buf.emit_u8(0xF3); buf.emit_u8(0x0F); buf.emit_u8(0x5C); buf.emit_u8(0xC1);       // subss xmm0, xmm1
            buf.emit_u8(0xF3); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0x2C); buf.emit_u8(0xC0); // cvttss2si rax
        } else {
            buf.emit_mov_ri64(Reg::Rcx, 0x43E0_0000_0000_0000u64); // +2^63 as f64
            buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0x6E); buf.emit_u8(0xC9); // movq xmm1, rcx
            buf.emit_u8(0xF2); buf.emit_u8(0x0F); buf.emit_u8(0x5C); buf.emit_u8(0xC1);       // subsd xmm0, xmm1
            buf.emit_u8(0xF2); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0x2C); buf.emit_u8(0xC0); // cvttsd2si rax
        }
        buf.emit_mov_ri64(Reg::Rcx, 0x8000_0000_0000_0000u64);
        buf.emit_or_rr(Reg::Rax, Reg::Rcx);
        jmp_done!();
    }

    // ── Resolve forward jumps ──
    let l_end = buf.pos();
    for i in 0..pn {
        let target = match plab[i] {
            L_ZERO => l_zero,
            L_MAX  => l_max,
            L_NEG  => l_neg,
            L_MIN  => l_min,
            L_FIX  => l_fix,
            _      => l_end,
        };
        buf.patch_rel32(ppos[i], ppos[i] + 4, target);
    }
}

// ── Main compile function ─────────────────────────────────────────────────────

/// JIT-compile one WASM function body.
///
/// * `body`             — raw bytecode (local-declaration prefix already stripped).
/// * `n_params`         — parameter count (pre-filled in locals[0..n_params]).
/// * `n_declared_locals`— additional locals beyond params (zeroed in prologue).
/// * `result_count`     — 0 or 1 (multi-result → reject).
/// * `targets`          — call dispatch table, indexed by absolute function index.
/// * `import_count`     — split point between host imports and defined functions.
/// * `_mem_len`         — initial linear memory byte length (unused; host calls read JIT_MEM_LEN at runtime).
/// * `buf`              — destination code buffer.
///
/// Returns `true` on success, `false` on any unsupported opcode.
pub fn jit_compile_body(
    body:              &[u8],
    n_params:          usize,
    n_declared_locals: usize,
    result_count:      usize,
    targets:           &[CallTarget],
    _import_count:     usize,
    _mem_len:          usize,
    func_abs_idx:      usize,   // absolute index of the function being compiled
    type_param_counts:  &[usize],
    type_result_counts: &[usize],
    type_count:         usize,
    buf:               &mut CodeBuf,
) -> bool {
    if result_count > 1 { unsafe { JIT_REJECT_MULTIRET += 1; } return false; }

    // Callers (emit_jit_call / emit_call_indirect) allocate exactly
    // MAX_LOCALS*8 bytes for the locals area before invoking us.  Our prologue
    // zero-writes [r13 + i*8] for i in [n_params, n_params+n_declared_locals).
    // If that range exceeds MAX_LOCALS we'd write past the locals area into
    // the caller's stack — eventually corrupting saved-regs / return addresses
    // for ancestor frames and producing the classic "ret to 0" crash.
    if n_params + n_declared_locals > MAX_LOCALS {
        unsafe { JIT_REJECT_TOO_MANY_LOCALS += 1; }
        crate::println!(
            "[jit] fn abs={} REJECT too_many_locals: {}+{}>{}",
            func_abs_idx, n_params, n_declared_locals, MAX_LOCALS
        );
        return false;
    }

    // ── Prologue ─────────────────────────────────────────────────────────────
    buf.emit_prologue();
    buf.emit_mov_rr(Reg::R15, Reg::Rdi); // mem base
    buf.emit_mov_rr(Reg::R14, Reg::Rsi); // globals base
    buf.emit_mov_rr(Reg::R13, Reg::Rdx); // locals base (caller-provided)
    buf.emit_mov_rr(Reg::R12, Reg::Rsp); // WASM stack base (for unwind on return)

    // Reserve the control-frame RSP save area directly below R12.
    //
    // The JIT uses RSP as the WASM operand stack, so a `br`/`br_if`/`br_table`
    // out of a block/loop/if must restore RSP to that frame's entry depth —
    // otherwise every subsequent load reads the wrong slot.  Each control frame
    // records its entry RSP at [r12 - 8*(idx+1)] and branches restore it.
    //
    // Reserving here, before any WASM operand pushes, keeps the area clear of
    // operand-stack traffic.  R12 itself still names the WASM stack base, so
    // the return path's `mov rsp, r12` is unaffected.
    buf.emit_sub_rsp_i32((MAX_JIT_CTRL * 8) as u32);

    // Entry trace (opt-in via JIT_TRACE_FN).  RSP is 16-byte aligned here: the
    // prologue is 6 pushes (48) + `sub rsp, 8` = 56, turning the SysV entry
    // value of ≡8 (mod 16) into ≡0, and the control-frame reservation above
    // (`MAX_JIT_CTRL * 8` bytes, a multiple of 16) keeps it ≡0 — so the `call`
    // below is correctly aligned.
    if unsafe { JIT_TRACE_FN } == func_abs_idx as u32 {
        buf.emit_mov_ri64(Reg::Rdi, func_abs_idx as u64);
        buf.emit_mov_rr(Reg::Rsi, Reg::Rsp);
        // Params live in the caller-provided locals area, which R13 now names
        // (RDX was moved into it just above).  Printing them distinguishes a
        // miscompiled body from a caller that marshalled the wrong arguments —
        // the two look identical from the return value alone.
        buf.emit_load_mem(Reg::Rdx, Reg::R13, 0);
        buf.emit_load_mem(Reg::Rcx, Reg::R13, 8);
        buf.emit_mov_ri64(Reg::Rax, jit_trace_entry_addr());
        buf.emit_call_r(Reg::Rax);
    }

    // Zero declared locals (params already filled by caller).
    if n_declared_locals > 0 {
        buf.emit_xor_rr(Reg::Rax, Reg::Rax);
        for i in n_params..(n_params + n_declared_locals) {
            let off = (i * 8) as i32;
            buf.emit_store_mem(Reg::Rax, Reg::R13, off);
        }
    }

    // ── Control-flow stack ────────────────────────────────────────────────────
    let ctrl: &mut [JitCtrl; MAX_JIT_CTRL] =
        unsafe { &mut *core::ptr::addr_of_mut!(JIT_CTRL) };
    let mut ctrl_depth: usize = 0;

    macro_rules! ctrl_push {
        ($frame:expr) => {{
            if ctrl_depth >= MAX_JIT_CTRL {
                crate::println!(
                    "[jit] REJECT ctrl_depth={} >= {} (fn abs={})",
                    ctrl_depth, MAX_JIT_CTRL, func_abs_idx
                );
                return false;
            }
            // Record this frame's entry RSP so a branch to it can restore the
            // WASM operand stack.  Slot: [r12 - 8*(idx+1)].
            buf.emit_save_rsp_r12(-(((ctrl_depth as i32) + 1) * 8));
            ctrl[ctrl_depth] = $frame;
            ctrl_depth += 1;
        }};
    }

    // ── Helpers ───────────────────────────────────────────────────────────────

    // Emit an unconditional forward-jump placeholder; record patch site.
    // Returns the patch offset (first byte of the rel32 operand).
    macro_rules! emit_fwd_jmp {
        ($buf:expr) => {{
            $buf.emit_u8(0xE9); // JMP rel32
            let p = $buf.pos();
            $buf.emit_u32(0);   // placeholder
            p
        }};
    }

    // Emit a conditional forward-jump placeholder (jz = jcc(E)).
    macro_rules! emit_fwd_jz {
        ($buf:expr) => {{
            $buf.emit_u8(0x0F); $buf.emit_u8(0x84); // JZ rel32
            let p = $buf.pos();
            $buf.emit_u32(0);
            p
        }};
    }

    macro_rules! emit_early_return {
        ($buf:expr) => {{
            $buf.emit_mov_rr(Reg::Rsp, Reg::R12);
            $buf.emit_xor_rr(Reg::Rax, Reg::Rax); // Return 0
            emit_trace_ret($buf, func_abs_idx);
            $buf.emit_epilogue();
        }};
    }

    // After a call (JIT or host), check JIT_YIELDED; if set, propagate upward.
    macro_rules! emit_yield_check {
        ($buf:expr) => {{
            // movzx rax, byte [JIT_YIELDED]
            $buf.emit_mov_ri64(Reg::R11, jit_yielded_addr());
            // movzx rax, [r11]
            $buf.emit_u8(0x49); // REX.W + REX.B (r11 is r8-15)
            // actually: movzx eax, byte [r11]  = 0x41 0x0F 0xB6 0x03
            $buf.emit_u8(0x41); $buf.emit_u8(0x0F); $buf.emit_u8(0xB6); $buf.emit_u8(0x03);
            $buf.emit_test_rr(Reg::Rax);
            // jz .no_yield (short: 2 + body bytes; emit jnz to skip early-return)
            $buf.emit_u8(0x74); // JZ rel8 (skip early return if zero)
            let skip_pos = $buf.pos();
            $buf.emit_u8(0); // placeholder: bytes to skip
            let ret_start = $buf.pos();
            emit_early_return!($buf);
            let ret_end = $buf.pos();
            // patch the jz skip distance
            let dist = (ret_end - ret_start) as u8;
            $buf.patch_byte(skip_pos, dist);
        }};
    }

    // Decode memarg: skip align byte (ignored), read static offset; advance $ip.
    // Usage: read_memarg!(body, ip)
    macro_rules! read_memarg {
        ($body:expr, $ip:expr) => {{
            let Some((_, n1)) = read_u32_leb128(&$body[$ip..]) else { return false; };
            let Some((off, n2)) = read_u32_leb128(&$body[$ip + n1..]) else { return false; };
            $ip += n1 + n2;
            off
        }};
    }

    // ── Instruction loop ──────────────────────────────────────────────────────
    let mut ip = 0usize;

    while ip < body.len() {
        let op = body[ip];
        ip += 1;

        // Diagnostic: where compilation gave up.  `jit_compile_body` has many
        // silent `return false` paths; the caller prints these so a rejection
        // localises to an opcode instead of just "compile_failed".
        unsafe { JIT_LAST_OP = op as u32; JIT_LAST_IP = ip - 1; }

        match op {

            // ── Control flow ──────────────────────────────────────────────────

            opcode::OP_NOP => {}
            opcode::OP_UNREACHABLE => {
                // Trap, exactly as the interpreter does
                // (`return Err(InterpError::Unreachable)`).  This arm used to
                // emit a plain early return with 0, so execution continued past
                // the trap: a userland `panic()` — whose handler ends in
                // `unreachable` — returned from the handler instead of ending
                // the task, and the caller ran on in a corrupted state.  Call
                // the engine's trap stub instead; it never returns.
                //
                // E1 Sprint 1: this was the *only* trap converted.  Its three
                // siblings (zero divisor, out-of-bounds, uncompiled call slot)
                // kept the silent-`return 0` shape until this sprint; all four
                // now go through `emit_trap`.
                //
                // Parsing still continues past the opcode: code after
                // `unreachable` is dead, but pending jz/jmp placeholders from
                // enclosing if/block frames must still be patched at their
                // `OP_END`.
                emit_trap(buf, crate::wasm::engine::JIT_TRAP_UNREACHABLE, TrapDetail::Imm(0));
            }

            opcode::OP_BLOCK => {
                // Skip blocktype byte.
                if ip >= body.len() { return false; }
                ip += 1; // blocktype
                ctrl_push!(JitCtrl {
                    kind: JitBlockKind::Block,
                    loop_start: 0, else_patch: 0, has_else_patch: false,
                    patches: [0; MAX_PATCHES], patch_count: 0,
                });
            }

            opcode::OP_LOOP => {
                if ip >= body.len() { return false; }
                ip += 1; // blocktype
                let start = buf.pos(); // loop body starts here
                ctrl_push!(JitCtrl {
                    kind: JitBlockKind::Loop,
                    loop_start: start,
                    else_patch: 0, has_else_patch: false,
                    patches: [0; MAX_PATCHES], patch_count: 0,
                });
            }

            opcode::OP_IF => {
                if ip >= body.len() { return false; }
                ip += 1; // blocktype
                // Pop condition: test eax, eax; jz else_or_end
                // 32-bit `test` — the condition is a WASM i32, see `emit_test32`.
                buf.emit_pop(Reg::Rax);
                emit_test32(buf, Reg::Rax);
                let else_patch = emit_fwd_jz!(buf);
                ctrl_push!(JitCtrl {
                    kind: JitBlockKind::If,
                    loop_start: 0,
                    else_patch, has_else_patch: true,
                    patches: [0; MAX_PATCHES], patch_count: 0,
                });
            }

            opcode::OP_ELSE => {
                if ctrl_depth == 0 { return false; }
                // Emit unconditional jump past else body (forward patch).
                let jmp_patch = emit_fwd_jmp!(buf);
                // Patch the if's jz to here (start of else body).
                let here = buf.pos();
                let frame = &mut ctrl[ctrl_depth - 1];
                if frame.has_else_patch {
                    buf.patch_rel32(frame.else_patch, frame.else_patch + 4, here);
                    frame.has_else_patch = false;
                    // Reuse else_patch slot to hold the jmp-past-else patch.
                    frame.else_patch = jmp_patch;
                    frame.has_else_patch = true; // repurpose flag: now means "has jmp patch"
                }
            }

            opcode::OP_END => {
                if ctrl_depth == 0 {
                    // Function end: implicit return.
                    emit_fn_return(buf, result_count, func_abs_idx);
                    return true;
                }
                // End of block/loop/if.
                ctrl_depth -= 1;
                let frame = ctrl[ctrl_depth]; // copy
                let here = buf.pos();
                // Patch forward jumps to here.
                for pi in 0..frame.patch_count {
                    let pp = frame.patches[pi];
                    buf.patch_rel32(pp, pp + 4, here);
                }
                // For if/else: patch the pending else_patch too.
                if frame.has_else_patch {
                    buf.patch_rel32(frame.else_patch, frame.else_patch + 4, here);
                }
                // (Loop end: nothing to do — loop back-edges already emitted by br.)
            }

            opcode::OP_BR => {
                let Some((n, sz)) = read_u32_leb128(&body[ip..]) else { return false; };
                ip += sz;
                if !emit_br(buf, &mut *ctrl, ctrl_depth, n as usize) { return false; }
            }

            opcode::OP_BR_IF => {
                let Some((n, sz)) = read_u32_leb128(&body[ip..]) else { return false; };
                ip += sz;
                // Pop condition (a WASM i32) — 32-bit `test`, see `emit_test32`.
                buf.emit_pop(Reg::Rax);
                emit_test32(buf, Reg::Rax);
                if !emit_br_if(buf, &mut *ctrl, ctrl_depth, n as usize) { return false; }
            }

            opcode::OP_BR_TABLE => {
                let Some((count, sz)) = read_u32_leb128(&body[ip..]) else { return false; };
                ip += sz;
                // Collect all target labels (count entries + 1 default).
                let mut targets_arr = [0u32; MAX_BR_TABLE];
                let n_entries = count as usize + 1; // +1 for default
                if n_entries > MAX_BR_TABLE {
                    crate::println!(
                        "[jit] REJECT br_table entries={} > {} (fn abs={})",
                        n_entries, MAX_BR_TABLE, func_abs_idx
                    );
                    return false;
                }
                for i in 0..n_entries {
                    let Some((t, tsz)) = read_u32_leb128(&body[ip..]) else { return false; };
                    ip += tsz;
                    targets_arr[i] = t;
                }
                // Pop index; clamp to count.
                buf.emit_pop(Reg::Rax); // index
                // mov eax, eax — the index is an i32 and its slot may carry dirty
                // upper bits (i32 binops are 64-bit and do not wrap; consumers
                // mask, cf. the reinterprets below).  A dirty high half made the
                // 64-bit clamp below read an in-range index as out-of-range — e.g.
                // a `br_table` on (fnptr+1) with fnptr == -1 computed 0x1_0000_0000
                // instead of 0 and fell to the default arm, dispatching the -1
                // table index (DOOM's removed-thinker marker) as a call.
                buf.emit_u8(0x89); buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
                // cmp rax, count; cmovae rax, count
                buf.emit_cmp_ri32(Reg::Rax, count as i32);
                // jb .in_range; mov rax, count (default index)
                buf.emit_u8(0x72); // JB rel8
                let skip_pos = buf.pos(); buf.emit_u8(0); // skip mov
                let mov_start = buf.pos();
                buf.emit_mov_ri64(Reg::Rax, count as u64);
                let mov_end = buf.pos();
                buf.patch_byte(skip_pos, (mov_end - mov_start) as u8);

                // Emit a jmp for each entry.
                // For simplicity: emit a chain of compares (works, not optimal).
                // Save index in rcx.
                buf.emit_mov_rr(Reg::Rcx, Reg::Rax);
                for i in 0..n_entries {
                    let target_depth = targets_arr[i] as usize;
                    buf.emit_cmp_ri32(Reg::Rcx, i as i32);
                    // je .target_i
                    buf.emit_u8(0x0F); buf.emit_u8(0x84); // JE rel32
                    let patch_pos = buf.pos(); buf.emit_u32(0);
                    if !emit_br_to_frame_and_patch(buf, &mut *ctrl, ctrl_depth, target_depth, patch_pos) {
                        return false;
                    }
                }
                // (All paths branch; fall-through shouldn't happen in valid WASM.)
            }

            opcode::OP_RETURN => {
                emit_fn_return(buf, result_count, func_abs_idx);
                // Continue parsing — do NOT stop here.  Code after a mid-block
                // `return` is unreachable but we still need to process the
                // remaining opcodes (especially OP_END) so that pending jz/jmp
                // placeholders from surrounding if/block frames get patched to
                // the correct target address.  The emitted unreachable bytes are
                // harmless (the `ret` above prevents them from ever running).
            }

            // ── Calls ─────────────────────────────────────────────────────────

            opcode::OP_CALL => {
                let Some((callee, sz)) = read_u32_leb128(&body[ip..]) else { return false; };
                ip += sz;
                let callee = callee as usize;
                if callee >= targets.len() { return false; }
                let tgt = targets[callee];

                // Emit the call; the callee pointer is loaded from
                // JIT_FN_TABLE at runtime.
                if tgt.is_host {
                    emit_host_call(buf, callee, tgt.n_params, tgt.n_results, tgt.fn_ptr);
                    // Check for yield/trap after host call.
                    emit_host_call_check(buf, tgt.n_results);
                } else {
                    // Reject if callee has more params than our locals area holds.
                    // (emit_jit_call handles 0..=MAX_LOCALS params via stack copy.)
                    if tgt.n_params > MAX_LOCALS {
                        return false;
                    }
                    // emit_jit_call already pushes the result onto the WASM
                    // stack before returning.  The yield check clobbers RAX,
                    // but the result is safely on the stack at that point, so
                    // we must NOT push RAX again afterwards.
                    emit_jit_call(buf, callee, tgt.n_params, tgt.n_results);
                    // Check for yield propagation.
                    emit_yield_check!(buf);
                    // (result already on WASM stack from emit_jit_call — no extra push)
                }
            }

            // call_indirect: runtime table lookup via Rust trampoline.
            opcode::OP_CALL_INDIRECT => {
                let Some((type_idx, n1)) = read_u32_leb128(&body[ip..]) else { return false; };
                let Some((_, n2))       = read_u32_leb128(&body[ip + n1..]) else { return false; };
                ip += n1 + n2; // skip type_idx and table_idx
                let type_idx = type_idx as usize;
                let ci_params  = if type_idx < type_count { type_param_counts[type_idx]  } else { 0 };
                let ci_results = if type_idx < type_count { type_result_counts[type_idx] } else { 0 };
                if ci_params > MAX_LOCALS { return false; }
                emit_call_indirect(buf, ci_params, ci_results, type_idx);
                emit_yield_check!(buf);
            }

            // ── Select ────────────────────────────────────────────────────────

            opcode::OP_SELECT => {
                // pop cond; pop b; pop a; if cond != 0 → push a else push b
                buf.emit_pop(Reg::Rcx); // cond
                buf.emit_pop(Reg::Rdx); // b
                buf.emit_pop(Reg::Rax); // a
                // cond is a WASM i32 — 32-bit `test`, see `emit_test32`.
                emit_test32(buf, Reg::Rcx);
                // cmovz rax, rdx  (if cond==0, rax = b)
                // REX.W + 0F 44 /r  (CMOVZ r64, r/m64)
                buf.emit_rex_rr(Reg::Rax, Reg::Rdx);
                buf.emit_u8(0x0F); buf.emit_u8(0x44);
                buf.emit_modrm_rr(Reg::Rax, Reg::Rdx);
                buf.emit_push(Reg::Rax);
            }

            // ── Drop ──────────────────────────────────────────────────────────

            opcode::OP_DROP => {
                buf.emit_add_rsp_i8(8);
            }

            // ── Local get / set / tee ─────────────────────────────────────────

            opcode::OP_LOCAL_GET => {
                let Some((idx, sz)) = read_u32_leb128(&body[ip..]) else { return false; };
                ip += sz;
                let off = (idx as usize * 8) as i32;
                buf.emit_load_mem(Reg::Rax, Reg::R13, off);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_LOCAL_SET => {
                let Some((idx, sz)) = read_u32_leb128(&body[ip..]) else { return false; };
                ip += sz;
                let off = (idx as usize * 8) as i32;
                buf.emit_pop(Reg::Rax);
                buf.emit_store_mem(Reg::Rax, Reg::R13, off);
            }

            opcode::OP_LOCAL_TEE => {
                let Some((idx, sz)) = read_u32_leb128(&body[ip..]) else { return false; };
                ip += sz;
                let off = (idx as usize * 8) as i32;
                buf.emit_pop(Reg::Rax);
                buf.emit_push(Reg::Rax);
                buf.emit_store_mem(Reg::Rax, Reg::R13, off);
            }

            // ── Global get / set ──────────────────────────────────────────────

            opcode::OP_GLOBAL_GET => {
                let Some((idx, sz)) = read_u32_leb128(&body[ip..]) else { return false; };
                ip += sz;
                let off = (idx as usize * 8) as i32;
                buf.emit_load_mem(Reg::Rax, Reg::R14, off);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_GLOBAL_SET => {
                let Some((idx, sz)) = read_u32_leb128(&body[ip..]) else { return false; };
                ip += sz;
                let off = (idx as usize * 8) as i32;
                buf.emit_pop(Reg::Rax);
                buf.emit_store_mem(Reg::Rax, Reg::R14, off);
            }

            // ── Constants ─────────────────────────────────────────────────────

            opcode::OP_I32_CONST => {
                let Some((val, sz)) = read_i32_leb128(&body[ip..]) else { return false; };
                ip += sz;
                buf.emit_mov_ri64(Reg::Rax, val as i64 as u64);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_I64_CONST => {
                let Some((val, sz)) = read_i64_leb128(&body[ip..]) else { return false; };
                ip += sz;
                buf.emit_mov_ri64(Reg::Rax, val as u64);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F32_CONST => {
                // 4 raw bytes (IEEE 754 single), zero-extended to i64
                if ip + 4 > body.len() { return false; }
                let bits = u32::from_le_bytes([body[ip], body[ip+1], body[ip+2], body[ip+3]]);
                ip += 4;
                buf.emit_mov_ri64(Reg::Rax, bits as u64);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F64_CONST => {
                // 8 raw bytes (IEEE 754 double), carried as i64 bit pattern
                if ip + 8 > body.len() { return false; }
                let bits = u64::from_le_bytes([
                    body[ip],   body[ip+1], body[ip+2], body[ip+3],
                    body[ip+4], body[ip+5], body[ip+6], body[ip+7],
                ]);
                ip += 8;
                buf.emit_mov_ri64(Reg::Rax, bits);
                buf.emit_push(Reg::Rax);
            }

            // ── i32 comparisons ───────────────────────────────────────────────
            // Pattern: pop rcx (rhs), pop rax (lhs), cmp rax,rcx, setcc al, movzx rax,al, push rax

            opcode::OP_I32_EQZ => {
                // 32-bit `test eax, eax`, not the 64-bit form — see `emit_test32`
                // and `emit_icmp32`.
                buf.emit_pop(Reg::Rax);
                emit_test32(buf, Reg::Rax);
                emit_setcc_push(buf, Cond::E);
            }
            // All i32 comparisons go through `emit_icmp32` (32-bit `cmp`), not
            // the 64-bit `emit_icmp` used for i64 — see its doc comment.  The
            // unsigned codes happen to agree under zero-extension, but the
            // signed ones are outright wrong without it.
            opcode::OP_I32_EQ => { emit_icmp32(buf, Cond::E);  }
            opcode::OP_I32_NE => { emit_icmp32(buf, Cond::NE); }
            opcode::OP_I32_LT_S => { emit_icmp32(buf, Cond::L);  }
            opcode::OP_I32_LT_U => { emit_icmp32(buf, Cond::B);  }
            opcode::OP_I32_GT_S => { emit_icmp32(buf, Cond::G);  }
            opcode::OP_I32_GT_U => { emit_icmp32(buf, Cond::A);  }
            opcode::OP_I32_LE_S => { emit_icmp32(buf, Cond::LE); }
            opcode::OP_I32_LE_U => { emit_icmp32(buf, Cond::BE); }
            opcode::OP_I32_GE_S => { emit_icmp32(buf, Cond::GE); }
            opcode::OP_I32_GE_U => { emit_icmp32(buf, Cond::AE); }

            // ── i64 comparisons ───────────────────────────────────────────────
            opcode::OP_I64_EQZ => {
                buf.emit_pop(Reg::Rax);
                buf.emit_test_rr(Reg::Rax);
                emit_setcc_push(buf, Cond::E);
            }
            opcode::OP_I64_EQ  => { emit_icmp(buf, Cond::E);  }
            opcode::OP_I64_NE  => { emit_icmp(buf, Cond::NE); }
            opcode::OP_I64_LT_S => { emit_icmp(buf, Cond::L);  }
            opcode::OP_I64_LT_U => { emit_icmp(buf, Cond::B);  }
            opcode::OP_I64_GT_S => { emit_icmp(buf, Cond::G);  }
            opcode::OP_I64_GT_U => { emit_icmp(buf, Cond::A);  }
            opcode::OP_I64_LE_S => { emit_icmp(buf, Cond::LE); }
            opcode::OP_I64_LE_U => { emit_icmp(buf, Cond::BE); }
            opcode::OP_I64_GE_S => { emit_icmp(buf, Cond::GE); }
            opcode::OP_I64_GE_U => { emit_icmp(buf, Cond::AE); }

            // ── i32 arithmetic ────────────────────────────────────────────────

            opcode::OP_I32_ADD => { emit_binop(buf, |b| { b.emit_add_rr(Reg::Rax, Reg::Rcx); }); }
            opcode::OP_I32_SUB => { emit_binop(buf, |b| { b.emit_sub_rr(Reg::Rax, Reg::Rcx); }); }
            opcode::OP_I32_MUL => { emit_binop(buf, |b| { b.emit_imul_rr(Reg::Rax, Reg::Rcx); }); }
            opcode::OP_I32_AND => { emit_binop(buf, |b| { b.emit_and_rr(Reg::Rax, Reg::Rcx); }); }
            opcode::OP_I32_OR  => { emit_binop(buf, |b| { b.emit_or_rr(Reg::Rax, Reg::Rcx); }); }
            opcode::OP_I32_XOR => { emit_binop(buf, |b| { b.emit_xor_rr(Reg::Rax, Reg::Rcx); }); }

            opcode::OP_I32_SHL => {
                buf.emit_pop(Reg::Rcx); // shift count
                buf.emit_pop(Reg::Rax);
                buf.emit_shl32_rcx(Reg::Rax);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I32_SHR_U => {
                buf.emit_pop(Reg::Rcx);
                buf.emit_pop(Reg::Rax);
                buf.emit_shr32_rcx(Reg::Rax);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I32_SHR_S => {
                buf.emit_pop(Reg::Rcx);
                buf.emit_pop(Reg::Rax);
                buf.emit_sar32_rcx(Reg::Rax);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_I32_ROTL => {
                buf.emit_pop(Reg::Rcx);
                buf.emit_pop(Reg::Rax);
                // rol eax, cl
                buf.emit_u8(0xD3); buf.emit_u8(0xC0 | Reg::Rax.enc()); // ROL r/m32, cl
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I32_ROTR => {
                buf.emit_pop(Reg::Rcx);
                buf.emit_pop(Reg::Rax);
                // ror eax, cl
                buf.emit_u8(0xD3); buf.emit_u8(0xC8 | Reg::Rax.enc()); // ROR r/m32, cl
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_I32_CLZ => {
                buf.emit_pop(Reg::Rax);
                // lzcnt eax, eax  (F3 0F BD /r)
                buf.emit_u8(0xF3); buf.emit_u8(0x0F); buf.emit_u8(0xBD);
                buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I32_CTZ => {
                buf.emit_pop(Reg::Rax);
                // tzcnt eax, eax  (F3 0F BC /r)
                buf.emit_u8(0xF3); buf.emit_u8(0x0F); buf.emit_u8(0xBC);
                buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I32_POPCNT => {
                // E1 finding #1: popcnt is SSE4.2; reject (not #UD) if absent.
                if !unsafe { crate::jit::CPU_SSE42 } {
                    return reject_no_cpu_feature("popcnt needs SSE4.2", op, func_abs_idx);
                }
                buf.emit_pop(Reg::Rax);
                // popcnt eax, eax  (F3 0F B8 /r)
                buf.emit_u8(0xF3); buf.emit_u8(0x0F); buf.emit_u8(0xB8);
                buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }

            // All four i32 divides share `emit_div_rem`: zero divisor traps,
            // and `i32::MIN / -1` is computed (wrapping) instead of raising #DE.
            opcode::OP_I32_DIV_S => {
                buf.emit_pop(Reg::Rcx);  // divisor
                buf.emit_pop(Reg::Rax);  // dividend
                emit_div_rem(buf, /*signed=*/true,  /*res64=*/false, /*want_rem=*/false);
            }
            opcode::OP_I32_DIV_U => {
                buf.emit_pop(Reg::Rcx);
                buf.emit_pop(Reg::Rax);
                emit_div_rem(buf, /*signed=*/false, /*res64=*/false, /*want_rem=*/false);
            }
            opcode::OP_I32_REM_S => {
                buf.emit_pop(Reg::Rcx);
                buf.emit_pop(Reg::Rax);
                emit_div_rem(buf, /*signed=*/true,  /*res64=*/false, /*want_rem=*/true);
            }
            opcode::OP_I32_REM_U => {
                buf.emit_pop(Reg::Rcx);
                buf.emit_pop(Reg::Rax);
                emit_div_rem(buf, /*signed=*/false, /*res64=*/false, /*want_rem=*/true);
            }

            // ── i64 arithmetic ────────────────────────────────────────────────

            opcode::OP_I64_ADD => { emit_binop(buf, |b| { b.emit_add_rr(Reg::Rax, Reg::Rcx); }); }
            opcode::OP_I64_SUB => { emit_binop(buf, |b| { b.emit_sub_rr(Reg::Rax, Reg::Rcx); }); }
            opcode::OP_I64_MUL => { emit_binop(buf, |b| { b.emit_imul_rr(Reg::Rax, Reg::Rcx); }); }
            opcode::OP_I64_AND => { emit_binop(buf, |b| { b.emit_and_rr(Reg::Rax, Reg::Rcx); }); }
            opcode::OP_I64_OR  => { emit_binop(buf, |b| { b.emit_or_rr(Reg::Rax, Reg::Rcx); }); }
            opcode::OP_I64_XOR => { emit_binop(buf, |b| { b.emit_xor_rr(Reg::Rax, Reg::Rcx); }); }
            opcode::OP_I64_SHL => {
                buf.emit_pop(Reg::Rcx); buf.emit_pop(Reg::Rax);
                buf.emit_shl_rcx(Reg::Rax); buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_SHR_U => {
                buf.emit_pop(Reg::Rcx); buf.emit_pop(Reg::Rax);
                buf.emit_shr_rcx(Reg::Rax); buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_SHR_S => {
                buf.emit_pop(Reg::Rcx); buf.emit_pop(Reg::Rax);
                buf.emit_sar_rcx(Reg::Rax); buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_ROTL => {
                buf.emit_pop(Reg::Rcx); buf.emit_pop(Reg::Rax);
                // rol rax, cl (REX.W + D3 /0)
                buf.emit_rex_w();
                buf.emit_u8(0xD3); buf.emit_u8(0xC0 | Reg::Rax.enc());
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_ROTR => {
                buf.emit_pop(Reg::Rcx); buf.emit_pop(Reg::Rax);
                buf.emit_rex_w();
                buf.emit_u8(0xD3); buf.emit_u8(0xC8 | Reg::Rax.enc());
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_CLZ => {
                buf.emit_pop(Reg::Rax);
                buf.emit_u8(0xF3); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0xBD);
                buf.emit_modrm_rr(Reg::Rax, Reg::Rax); // lzcnt rax, rax
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_CTZ => {
                buf.emit_pop(Reg::Rax);
                buf.emit_u8(0xF3); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0xBC);
                buf.emit_modrm_rr(Reg::Rax, Reg::Rax); // tzcnt rax, rax
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_POPCNT => {
                // E1 finding #1: popcnt is SSE4.2; reject (not #UD) if absent.
                if !unsafe { crate::jit::CPU_SSE42 } {
                    return reject_no_cpu_feature("popcnt needs SSE4.2", op, func_abs_idx);
                }
                buf.emit_pop(Reg::Rax);
                buf.emit_u8(0xF3); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0xB8);
                buf.emit_modrm_rr(Reg::Rax, Reg::Rax); // popcnt rax, rax
                buf.emit_push(Reg::Rax);
            }
            // All four i64 divides share `emit_div_rem`.  `i64::MIN / -1` used
            // to reach a bare `idiv rcx` and raise #DE — a guest crash, not a
            // trap — because the guard only tested for a zero divisor.
            opcode::OP_I64_DIV_S => {
                buf.emit_pop(Reg::Rcx); buf.emit_pop(Reg::Rax);
                emit_div_rem(buf, /*signed=*/true,  /*res64=*/true, /*want_rem=*/false);
            }
            opcode::OP_I64_DIV_U => {
                buf.emit_pop(Reg::Rcx); buf.emit_pop(Reg::Rax);
                emit_div_rem(buf, /*signed=*/false, /*res64=*/true, /*want_rem=*/false);
            }
            opcode::OP_I64_REM_S => {
                buf.emit_pop(Reg::Rcx); buf.emit_pop(Reg::Rax);
                emit_div_rem(buf, /*signed=*/true,  /*res64=*/true, /*want_rem=*/true);
            }
            opcode::OP_I64_REM_U => {
                buf.emit_pop(Reg::Rcx); buf.emit_pop(Reg::Rax);
                emit_div_rem(buf, /*signed=*/false, /*res64=*/true, /*want_rem=*/true);
            }

            // ── Type conversions ──────────────────────────────────────────────

            opcode::OP_I32_WRAP_I64 => {
                // mask to low 32 bits; keep as i64 on stack (sign-extended via movsxd)
                buf.emit_pop(Reg::Rax);
                // mov eax, eax (zero-extends, clears upper 32 bits)
                buf.emit_u8(0x89); buf.emit_modrm_rr(Reg::Rax, Reg::Rax); // MOV r32, r32
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_EXTEND_I32_S => {
                buf.emit_pop(Reg::Rax);
                buf.emit_movsxd_r64_r32(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_EXTEND_I32_U => {
                buf.emit_pop(Reg::Rax);
                // mov eax, eax — zero-extends to 64 bits
                buf.emit_u8(0x89); buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }

            // ── f32 / f64 comparisons (SSE / SSE2) ────────────────────────────
            // Both widths go through `emit_fcmp`, which carries the NaN rules in
            // one place — in particular that `ne(NaN, NaN)` is **1**, not 0.
            // The f64 arm used to mask `ne` with `setnp` like `eq`/`lt`/`le`,
            // which returned 0 for that case and diverged from the interpreter
            // (Rust's `!=` on floats, and the WASM spec, both say 1).

            opcode::OP_F32_EQ | opcode::OP_F32_NE
            | opcode::OP_F32_LT | opcode::OP_F32_GT
            | opcode::OP_F32_LE | opcode::OP_F32_GE => {
                emit_fcmp(buf, op, /*is64=*/ false);
            }
            opcode::OP_F64_EQ | opcode::OP_F64_NE
            | opcode::OP_F64_LT | opcode::OP_F64_GT
            | opcode::OP_F64_LE | opcode::OP_F64_GE => {
                emit_fcmp(buf, op, /*is64=*/ true);
            }

            // ── f32 unary ops ────────────────────────────────────────────────
            // Same shape as the f64 arms below, at single precision: abs/neg are
            // a sign-bit flip on bit **31** (not 63), rounding is SSE4.1
            // `roundss` (`66 0F 3A 0A` — note `0A`, not `roundsd`'s `0B`), and
            // sqrt is `sqrtss`.  Every move in and out is the 32-bit `movd`, so
            // the result lands zero-extended in RAX, which is the f32 slot
            // convention — no masking needed.

            opcode::OP_F32_ABS => {
                buf.emit_pop(Reg::Rax);
                // btr eax, 31 — clear the sign bit  (0F BA F0 1F)
                buf.emit_u8(0x0F); buf.emit_u8(0xBA);
                buf.emit_u8(0xF0); buf.emit_u8(31);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F32_NEG => {
                buf.emit_pop(Reg::Rax);
                // btc eax, 31 — flip the sign bit  (0F BA F8 1F)
                buf.emit_u8(0x0F); buf.emit_u8(0xBA);
                buf.emit_u8(0xF8); buf.emit_u8(31);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F32_SQRT => {
                buf.emit_pop(Reg::Rax);
                xmm_ld_f32_a(buf);                                  // movd xmm0, eax
                buf.emit_u8(0xF3); buf.emit_u8(0x0F); buf.emit_u8(0x51);
                buf.emit_u8(0xC0);                                  // sqrtss xmm0, xmm0
                xmm_st_f32_a(buf);                                  // movd eax, xmm0
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F32_CEIL | opcode::OP_F32_FLOOR
            | opcode::OP_F32_TRUNC | opcode::OP_F32_NEAREST => {
                // E1 finding #1: roundss is SSE4.1; reject (not #UD) if absent.
                if !unsafe { crate::jit::CPU_SSE41 } {
                    return reject_no_cpu_feature("roundss needs SSE4.1", op, func_abs_idx);
                }
                // roundss xmm0, xmm0, imm  (SSE4.1: 66 0F 3A 0A C0 imm)
                // imm: 0 = nearest (uses MXCSR, which is left at its reset
                // round-to-nearest-even), 1 = floor, 2 = ceil, 3 = trunc.
                let imm: u8 = match op {
                    opcode::OP_F32_NEAREST => 0,
                    opcode::OP_F32_FLOOR   => 1,
                    opcode::OP_F32_CEIL    => 2,
                    _                      => 3, // OP_F32_TRUNC
                };
                buf.emit_pop(Reg::Rax);
                xmm_ld_f32_a(buf);                                  // movd xmm0, eax
                buf.emit_u8(0x66); buf.emit_u8(0x0F); buf.emit_u8(0x3A);
                buf.emit_u8(0x0A); buf.emit_u8(0xC0); buf.emit_u8(imm);
                xmm_st_f32_a(buf);                                  // movd eax, xmm0
                buf.emit_push(Reg::Rax);
            }

            // ── f32 arithmetic (SSE, values carried as zero-extended bit patterns) ──

            opcode::OP_F32_ADD | opcode::OP_F32_SUB
            | opcode::OP_F32_MUL | opcode::OP_F32_DIV => {
                buf.emit_pop(Reg::Rcx);  // rhs
                buf.emit_pop(Reg::Rax);  // lhs
                xmm_ld_f32_a(buf);                                  // movd xmm0, eax
                xmm_ld_f32_c(buf);                                  // movd xmm1, ecx
                // scalar single op xmm0, xmm1  (F3 0F <op> C1)
                let sse_op: u8 = match op {
                    opcode::OP_F32_ADD => 0x58,
                    opcode::OP_F32_SUB => 0x5C,
                    opcode::OP_F32_MUL => 0x59,
                    _                  => 0x5E, // OP_F32_DIV
                };
                buf.emit_u8(0xF3); buf.emit_u8(0x0F); buf.emit_u8(sse_op);
                buf.emit_u8(0xC1);
                xmm_st_f32_a(buf);                                  // movd eax, xmm0
                buf.emit_push(Reg::Rax);
            }

            // ── f64 unary ops ────────────────────────────────────────────────
            // abs/neg: pure bit manipulation on the sign bit — no XMM needed.
            // ceil/floor/trunc/nearest: SSE4.1 roundsd (imm: ceil=2,floor=1,trunc=3,near=0).
            // sqrt: sqrtsd.

            opcode::OP_F64_ABS => {
                buf.emit_pop(Reg::Rax);
                // btr rax, 63 — clear sign bit  (48 0F BA F0 3F)
                buf.emit_rex_w(); buf.emit_u8(0x0F); buf.emit_u8(0xBA);
                buf.emit_u8(0xF0); buf.emit_u8(63);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F64_NEG => {
                buf.emit_pop(Reg::Rax);
                // btc rax, 63 — flip sign bit  (48 0F BA F8 3F)
                buf.emit_rex_w(); buf.emit_u8(0x0F); buf.emit_u8(0xBA);
                buf.emit_u8(0xF8); buf.emit_u8(63);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F64_SQRT => {
                buf.emit_pop(Reg::Rax);
                // movq xmm0, rax
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x6E); buf.emit_u8(0xC0);
                // sqrtsd xmm0, xmm0  (F2 0F 51 C0)
                buf.emit_u8(0xF2); buf.emit_u8(0x0F); buf.emit_u8(0x51);
                buf.emit_u8(0xC0);
                // movq rax, xmm0
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x7E); buf.emit_u8(0xC0);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F64_CEIL | opcode::OP_F64_FLOOR
            | opcode::OP_F64_TRUNC | opcode::OP_F64_NEAREST => {
                // E1 finding #1: roundsd is SSE4.1; reject (not #UD) if absent.
                if !unsafe { crate::jit::CPU_SSE41 } {
                    return reject_no_cpu_feature("roundsd needs SSE4.1", op, func_abs_idx);
                }
                // roundsd xmm0, xmm0, imm  (SSE4.1: 66 0F 3A 0B C0 imm)
                let imm: u8 = match op {
                    opcode::OP_F64_NEAREST => 0,
                    opcode::OP_F64_FLOOR   => 1,
                    opcode::OP_F64_CEIL    => 2,
                    _                      => 3, // OP_F64_TRUNC
                };
                buf.emit_pop(Reg::Rax);
                // movq xmm0, rax
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x6E); buf.emit_u8(0xC0);
                // roundsd xmm0, xmm0, imm
                buf.emit_u8(0x66); buf.emit_u8(0x0F); buf.emit_u8(0x3A);
                buf.emit_u8(0x0B); buf.emit_u8(0xC0); buf.emit_u8(imm);
                // movq rax, xmm0
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x7E); buf.emit_u8(0xC0);
                buf.emit_push(Reg::Rax);
            }

            // ── f64 arithmetic (SSE2, values carried as i64 bit patterns) ────

            opcode::OP_F64_ADD | opcode::OP_F64_SUB
            | opcode::OP_F64_MUL | opcode::OP_F64_DIV => {
                buf.emit_pop(Reg::Rcx);  // rhs
                buf.emit_pop(Reg::Rax);  // lhs
                // movq xmm0, rax  (66 REX.W 0F 6E /r)
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x6E); buf.emit_u8(0xC0);
                // movq xmm1, rcx
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x6E); buf.emit_u8(0xC9);
                // scalar double op xmm0, xmm1  (F2 0F <op> C1)
                let sse_op: u8 = match op {
                    opcode::OP_F64_ADD => 0x58,
                    opcode::OP_F64_SUB => 0x5C,
                    opcode::OP_F64_MUL => 0x59,
                    _                  => 0x5E, // OP_F64_DIV
                };
                buf.emit_u8(0xF2); buf.emit_u8(0x0F); buf.emit_u8(sse_op);
                buf.emit_u8(0xC1);
                // movq rax, xmm0
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x7E); buf.emit_u8(0xC0);
                buf.emit_push(Reg::Rax);
            }

            // ── copysign (f32 and f64) ───────────────────────────────────────
            // `copysign(a, b)` is the magnitude of `a` with the sign of `b` —
            // a pure sign-bit move, so it is done with integer masks rather
            // than SSE.  That also makes it exact for NaN, ±0 and ±inf, which
            // is what the interpreter's `libm::copysignf`/`copysign` do.
            //
            // `f32.min`/`f32.max` (0x96/0x97) and `f64.min`/`f64.max`
            // (0xA4/0xA5) are deliberately **not** here — their NaN semantics
            // are where the WASM spec, Intel's `minss`/`maxss` and C99
            // `fminf`/`fmaxf` can disagree, so they fall through to the reject
            // arm and trap loudly.  See `wasm/opcode.rs` for the full note.

            opcode::OP_F32_COPYSIGN => {
                buf.emit_pop(Reg::Rcx);  // b — sign source
                buf.emit_pop(Reg::Rax);  // a — magnitude source
                // and eax, 0x7FFFFFFF   (25 FF FF FF 7F) — drop a's sign
                buf.emit_u8(0x25); buf.emit_u32(0x7FFF_FFFF);
                // and ecx, 0x80000000   (81 E1 00 00 00 80) — keep only b's sign
                buf.emit_u8(0x81); buf.emit_u8(0xE1); buf.emit_u32(0x8000_0000);
                // or eax, ecx           (09 C8)
                buf.emit_u8(0x09); buf.emit_u8(0xC8);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F64_COPYSIGN => {
                buf.emit_pop(Reg::Rcx);  // b
                buf.emit_pop(Reg::Rax);  // a
                // The 64-bit masks do not fit in a sign-extended imm32, so they
                // go through RDI.  RDI is free scratch mid-body: it only holds
                // the memory base at function entry, and `emit_trunc_sat`
                // already clobbers EDI the same way.
                // movabs rdi, 0x8000000000000000   (48 BF imm64)
                buf.emit_rex_w(); buf.emit_u8(0xBF); buf.emit_u64(0x8000_0000_0000_0000);
                // and rcx, rdi                        (48 21 F9)
                buf.emit_rex_w(); buf.emit_u8(0x21); buf.emit_u8(0xF9);
                // movabs rdi, 0x7FFFFFFFFFFFFFFF
                buf.emit_rex_w(); buf.emit_u8(0xBF); buf.emit_u64(0x7FFF_FFFF_FFFF_FFFF);
                // and rax, rdi                        (48 21 F8)
                buf.emit_rex_w(); buf.emit_u8(0x21); buf.emit_u8(0xF8);
                // or rax, rcx                         (48 09 C8)
                buf.emit_rex_w(); buf.emit_u8(0x09); buf.emit_u8(0xC8);
                buf.emit_push(Reg::Rax);
            }

            // ── Float truncation conversions (float → int) ───────────────────
            // i32.trunc_f64_s (0xAA): cvttsd2si eax, xmm0  (F2 0F 2C C0)
            // i32.trunc_f64_u (0xAB): two-step via 64-bit cvttsd2si
            // i32.trunc_f32_s (0xA8): cvttss2si eax, xmm0  (F3 0F 2C C0)
            // i32.trunc_f32_u (0xA9): same two-step

            opcode::OP_I32_TRUNC_F64_S => {
                buf.emit_pop(Reg::Rax);
                // movq xmm0, rax
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x6E); buf.emit_u8(0xC0);
                // cvttsd2si eax, xmm0  (32-bit result, zero-extends to rax)
                buf.emit_u8(0xF2); buf.emit_u8(0x0F); buf.emit_u8(0x2C);
                buf.emit_u8(0xC0);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_I32_TRUNC_F64_U => {
                buf.emit_pop(Reg::Rax);
                // movq xmm0, rax
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x6E); buf.emit_u8(0xC0);
                // cvttsd2si rax, xmm0  (64-bit, then mask to u32)
                buf.emit_u8(0xF2); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x2C); buf.emit_u8(0xC0);
                // mov eax, eax  (zero-extend to u32 range)
                buf.emit_u8(0x89); buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_I32_TRUNC_F32_S => {
                buf.emit_pop(Reg::Rax);
                // movd xmm0, eax  (32-bit movd: 66 0F 6E C0, no REX.W)
                buf.emit_u8(0x66); buf.emit_u8(0x0F); buf.emit_u8(0x6E);
                buf.emit_u8(0xC0);
                // cvttss2si eax, xmm0  (F3 0F 2C C0)
                buf.emit_u8(0xF3); buf.emit_u8(0x0F); buf.emit_u8(0x2C);
                buf.emit_u8(0xC0);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_I32_TRUNC_F32_U => {
                buf.emit_pop(Reg::Rax);
                // movd xmm0, eax
                buf.emit_u8(0x66); buf.emit_u8(0x0F); buf.emit_u8(0x6E);
                buf.emit_u8(0xC0);
                // cvttss2si rax, xmm0  (F3 REX.W 0F 2C C0 — 64-bit result)
                buf.emit_u8(0xF3); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x2C); buf.emit_u8(0xC0);
                buf.emit_u8(0x89); buf.emit_modrm_rr(Reg::Rax, Reg::Rax); // zero-extend
                buf.emit_push(Reg::Rax);
            }

            // ── Float conversions (SSE2) ──────────────────────────────────────

            opcode::OP_F64_CONVERT_I32_S => {
                // f64.convert_i32_s: signed i32 → f64 bits
                buf.emit_pop(Reg::Rax);
                // cvtsi2sd xmm0, eax  (F2 0F 2A C0)
                buf.emit_u8(0xF2); buf.emit_u8(0x0F); buf.emit_u8(0x2A);
                buf.emit_u8(0xC0); // ModRM: xmm0, eax
                // movq rax, xmm0  (66 48 0F 7E C0)
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x7E); buf.emit_u8(0xC0);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_F64_CONVERT_I32_U => {
                // f64.convert_i32_u: unsigned i32 → f64 bits
                buf.emit_pop(Reg::Rax);
                // mov eax, eax — zero-extend to u64 so cvtsi2sd treats it unsigned
                buf.emit_u8(0x89); buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
                // cvtsi2sd xmm0, rax  (F2 48 0F 2A C0) — 64-bit source, value fits in u32
                buf.emit_u8(0xF2); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0x2A);
                buf.emit_u8(0xC0);
                // movq rax, xmm0
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x7E); buf.emit_u8(0xC0);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_F64_CONVERT_I64_S => {
                // f64.convert_i64_s: signed i64 → f64 bits
                buf.emit_pop(Reg::Rax);
                // cvtsi2sd xmm0, rax  (F2 48 0F 2A C0)
                buf.emit_u8(0xF2); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0x2A);
                buf.emit_u8(0xC0);
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x7E); buf.emit_u8(0xC0);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_F64_CONVERT_I64_U => {
                // f64.convert_i64_u: unsigned i64 → f64 bits (two-step for values >= 2^63)
                buf.emit_pop(Reg::Rax);
                // test rax, rax; js .negative_path (bit 63 set means treat as unsigned large)
                buf.emit_u8(0x48); buf.emit_u8(0x85); buf.emit_u8(0xC0); // test rax, rax
                buf.emit_u8(0x78); // js rel8
                let patch = buf.pos(); buf.emit_u8(0);
                // fast path: fits in i64, direct convert
                buf.emit_u8(0xF2); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0x2A);
                buf.emit_u8(0xC0); // cvtsi2sd xmm0, rax
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x7E); buf.emit_u8(0xC0); // movq rax, xmm0
                buf.emit_u8(0xEB); // jmp rel8 to end
                let patch2 = buf.pos(); buf.emit_u8(0);
                let neg_start = buf.pos();
                buf.patch_byte(patch, (neg_start - patch - 1) as u8);
                // slow path: sar rax,1; mov rcx,rax; and rax,1; or rcx,rax; cvtsi2sd xmm0,rcx; addsd xmm0,xmm0
                buf.emit_u8(0x48); buf.emit_u8(0x89); buf.emit_u8(0xC1); // mov rcx, rax
                buf.emit_u8(0x48); buf.emit_u8(0xD1); buf.emit_u8(0xE8); // shr rax, 1
                buf.emit_u8(0x48); buf.emit_u8(0x83); buf.emit_u8(0xE1); buf.emit_u8(0x01); // and rcx,1
                buf.emit_u8(0x48); buf.emit_u8(0x09); buf.emit_u8(0xC8); // or rax, rcx
                buf.emit_u8(0xF2); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0x2A);
                buf.emit_u8(0xC0); // cvtsi2sd xmm0, rax
                buf.emit_u8(0xF2); buf.emit_u8(0x0F); buf.emit_u8(0x58); buf.emit_u8(0xC0); // addsd xmm0,xmm0
                buf.emit_u8(0x66); buf.emit_u8(0x48); buf.emit_u8(0x0F);
                buf.emit_u8(0x7E); buf.emit_u8(0xC0); // movq rax, xmm0
                let neg_end = buf.pos();
                buf.patch_byte(patch2, (neg_end - patch2 - 1) as u8);
                buf.emit_push(Reg::Rax);
            }

            // ── f32 conversions (SSE) ────────────────────────────────────────
            // Mirror the f64 arms above at single precision.  The two unsigned
            // forms need care: `cvtsi2ss` reads its source as *signed*, so an
            // unsigned i32 must first be zero-extended into RAX and converted
            // with the 64-bit form, and an unsigned i64 needs the same
            // halve-and-double trick the f64 arm uses for values ≥ 2^63.

            opcode::OP_F32_CONVERT_I32_S => {
                // f32.convert_i32_s: signed i32 → f32 bits
                buf.emit_pop(Reg::Rax);
                // cvtsi2ss xmm0, eax  (F3 0F 2A C0) — 32-bit signed source
                buf.emit_u8(0xF3); buf.emit_u8(0x0F); buf.emit_u8(0x2A); buf.emit_u8(0xC0);
                xmm_st_f32_a(buf);                    // movd eax, xmm0
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F32_CONVERT_I32_U => {
                // f32.convert_i32_u: unsigned i32 → f32 bits
                buf.emit_pop(Reg::Rax);
                // mov eax, eax — zero-extend the low 32 bits into RAX
                buf.emit_u8(0x89); buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
                // cvtsi2ss xmm0, rax  (F3 48 0F 2A C0) — 64-bit source, and the
                // value now fits in [0, 2^32), so signed 64-bit == unsigned
                buf.emit_u8(0xF3); buf.emit_rex_w(); buf.emit_u8(0x0F); buf.emit_u8(0x2A);
                buf.emit_u8(0xC0);
                xmm_st_f32_a(buf);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F32_CONVERT_I64_S => {
                // f32.convert_i64_s: signed i64 → f32 bits
                buf.emit_pop(Reg::Rax);
                // cvtsi2ss xmm0, rax  (F3 48 0F 2A C0)
                buf.emit_u8(0xF3); buf.emit_rex_w(); buf.emit_u8(0x0F); buf.emit_u8(0x2A);
                buf.emit_u8(0xC0);
                xmm_st_f32_a(buf);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F32_CONVERT_I64_U => {
                // f32.convert_i64_u: unsigned i64 → f32 bits (two-step ≥ 2^63)
                buf.emit_pop(Reg::Rax);
                // test rax, rax; js .slow  (bit 63 set ⇒ treat as unsigned large)
                buf.emit_u8(0x48); buf.emit_u8(0x85); buf.emit_u8(0xC0);
                buf.emit_u8(0x78);                    // js rel8
                let patch = buf.pos(); buf.emit_u8(0);
                // fast path: the value fits in i64, convert directly
                buf.emit_u8(0xF3); buf.emit_rex_w(); buf.emit_u8(0x0F); buf.emit_u8(0x2A);
                buf.emit_u8(0xC0);                    // cvtsi2ss xmm0, rax
                xmm_st_f32_a(buf);                    // movd eax, xmm0
                buf.emit_u8(0xEB);                    // jmp rel8 to .end
                let patch2 = buf.pos(); buf.emit_u8(0);
                let slow_start = buf.pos();
                buf.patch_byte(patch, (slow_start - patch - 1) as u8);
                // slow path: rax = (x >> 1) | (x & 1), then double the result,
                // which is exact for every u64.
                buf.emit_u8(0x48); buf.emit_u8(0x89); buf.emit_u8(0xC1); // mov rcx, rax
                buf.emit_u8(0x48); buf.emit_u8(0xD1); buf.emit_u8(0xE8); // shr rax, 1
                buf.emit_u8(0x48); buf.emit_u8(0x83); buf.emit_u8(0xE1); buf.emit_u8(0x01); // and rcx, 1
                buf.emit_u8(0x48); buf.emit_u8(0x09); buf.emit_u8(0xC8); // or rax, rcx
                buf.emit_u8(0xF3); buf.emit_rex_w(); buf.emit_u8(0x0F); buf.emit_u8(0x2A);
                buf.emit_u8(0xC0);                    // cvtsi2ss xmm0, rax
                buf.emit_u8(0xF3); buf.emit_u8(0x0F); buf.emit_u8(0x58); buf.emit_u8(0xC0); // addss xmm0, xmm0
                xmm_st_f32_a(buf);                    // movd eax, xmm0
                let end = buf.pos();
                buf.patch_byte(patch2, (end - patch2 - 1) as u8);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F32_DEMOTE_F64 => {
                // f32.demote_f64: f64 bits → f32 bits (rounds to nearest)
                buf.emit_pop(Reg::Rax);
                xmm_ld_f64_a(buf);                    // movq xmm0, rax
                buf.emit_u8(0xF2); buf.emit_u8(0x0F); buf.emit_u8(0x5A); buf.emit_u8(0xC0); // cvtsd2ss
                xmm_st_f32_a(buf);                    // movd eax, xmm0
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_F64_PROMOTE_F32 => {
                // f64.promote_f32: f32 bits → f64 bits (always exact)
                buf.emit_pop(Reg::Rax);
                xmm_ld_f32_a(buf);                    // movd xmm0, eax
                buf.emit_u8(0xF3); buf.emit_u8(0x0F); buf.emit_u8(0x5A); buf.emit_u8(0xC0); // cvtss2sd
                xmm_st_f64_a(buf);                    // movq rax, xmm0
                buf.emit_push(Reg::Rax);
            }

            // ── reinterpret ──────────────────────────────────────────────────
            // A reinterpret changes the *type* of a slot, not its bits, so the
            // stack shape is unchanged.  The two 64-bit forms are therefore
            // genuine no-ops (the interpreter's arms are `{}` for the same
            // reason).  The two 32-bit forms normalize the slot to the f32
            // convention — a zero-extended 32-bit pattern — which matters for
            // `f32.reinterpret_i32` because an i32 produced by `i32.const` is
            // sign-extended in its slot.

            opcode::OP_I32_REINTERPRET_F32 => {
                buf.emit_pop(Reg::Rax);
                // mov eax, eax — keep the low 32 bits, zero the upper half
                buf.emit_u8(0x89); buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_REINTERPRET_F64 => { /* no-op: bits already correct */ }
            opcode::OP_F32_REINTERPRET_I32 => {
                buf.emit_pop(Reg::Rax);
                // mov eax, eax — an i32 slot may be sign-extended; the f32 slot
                // convention is the low 32 bits zero-extended.
                buf.emit_u8(0x89); buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_F64_REINTERPRET_I64 => { /* no-op: bits already correct */ }

            // ── Sign-extension opcodes ────────────────────────────────────────

            opcode::OP_I32_EXTEND8_S => {
                buf.emit_pop(Reg::Rax);
                // movsx eax, al
                buf.emit_u8(0x0F); buf.emit_u8(0xBE); buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I32_EXTEND16_S => {
                buf.emit_pop(Reg::Rax);
                // movsx eax, ax
                buf.emit_u8(0x0F); buf.emit_u8(0xBF); buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_EXTEND8_S => {
                buf.emit_pop(Reg::Rax);
                buf.emit_movsx_r64_r8(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_EXTEND16_S => {
                buf.emit_pop(Reg::Rax);
                buf.emit_movsx_r64_r16(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_EXTEND32_S => {
                buf.emit_pop(Reg::Rax);
                buf.emit_movsxd_r64_r32(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }

            // ── Memory loads ──────────────────────────────────────────────

            // i32.load / f32.load — 4 bytes, zero-extends to i64
            opcode::OP_I32_LOAD | opcode::OP_F32_LOAD => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                
                emit_zext_addr_rax(buf);
                
                emit_mem_bounds_and_ea(buf, offset, 4);
                buf.emit_u8(0x8B); buf.emit_u8(0x00);
                buf.emit_push(Reg::Rax);
            }
            // i64.load / f64.load — 8 bytes
            opcode::OP_I64_LOAD | opcode::OP_F64_LOAD => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                
                emit_zext_addr_rax(buf);
                
                
                emit_mem_bounds_and_ea(buf, offset, 8);
                buf.emit_rex_w(); buf.emit_u8(0x8B); buf.emit_u8(0x00); // MOV RAX, [RAX]
                buf.emit_push(Reg::Rax);
            }
            // i32/i64.load8_u — 1 byte, zero-extend
            opcode::OP_I32_LOAD8_U | opcode::OP_I64_LOAD8_U => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                
                emit_zext_addr_rax(buf);
                
                
                emit_mem_bounds_and_ea(buf, offset, 1);
                buf.emit_u8(0x0F); buf.emit_u8(0xB6); buf.emit_u8(0x00); // MOVZX EAX, BYTE [RAX]
                buf.emit_push(Reg::Rax);
            }
            // i32.load8_s — 1 byte, sign-extend to 32 (zero-extends to 64)
            opcode::OP_I32_LOAD8_S => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                
                emit_zext_addr_rax(buf);
                
                
                emit_mem_bounds_and_ea(buf, offset, 1);
                buf.emit_u8(0x0F); buf.emit_u8(0xBE); buf.emit_u8(0x00); // MOVSX EAX, BYTE [RAX]
                buf.emit_push(Reg::Rax);
            }
            // i64.load8_s — 1 byte, sign-extend to 64
            opcode::OP_I64_LOAD8_S => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                
                emit_zext_addr_rax(buf);
                
                
                emit_mem_bounds_and_ea(buf, offset, 1);
                // REX.W 0F BE /r  (MOVSX r64, r/m8)
                buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0xBE); buf.emit_u8(0x00);
                buf.emit_push(Reg::Rax);
            }
            // i32/i64.load16_u — 2 bytes, zero-extend
            opcode::OP_I32_LOAD16_U | opcode::OP_I64_LOAD16_U => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                
                emit_zext_addr_rax(buf);
                
                
                emit_mem_bounds_and_ea(buf, offset, 2);
                buf.emit_u8(0x0F); buf.emit_u8(0xB7); buf.emit_u8(0x00); // MOVZX EAX, WORD [RAX]
                buf.emit_push(Reg::Rax);
            }
            // i32.load16_s — 2 bytes, sign-extend to 32
            opcode::OP_I32_LOAD16_S => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                
                emit_zext_addr_rax(buf);
                
                
                emit_mem_bounds_and_ea(buf, offset, 2);
                buf.emit_u8(0x0F); buf.emit_u8(0xBF); buf.emit_u8(0x00); // MOVSX EAX, WORD [RAX]
                buf.emit_push(Reg::Rax);
            }
            // i64.load16_s — 2 bytes, sign-extend to 64
            opcode::OP_I64_LOAD16_S => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                
                emit_zext_addr_rax(buf);
                
                
                emit_mem_bounds_and_ea(buf, offset, 2);
                buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0xBF); buf.emit_u8(0x00);
                buf.emit_push(Reg::Rax);
            }
            // i64.load32_u — 4 bytes, zero-extend to 64 (same encoding as i32.load)
            opcode::OP_I64_LOAD32_U => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                
                emit_zext_addr_rax(buf);
                
                
                emit_mem_bounds_and_ea(buf, offset, 4);
                buf.emit_u8(0x8B); buf.emit_u8(0x00); // MOV EAX, [RAX]
                buf.emit_push(Reg::Rax);
            }
            // i64.load32_s — 4 bytes, sign-extend to 64
            opcode::OP_I64_LOAD32_S => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                
                emit_zext_addr_rax(buf);
                
                emit_mem_bounds_and_ea(buf, offset, 4);
                buf.emit_u8(0x48); buf.emit_u8(0x63); buf.emit_u8(0x00); // MOVSXD RAX, [RAX]
                buf.emit_push(Reg::Rax);
            }

            // ── Memory stores ─────────────────────────────────────────────
            // Pop order: TOS = value (into RDX), next = addr (into RAX).
            // RDX is not clobbered by emit_mem_bounds_and_ea.

            // i32.store / i64.store32 / f32.store — 4-byte store
            opcode::OP_I32_STORE | opcode::OP_I64_STORE32 | opcode::OP_F32_STORE => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rdx); // value
                buf.emit_pop(Reg::Rax); // addr
                
                emit_zext_addr_rax(buf);
                
                emit_mem_bounds_and_ea(buf, offset, 4);
                buf.emit_u8(0x89); buf.emit_u8(0x10); // MOV DWORD [RAX], EDX
            }
            // i64.store / f64.store — 8-byte store
            opcode::OP_I64_STORE | opcode::OP_F64_STORE => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rdx);
                buf.emit_pop(Reg::Rax);
                
                emit_zext_addr_rax(buf);
                
                emit_mem_bounds_and_ea(buf, offset, 8);
                buf.emit_u8(0x48); buf.emit_u8(0x89); buf.emit_u8(0x10); // MOV QWORD [RAX], RDX
            }
            // i32.store8 / i64.store8 — 1-byte store
            opcode::OP_I32_STORE8 | opcode::OP_I64_STORE8 => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rdx);
                buf.emit_pop(Reg::Rax);
                
                emit_zext_addr_rax(buf);
                
                emit_mem_bounds_and_ea(buf, offset, 1);
                buf.emit_u8(0x88); buf.emit_u8(0x10); // MOV BYTE [RAX], DL
            }
            // i32.store16 / i64.store16 — 2-byte store
            opcode::OP_I32_STORE16 | opcode::OP_I64_STORE16 => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rdx);
                buf.emit_pop(Reg::Rax);
                
                emit_zext_addr_rax(buf);
                
                emit_mem_bounds_and_ea(buf, offset, 2);
                buf.emit_u8(0x66); buf.emit_u8(0x89); buf.emit_u8(0x10); // MOV WORD [RAX], DX
            }

            // ── memory.size / memory.grow ─────────────────────────────────

            opcode::OP_MEMORY_SIZE => {
                ip += 1; // skip reserved 0x00 byte
                buf.emit_load_abs64_via_r11(Reg::Rax, jit_current_pages_addr());
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_MEMORY_GROW => {
                ip += 1; // skip reserved 0x00 byte
                buf.emit_pop(Reg::Rdi);                  // delta pages
                buf.emit_mov_rr(Reg::Rsi, Reg::R15);     // mem ptr
                buf.emit_mov_rr(Reg::Rbx, Reg::Rsp);     // save WASM RSP
                buf.emit_and_rsp_align16();
                buf.emit_mov_ri64(Reg::Rax, jit_memory_grow_fn_addr());
                buf.emit_call_r(Reg::Rax);
                buf.emit_mov_rr(Reg::Rsp, Reg::Rbx);     // restore WASM RSP
                buf.emit_push(Reg::Rax);                  // result: old_pages or -1
            }

            // ── 0xFC — miscellaneous extended opcodes ─────────────────────
            opcode::OP_MISCELLANEOUS_0XFC => {
                let Some((sub, n)) = read_u32_leb128(&body[ip..]) else { return false; };
                ip += n;
                match sub {
                    // trunc_sat (0–7): float→int with saturation — emit_trunc_sat.
                    0..=7 => emit_trunc_sat(buf, sub),
                    // data.drop (9): skip data segment index LEB128
                    9 => {
                        let Some((_, n2)) = read_u32_leb128(&body[ip..]) else { return false; };
                        ip += n2;
                    }
                    // memory.copy (10): stack [dst, src, count] (TOS=count) → call trampoline
                    10 => {
                        if ip + 2 > body.len() { return false; }
                        ip += 2; // skip dst_mem=0x00, src_mem=0x00
                        // Pop: count→RDX, src→RSI, dst→RDI; RCX=R15 (mem_ptr)
                        buf.emit_pop(Reg::Rdx);
                        buf.emit_pop(Reg::Rsi);
                        buf.emit_pop(Reg::Rdi);
                        buf.emit_mov_rr(Reg::Rcx, Reg::R15);
                        buf.emit_mov_rr(Reg::Rbx, Reg::Rsp);
                        buf.emit_and_rsp_align16();
                        buf.emit_mov_ri64(Reg::Rax, jit_memory_copy_fn_addr());
                        buf.emit_call_r(Reg::Rax);
                        buf.emit_mov_rr(Reg::Rsp, Reg::Rbx);
                    }
                    // memory.fill (11): stack [dst, val, count] (TOS=count) → call trampoline
                    11 => {
                        if ip + 1 > body.len() { return false; }
                        ip += 1; // skip mem_idx=0x00
                        buf.emit_pop(Reg::Rdx);
                        buf.emit_pop(Reg::Rsi);
                        buf.emit_pop(Reg::Rdi);
                        buf.emit_mov_rr(Reg::Rcx, Reg::R15);
                        buf.emit_mov_rr(Reg::Rbx, Reg::Rsp);
                        buf.emit_and_rsp_align16();
                        buf.emit_mov_ri64(Reg::Rax, jit_memory_fill_fn_addr());
                        buf.emit_call_r(Reg::Rax);
                        buf.emit_mov_rr(Reg::Rsp, Reg::Rbx);
                    }
                    _ => {
                        unsafe { JIT_REJECT_OPS[opcode::OP_MISCELLANEOUS_0XFC as usize] += 1; }
                        return false;
                    }
                }
            }

            // Anything else — reject (interpreter fallback).
            _ => {
                unsafe { JIT_REJECT_OPS[op as usize] += 1; }
                return false;
            }
        }
    }

    // Fell off end of body without OP_END (shouldn't happen in valid WASM).
    emit_fn_return(buf, result_count, func_abs_idx);
    true
}

// ── Helper functions ──────────────────────────────────────────────────────────

/// Zero-extend RAX's low 32 bits into RAX — the WASM linear-memory address.
///
/// A WASM address is a `u32`, but the JIT's 8-byte slots are **not** canonical
/// for i32: `i32.add`/`sub`/`mul`/`and`/`or`/`xor` are plain 64-bit operations
/// (see `emit_binop`), so the high half of a slot is whatever the previous value
/// left there.  This mask is the only thing that normalizes it, which makes it
/// load-bearing rather than cosmetic — without it a dirty high half reaches the
/// bounds check as a huge unsigned address and traps.
///
/// **REX.W must not be used here.**  `48 81 E0 FF FF FF FF` is `and rax, imm32`,
/// and the imm32 `0xFFFFFFFF` is *sign-extended* to the 64-bit operand size, so
/// it computes `and rax, -1` — a no-op that leaves the high half untouched.
/// Dropping REX.W gives `and eax, 0xFFFFFFFF`: at 32-bit operand size there is
/// no upper half for the immediate to bleed into, and writing EAX zero-extends
/// RAX.  Both encodings were executed on the host against `0xFFFFFFFF005E1320`:
/// the REX.W form returned it unchanged, this one returned `0x005E1320`.
fn emit_zext_addr_rax(buf: &mut CodeBuf) {
    buf.emit_u8(0x81); // AND eax, imm32
    buf.emit_u8(0xE0); // ModRM: /4, rm=EAX
    buf.emit_u32(0xFFFF_FFFF);
}

/// Emit effective-address computation + bounds check for a memory access.
///
/// On entry : RAX = WASM base address, zero-extended to 64 bits by the caller.
/// On exit  : RAX = absolute host pointer (R15 + ea).
/// On fault : emits an early-return trap (function returns 0 immediately).
///
/// `offset`      — static WASM memarg immediate (added to base addr).
/// `access_size` — bytes accessed (1, 2, 4, or 8); must be ≤ 8.
fn emit_mem_bounds_and_ea(buf: &mut CodeBuf, offset: u32, access_size: u32) {
    // 1. Zero-extend to 64 bits (already done by caller now)
    // 2. Add static offset
    if offset != 0 {
        if offset <= 127 {
            buf.emit_rex_w(); 
            buf.emit_u8(0x83); 
            buf.emit_u8(0xC0); 
            buf.emit_u8(offset as u8);
        } else {
            buf.emit_rex_w(); 
            buf.emit_u8(0x05); 
            buf.emit_u32(offset);
        }
    }

    // 3. Bounds check: ensure RAX <= JIT_MEM_LEN - access_size
    buf.emit_load_abs64_via_r11(Reg::Rcx, jit_mem_len_addr());
    buf.emit_rex_w(); 
    buf.emit_u8(0x83); 
    buf.emit_u8(0xE9); 
    buf.emit_u8(access_size as u8); // SUB rcx, imm8

    // cmp rax, rcx
    buf.emit_cmp_rr(Reg::Rax, Reg::Rcx);
    // JBE rel32, not rel8: the trap block grew when it started calling the
    // engine's trap stub, and a rel8 displacement silently truncates past 127
    // bytes — which would turn this forward jump into a backward one and loop
    // forever on every out-of-bounds access instead of trapping.
    buf.emit_u8(0x0F); buf.emit_u8(0x86); // JBE rel32 (jump if in-bounds)
    let ok_skip = buf.emit_rel32_placeholder();

    // .trap: out of bounds.

    // Diagnostic: report the failing effective address and memory length.
    // RSP is the WASM operand stack here and is not guaranteed aligned, so
    // align before the call; the `mov rsp, r12` below restores it regardless.
    // R11 is clobbered, but the counter increment re-loads it immediately after.
    if JIT_OOB_TRACE {
        buf.emit_mov_rr(Reg::Rdi, Reg::Rax);                                  // ea
        buf.emit_load_abs64_via_r11(Reg::Rsi, jit_mem_len_addr());            // mem_len
        buf.emit_and_rsp_align16();
        buf.emit_mov_ri64(Reg::Rax, jit_oob_dbg_addr());
        buf.emit_call_r(Reg::Rax);
    }

    buf.emit_mov_ri64(Reg::R11, jit_oob_count_addr());
    buf.emit_u8(0x49); 
    buf.emit_u8(0x83); 
    buf.emit_u8(0x03); 
    buf.emit_u8(0x01); // ADD QWORD [R11], 1
    // Then trap.  This used to be `mov rsp, r12; xor rax, rax; ret` — a silent
    // 0, so a trapped load handed the caller a fabricated value and a trapped
    // store was dropped without a word.  E1 Sprint 1, item 1.2.
    //
    // RAX holds the failing effective address; `TrapDetail::Rax` tells
    // `emit_trap` to read it before overwriting RAX with the stub address.  An
    // out-of-bounds trap that does not say *where* is hard to act on.
    emit_trap(buf, crate::wasm::engine::JIT_TRAP_MEM_OOB, TrapDetail::Rax);
    
    let trap_end = buf.pos();
    buf.patch_rel32(ok_skip, ok_skip + 4, trap_end);

    // 4. Compute absolute pointer: rax += R15 (mem base).
    buf.emit_add_rr(Reg::Rax, Reg::R15);
}

/// Emit a call to `jit_trace_ret` for the function being traced, if it is the
/// one selected by `JIT_TRACE_FN`.
///
/// Call this **after** RSP has been unwound to R12: RSP is then 16-byte
/// aligned (see the prologue note), and the WASM operand stack is gone, so the
/// helper's own frame cannot collide with live operands.  RAX holds the return
/// value and must survive — it is parked in RBX, which the epilogue pops back,
/// so the caller's RBX is restored regardless.
fn emit_trace_ret(buf: &mut CodeBuf, func_abs_idx: usize) {
    if unsafe { JIT_TRACE_FN } != func_abs_idx as u32 {
        return;
    }
    buf.emit_mov_ri64(Reg::Rdi, func_abs_idx as u64);
    buf.emit_mov_rr(Reg::Rsi, Reg::Rsp);   // unwound WASM stack depth
    buf.emit_mov_rr(Reg::Rbx, Reg::Rax);   // park return value
    // Third SysV argument slot.  Without this the helper prints a stale RDX,
    // which made the trace report stack pointers as return values.
    buf.emit_mov_rr(Reg::Rdx, Reg::Rbx);
    buf.emit_mov_ri64(Reg::Rax, jit_trace_ret_addr());
    buf.emit_call_r(Reg::Rax);
    buf.emit_mov_rr(Reg::Rax, Reg::Rbx);   // restore return value
}

fn emit_fn_return(buf: &mut CodeBuf, result_count: usize, func_abs_idx: usize) {
    if result_count > 0 {
        buf.emit_pop(Reg::Rax);  // pop WASM TOS into return register
    } else {
        buf.emit_xor_rr(Reg::Rax, Reg::Rax); // EXPLICITLY RETURN 0
    }
    buf.emit_mov_rr(Reg::Rsp, Reg::R12); // unwind WASM operand stack
    emit_trace_ret(buf, func_abs_idx);
    buf.emit_epilogue();
}

/// Emit `pop rcx; pop rax; cmp rax,rcx; setcc al; movzx rax,al; push rax`.
fn emit_icmp(buf: &mut CodeBuf, cond: Cond) {
    buf.emit_pop(Reg::Rcx); // rhs
    buf.emit_pop(Reg::Rax); // lhs
    buf.emit_cmp_rr(Reg::Rax, Reg::Rcx);
    emit_setcc_push(buf, cond);
}

/// i32 variant of [`emit_icmp`]: identical, except the `cmp` uses 32-bit
/// operand size (no REX.W).
///
/// This is not a micro-optimisation — it is a correctness fix.  The JIT keeps
/// i32 values *zero-extended* into 64-bit registers; `OP_I32_LOAD8_S` states it
/// outright ("sign-extend to 32, zero-extends to 64"), so a `u8` field holding
/// `0x80` is materialised as `0x0000_0000_FFFF_FF80`.  Comparing that against 0
/// with a 64-bit *signed* `cmp` yields "greater than", but true i32 semantics
/// say `0xFFFF_FF80` is `-128`, i.e. less than zero.
///
/// Using 32-bit operands is correct regardless of how the upper half is
/// populated, because the comparison only ever reads the low 32 bits.
fn emit_icmp32(buf: &mut CodeBuf, cond: Cond) {
    buf.emit_pop(Reg::Rcx); // rhs
    buf.emit_pop(Reg::Rax); // lhs
    // `cmp eax, ecx` — 0x3B without REX.W selects the 32-bit operand size.
    // Rax/Rcx are encodings 0/1, so no REX byte is needed.
    buf.emit_u8(0x3B);
    buf.emit_modrm_rr(Reg::Rax, Reg::Rcx);
    emit_setcc_push(buf, cond);
}

/// `test <reg>, <reg>` with **32-bit** operand size (no REX.W).
///
/// Use wherever the value being tested is a WASM i32.  The JIT keeps i32 values
/// zero-extended into 64-bit registers, but i32 arithmetic does not normalise
/// them: `i32.add` is emitted as a 64-bit `add`, so `0x8000_0000 + 0x8000_0000`
/// leaves bit 32 set even though the WASM result wraps to 0.  A 64-bit
/// `test rax, rax` then reports "non-zero" for a value that is zero to WASM.
/// This is the same defect class as [`emit_icmp32`].
///
/// The remaining plain `test`s in this file stay 64-bit **on purpose**
/// (E1 item 1.9, verified site-by-site 2026-12-11): `OP_I64_EQZ`, the
/// zero-divisor and `-1` guards of [`emit_div_rem`] when `res64` is set,
/// and the null-slot function-pointer check in [`emit_jit_call`].  Their
/// operands are genuinely 64-bit — an i64 is zero iff all 64 bits are, and
/// every i64-producing op writes the whole slot, so those slots are
/// canonical; a function pointer is a 64-bit quantity.  A dirty high half
/// (the i32 hazard above) cannot arise for them.  Every i32 variant of the
/// same check goes through [`emit_test32`] or [`emit_icmp32`].
fn emit_test32(buf: &mut CodeBuf, reg: Reg) {
    // Rax/Rcx are encodings 0/1, so `0x85 /r` (TEST r/m32, r32) needs no REX.
    buf.emit_u8(0x85);
    buf.emit_modrm_rr(reg, reg);
}

/// Emit `setcc al; movzx rax, al; push rax` (assumes flags are already set).
fn emit_setcc_push(buf: &mut CodeBuf, cond: Cond) {
    // setcc al
    buf.emit_u8(0x0F);
    buf.emit_u8(0x90 | (cond as u8));
    buf.emit_u8(0xC0); // ModRM: mod=11 reg=0 rm=0 (al)
    // movzx eax, al
    buf.emit_u8(0x0F); buf.emit_u8(0xB6);
    buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
    buf.emit_push(Reg::Rax);
}

/// Emit `pop rcx (rhs); pop rax (lhs); <op rax, rcx>; push rax`.
fn emit_binop(buf: &mut CodeBuf, op: impl FnOnce(&mut CodeBuf)) {
    buf.emit_pop(Reg::Rcx);
    buf.emit_pop(Reg::Rax);
    op(buf);
    buf.emit_push(Reg::Rax);
}

// ── XMM scratch helpers ───────────────────────────────────────────────────────
//
// The WASM operand stack *is* the x86 stack and every slot is 8 bytes, so an
// `f32` lives in the low half of a slot zero-extended and an `f64` fills the
// whole slot.  XMM registers are therefore only a scratch space for the
// arithmetic — a value never needs to *live* in one.
//
// `Reg` has no XMM variants, so every instruction here is hand-encoded.  The
// byte sequences were checked against `as`/`objdump`, not written from memory;
// two of them are easy to get wrong and both have bitten:
//
//   * `roundss` is `66 0F 3A 0A` while `roundsd` is `66 0F 3A 0B` — the f32 and
//     f64 forms differ in a single nibble of the opcode.
//   * `movd xmm, r/m32` is `66 0F 6E` but the reverse `movd r/m32, xmm` is
//     `66 0F 7E`.  (The 64-bit forms are the same pair plus REX.W.)
//
// Writing to a 32-bit register (`movd eax, xmm0`) zero-extends into RAX, which
// is exactly the f32 slot convention, so no extra masking is needed anywhere.

/// `movd xmm0, eax` — f32 bits out of the low half of RAX.
#[inline]
fn xmm_ld_f32_a(buf: &mut CodeBuf) {
    buf.emit_u8(0x66); buf.emit_u8(0x0F); buf.emit_u8(0x6E); buf.emit_u8(0xC0);
}
/// `movd xmm1, ecx` — f32 bits out of the low half of RCX.
#[inline]
fn xmm_ld_f32_c(buf: &mut CodeBuf) {
    buf.emit_u8(0x66); buf.emit_u8(0x0F); buf.emit_u8(0x6E); buf.emit_u8(0xC9);
}
/// `movd eax, xmm0` — f32 bits back into RAX, zero-extended.
#[inline]
fn xmm_st_f32_a(buf: &mut CodeBuf) {
    buf.emit_u8(0x66); buf.emit_u8(0x0F); buf.emit_u8(0x7E); buf.emit_u8(0xC0);
}
/// `movq xmm0, rax` — f64 bits out of RAX.
#[inline]
fn xmm_ld_f64_a(buf: &mut CodeBuf) {
    buf.emit_u8(0x66); buf.emit_rex_w(); buf.emit_u8(0x0F); buf.emit_u8(0x6E); buf.emit_u8(0xC0);
}
/// `movq xmm1, rcx` — f64 bits out of RCX.
#[inline]
fn xmm_ld_f64_c(buf: &mut CodeBuf) {
    buf.emit_u8(0x66); buf.emit_rex_w(); buf.emit_u8(0x0F); buf.emit_u8(0x6E); buf.emit_u8(0xC9);
}
/// `movq rax, xmm0` — f64 bits back into RAX.
#[inline]
fn xmm_st_f64_a(buf: &mut CodeBuf) {
    buf.emit_u8(0x66); buf.emit_rex_w(); buf.emit_u8(0x0F); buf.emit_u8(0x7E); buf.emit_u8(0xC0);
}

/// Emit an IEEE float comparison: `pop rcx (rhs); pop rax (lhs)`, move both
/// into XMM, `ucomiss`/`ucomisd`, then reduce the flags to 0 or 1 in RAX.
///
/// WASM requires every float comparison to yield **0 when either operand is
/// NaN** — with exactly one exception.  `ne` is the logical negation of `eq`,
/// so `ne(NaN, NaN)` is **1**.  The flag encoding makes that asymmetry easy to
/// get backwards, which is why it is written down here once:
///
/// | case       | CF | ZF | PF |
/// |------------|----|----|----|
/// | `lhs > rhs`| 0  | 0  | 0  |
/// | `lhs = rhs`| 0  | 1  | 0  |
/// | `lhs < rhs`| 1  | 0  | 0  |
/// | unordered  | 1  | 1  | 1  |
///
/// `gt` and `ge` need no masking at all: unordered forces CF=1, which already
/// makes `seta`/`setae` yield 0.  `eq`, `lt` and `le` yield 1 when unordered,
/// so they are AND-ed with `setnp`.  `ne` yields **0** when unordered and must
/// be OR-ed with `setp` — the opposite of the other three.
///
/// This is shared by the f32 and f64 arms so the two cannot drift apart.
fn emit_fcmp(buf: &mut CodeBuf, op: u8, is64: bool) {
    buf.emit_pop(Reg::Rcx);  // rhs
    buf.emit_pop(Reg::Rax);  // lhs
    if is64 {
        xmm_ld_f64_a(buf);   // movq xmm0, rax
        xmm_ld_f64_c(buf);   // movq xmm1, rcx
        buf.emit_u8(0x66); buf.emit_u8(0x0F); buf.emit_u8(0x2E); buf.emit_u8(0xC1); // ucomisd
    } else {
        xmm_ld_f32_a(buf);   // movd xmm0, eax
        xmm_ld_f32_c(buf);   // movd xmm1, ecx
        buf.emit_u8(0x0F); buf.emit_u8(0x2E); buf.emit_u8(0xC1);                    // ucomiss
    }
    // set<cond> al
    let setcc_byte: u8 = match op {
        opcode::OP_F64_EQ | opcode::OP_F32_EQ => 0x94, // sete   (ZF=1)
        opcode::OP_F64_NE | opcode::OP_F32_NE => 0x95, // setne  (ZF=0)
        opcode::OP_F64_LT | opcode::OP_F32_LT => 0x92, // setb   (CF=1)
        opcode::OP_F64_GT | opcode::OP_F32_GT => 0x97, // seta   (CF=0 & ZF=0)
        opcode::OP_F64_LE | opcode::OP_F32_LE => 0x96, // setbe  (CF=1 | ZF=1)
        _                                     => 0x93, // setae  (CF=0) — GE
    };
    buf.emit_u8(0x0F); buf.emit_u8(setcc_byte); buf.emit_u8(0xC0);
    match op {
        opcode::OP_F64_EQ | opcode::OP_F32_EQ
        | opcode::OP_F64_LT | opcode::OP_F32_LT
        | opcode::OP_F64_LE | opcode::OP_F32_LE => {
            // Ordered comparisons must clear to 0 when unordered: AND setnp.
            buf.emit_u8(0x0F); buf.emit_u8(0x9B); buf.emit_u8(0xC1); // setnp cl
            buf.emit_u8(0x20); buf.emit_u8(0xC8);                    // and al, cl
        }
        opcode::OP_F64_NE | opcode::OP_F32_NE => {
            // `ne` is the inverse of `eq`, and unordered makes setne yield 0.
            // OR in setp so `ne(NaN, NaN)` is 1, per the spec.
            buf.emit_u8(0x0F); buf.emit_u8(0x9A); buf.emit_u8(0xC1); // setp cl
            buf.emit_u8(0x08); buf.emit_u8(0xC8);                    // or al, cl
        }
        _ => {} // gt / ge: NaN already forces CF=1, so the setcc is 0
    }
    // movzx eax, al — zero-extend the 0/1 result into RAX
    buf.emit_u8(0x0F); buf.emit_u8(0xB6); buf.emit_u8(0xC0);
    buf.emit_push(Reg::Rax);
}

/// Emit `br N` — unconditional branch to label depth N.
/// Returns false if the ctrl stack is too shallow.
fn emit_br(buf: &mut CodeBuf, ctrl: &mut [JitCtrl; MAX_JIT_CTRL], ctrl_depth: usize, n: usize) -> bool {
    if n >= ctrl_depth { return false; }
    let idx = ctrl_depth - 1 - n;
    let frame = &ctrl[idx];
    // Truncate the WASM operand stack to the target frame's entry depth before
    // transferring control.  Without this, values pushed inside the target
    // block leak past the branch and every later load reads the wrong slot.
    buf.emit_restore_rsp_r12(-(((idx as i32) + 1) * 8));
    match frame.kind {
        JitBlockKind::Loop => {
            // Backward jump — target is known.
            let target = frame.loop_start;
            let cur = buf.pos() + 5; // after jmp rel32
            let rel = (target as i64 - cur as i64) as i32;
            buf.emit_jmp_rel32(rel);
        }
        JitBlockKind::Block | JitBlockKind::If => {
            // Forward jump — patch later.
            buf.emit_u8(0xE9); // JMP rel32
            let pp = buf.pos();
            buf.emit_u32(0);
            if ctrl[idx].patch_count >= MAX_PATCHES {
                crate::println!(
                    "[jit] REJECT patch_count={} >= {} on a {:?} block",
                    ctrl[idx].patch_count, MAX_PATCHES, ctrl[idx].kind
                );
                return false;
            }
            ctrl[idx].patches[ctrl[idx].patch_count] = pp;
            ctrl[idx].patch_count += 1;
        }
    }
    true
}

/// Emit `br_if N` — conditional branch (RAX already tested by caller).
fn emit_br_if(buf: &mut CodeBuf, ctrl: &mut [JitCtrl; MAX_JIT_CTRL], ctrl_depth: usize, n: usize) -> bool {
    if n >= ctrl_depth { return false; }
    let idx = ctrl_depth - 1 - n;
    let frame = &ctrl[idx];
    // The caller has already `test`ed the condition into flags.  The operand
    // stack must only be truncated when the branch is actually taken, so the
    // restore is guarded by a `jz` past it — the fall-through path keeps its
    // current depth.
    buf.emit_u8(0x0F); buf.emit_u8(0x84); // JZ rel32 → .not_taken
    let not_taken_patch = buf.pos();
    buf.emit_u32(0);

    // Taken path: truncate the WASM operand stack to the target frame's entry
    // depth.  `mov` does not disturb flags, so the caller's test still holds.
    buf.emit_restore_rsp_r12(-(((idx as i32) + 1) * 8));

    match frame.kind {
        JitBlockKind::Loop => {
            let target = frame.loop_start;
            let cur = buf.pos() + 5; // after jmp rel32
            let rel = (target as i64 - cur as i64) as i32;
            buf.emit_jmp_rel32(rel);
        }
        JitBlockKind::Block | JitBlockKind::If => {
            buf.emit_u8(0xE9); // JMP rel32
            let pp = buf.pos();
            buf.emit_u32(0);
            if ctrl[idx].patch_count >= MAX_PATCHES {
                crate::println!(
                    "[jit] REJECT patch_count={} >= {} on a {:?} block",
                    ctrl[idx].patch_count, MAX_PATCHES, ctrl[idx].kind
                );
                return false;
            }
            ctrl[idx].patches[ctrl[idx].patch_count] = pp;
            ctrl[idx].patch_count += 1;
        }
    }

    // .not_taken:
    let here = buf.pos();
    buf.patch_rel32(not_taken_patch, not_taken_patch + 4, here);
    true
}

/// Emit a branch to frame at (ctrl_depth - 1 - target_depth), and immediately
/// patch the `jmp rel32` at `patch_pos` (from br_table).
fn emit_br_to_frame_and_patch(
    buf: &mut CodeBuf,
    ctrl: &mut [JitCtrl; MAX_JIT_CTRL],
    ctrl_depth: usize,
    target_depth: usize,
    patch_pos: usize,
) -> bool {
    if target_depth >= ctrl_depth { return false; }
    let idx = ctrl_depth - 1 - target_depth;
    let frame = &ctrl[idx];
    match frame.kind {
        JitBlockKind::Loop => {
            // Backward jump — the target is known now, so the caller's `je`
            // lands directly on the loop head and nothing else is emitted.
            // A mismatch simply falls through to the next br_table entry.
            let target = frame.loop_start;
            buf.patch_rel32(patch_pos, patch_pos + 4, target);
        }
        JitBlockKind::Block | JitBlockKind::If => {
            // Forward jump — the block's end is not known until its `end`
            // opcode is compiled, so this goes through the patch list.
            //
            // Layout for this entry:
            //
            //   je    → taken        (caller's je at patch_pos)
            //   jmp   → next         (skip the taken path on a mismatch)
            // taken:
            //   restore rsp          (truncate the WASM operand stack)
            //   jmp   → block end    (patched at the block's `end`)
            // next:
            //
            // The `jmp → next` is essential.  Without it a *non-matching*
            // entry falls through the taken path's `jmp` and transfers
            // control anyway, which makes every entry after the first
            // unreachable: the table then always dispatches to entry 0's
            // target.
            buf.emit_u8(0xE9); // JMP rel32 → next
            let skip_pp = buf.pos();
            buf.emit_u32(0);

            let taken = buf.pos();
            buf.patch_rel32(patch_pos, patch_pos + 4, taken);
            buf.emit_restore_rsp_r12(-(((idx as i32) + 1) * 8));
            buf.emit_u8(0xE9); // JMP rel32 → block end
            let pp = buf.pos();
            buf.emit_u32(0);
            if ctrl[idx].patch_count >= MAX_PATCHES {
                crate::println!(
                    "[jit] REJECT patch_count={} >= {} on a {:?} block",
                    ctrl[idx].patch_count, MAX_PATCHES, ctrl[idx].kind
                );
                return false;
            }
            ctrl[idx].patches[ctrl[idx].patch_count] = pp;
            ctrl[idx].patch_count += 1;

            let next = buf.pos();
            buf.patch_rel32(skip_pp, skip_pp + 4, next);
        }
    }
    true
}

/// Emit a JIT→host call via the jit_call_host trampoline.
///
/// Layout:
///  1. Pop n_params from WASM (x86) stack into JIT_HOST_VSTACK.
///  2. Set JIT_HOST_VSP = n_params.
///  3. Align RSP (and rsp, -16), call jit_call_host(fn_ptr, mem, mem_len).
///  4. Restore RSP.
///  Result in RAX.  Caller must check JIT_HOST_STATUS and JIT_YIELDED.
fn emit_host_call(
    buf: &mut CodeBuf,
    _callee_idx: usize,
    n_params: usize,
    _n_results: usize,
    host_fn_ptr: usize,
) {
    let vstack_addr = jit_host_vstack_addr();
    let vsp_addr    = jit_host_vsp_addr();

    // 1. Pop args from WASM stack into JIT_HOST_VSTACK (TOS → vstack[n-1]).
    //    WASM stack: [param0 (bottom) ... param_{n-1} (TOS=RSP)]
    //    Host expects: vstack[0]=param0 ... vstack[n-1]=param_{n-1}, vsp=n.
    //    So: pop TOS (param_{n-1}) → vstack[n-1], pop → vstack[n-2], ...
    for i in (0..n_params).rev() {
        let slot_addr = vstack_addr + (i as u64) * 8;
        buf.emit_pop(Reg::Rax);
        buf.emit_store_abs64_via_rax(slot_addr, Reg::Rax);
    }

    // 2. Set JIT_HOST_VSP = n_params.
    buf.emit_mov_ri64(Reg::Rax, n_params as u64);
    buf.emit_store_abs64_via_rax(vsp_addr, Reg::Rax);

    // 3. Save WASM RSP in RBX (callee-saved), align for ABI, call trampoline.
    buf.emit_mov_rr(Reg::Rbx, Reg::Rsp);
    buf.emit_and_rsp_align16();

    // mov rdi, host_fn_ptr (imm64)
    buf.emit_mov_ri64(Reg::Rdi, host_fn_ptr as u64);
    // mov rsi, r15 (mem ptr)
    buf.emit_mov_rr(Reg::Rsi, Reg::R15);
    // mov rdx, [JIT_MEM_LEN]  — read current (post-grow) size at runtime
    buf.emit_load_abs64_via_r11(Reg::Rdx, jit_mem_len_addr());

    // call jit_call_host
    buf.emit_mov_ri64(Reg::Rax, jit_call_host_addr());
    buf.emit_call_r(Reg::Rax);

    // 4. Restore WASM RSP.
    buf.emit_mov_rr(Reg::Rsp, Reg::Rbx);
    // RAX = result (0 if void or yielded/error).
}

/// After emit_host_call: check JIT_HOST_STATUS, handle yield/trap, push result.
fn emit_host_call_check(buf: &mut CodeBuf, n_results: usize) {
    let status_addr = jit_host_status_addr();
    let yielded_addr = jit_yielded_addr();

    // Load status into RCX.
    buf.emit_load_abs64_via_r11(Reg::Rcx, status_addr);
    // test ecx, ecx; jz .ok
    buf.emit_u8(0x85); buf.emit_modrm_rr(Reg::Rcx, Reg::Rcx); // TEST ecx, ecx
    buf.emit_u8(0x74); let ok_skip = buf.pos(); buf.emit_u8(0); // JZ rel8 → .ok

    // Error or yield path:
    // cmp ecx, 1; jne .trap
    buf.emit_u8(0x83); buf.emit_u8(0xF9); buf.emit_u8(0x01); // CMP ecx, 1
    buf.emit_u8(0x75); let trap_skip = buf.pos(); buf.emit_u8(0); // JNZ rel8 → .trap
    // Yield: set JIT_YIELDED = true, early return.
    buf.emit_mov_ri64(Reg::R11, yielded_addr);
    buf.emit_u8(0x41); buf.emit_u8(0xC6); buf.emit_u8(0x03); buf.emit_u8(0x01); // mov byte [r11], 1
    buf.emit_mov_rr(Reg::Rsp, Reg::R12);
    buf.emit_mov_ri32(Reg::Rax, 0);
    buf.emit_epilogue();
    // Trap path: set JIT_YIELDED = true so callers' emit_yield_check! propagates exit upward.
    let trap_start = buf.pos();
    buf.patch_byte(trap_skip, trap_start.saturating_sub(trap_skip + 1) as u8);
    buf.emit_mov_ri64(Reg::R11, yielded_addr);
    buf.emit_u8(0x41); buf.emit_u8(0xC6); buf.emit_u8(0x03); buf.emit_u8(0x01); // mov byte [r11], 1
    buf.emit_mov_rr(Reg::Rsp, Reg::R12);
    buf.emit_mov_ri32(Reg::Rax, 0);
    buf.emit_epilogue();

    // .ok path:
    let ok_start = buf.pos();
    buf.patch_byte(ok_skip, ok_start.saturating_sub(ok_skip + 1) as u8);
    if n_results > 0 {
        // Read result from JIT_HOST_VSTACK[JIT_HOST_VSP - 1] — already in RAX from trampoline.
        buf.emit_push(Reg::Rax);
    }
}

/// Emit a `call_indirect` dispatch.  All lookup logic lives in the Rust
/// trampoline `jit_call_indirect_dispatch`; emitted code just marshals
/// arguments into the SysV calling convention and invokes it.
///
/// Stack on entry: [..., param_0, ..., param_{n_params-1}, func_table_idx]
/// Stack on exit:  [...] or [..., result]
///
/// Caller is expected to emit `emit_yield_check!` after this returns so that
/// trap/yield states from the trampoline propagate up the JIT frame chain.
fn emit_call_indirect(buf: &mut CodeBuf, n_params: usize, n_results: usize, expected_type: usize) {
    let locals_size = ((MAX_LOCALS * 8) + 15) & !15;

    // 1. Pop func_table_idx into RAX (low 32 bits hold the wasm i32 index).
    buf.emit_pop(Reg::Rax);

    // 2. Save &param_{n-1} in R10 (caller-saved); we'll read params from above
    //    the new locals area using R10 as the source pointer.
    buf.emit_mov_rr(Reg::R10, Reg::Rsp);

    // 3. Allocate the locals area on the x86 stack.
    buf.emit_rex_w();
    buf.emit_u8(0x81); buf.emit_u8(0xEC);   // SUB rsp, imm32
    buf.emit_u32(locals_size as u32);

    // 4. Copy params [r10 + (n-1-i)*8] → locals[i]; zero remaining slots.
    buf.emit_xor_rr(Reg::Rcx, Reg::Rcx);    // RCX = 0 for zeroing
    for i in 0..MAX_LOCALS {
        let dst_off = (i * 8) as i32;
        if i < n_params {
            let src_off = ((n_params - 1 - i) * 8) as i32;
            buf.emit_load_mem(Reg::Rdx, Reg::R10, src_off);
            buf.emit_store_mem(Reg::Rdx, Reg::Rsp, dst_off);
        } else {
            buf.emit_store_mem(Reg::Rcx, Reg::Rsp, dst_off);
        }
    }

    // 5. Marshal args for jit_call_indirect_dispatch (SysV AMD64):
    //      rdi = table_idx      (currently in eax)
    //      rsi = expected_type  (immediate — the call site's WASM type index)
    //      rdx = n_results      (immediate)
    //      rcx = locals_ptr     (= rsp)
    //      r8  = mem_ptr        (= r15)
    //      r9  = globals_ptr    (= r14)
    //
    //      The trampoline derives n_params from expected_type via the published
    //      type tables, so arity is not passed separately.
    buf.emit_mov_rr(Reg::Rdi, Reg::Rax);
    buf.emit_mov_ri32(Reg::Rsi, expected_type as u32);
    buf.emit_mov_ri32(Reg::Rdx, n_results as u32);
    buf.emit_mov_rr(Reg::Rcx, Reg::Rsp);
    buf.emit_mov_rr(Reg::R8,  Reg::R15);
    buf.emit_mov_rr(Reg::R9,  Reg::R14);

    // 6. Save current RSP in RBX (callee-saved across the call), align to 16,
    //    invoke the trampoline, then restore RSP.
    buf.emit_mov_rr(Reg::Rbx, Reg::Rsp);
    buf.emit_and_rsp_align16();
    buf.emit_mov_ri64(Reg::Rax, jit_call_indirect_dispatch_addr());
    buf.emit_call_r(Reg::Rax);
    buf.emit_mov_rr(Reg::Rsp, Reg::Rbx);

    // 7. Free locals + params from the WASM stack with a constant offset.
    let to_free = (locals_size + n_params * 8) as u32;
    buf.emit_rex_w();
    buf.emit_u8(0x81); buf.emit_u8(0xC4);   // ADD rsp, imm32
    buf.emit_u32(to_free);

    // 8. Push result if any.  RAX holds the trampoline's return value.
    if n_results > 0 {
        buf.emit_push(Reg::Rax);
    }
}

/// Emit a JIT→JIT call to absolute function index `callee_idx`.
///
/// The callee's fn pointer is loaded at runtime from JIT_FN_TABLE[callee_idx]
/// so recursion works regardless of compilation order.  If the slot is 0 the
/// callee was rejected at compile time, and the call traps with
/// `InterpError::UncompiledFunction` naming the index — it does **not** return
/// 0.  (E1 Sprint 1, item 1.3; see also `jit_call_indirect_dispatch`, whose
/// empty-slot path used to set `JIT_YIELDED` and so loop forever.)
fn emit_jit_call(
    buf: &mut CodeBuf,
    callee_idx: usize,
    n_params: usize,
    n_results: usize,
) {
    // The WASM operand stack IS the x86 stack: params sit at the top, with
    // param[n_params-1] (TOS) at the lowest address and param[0] highest.
    // The callee wants locals laid out in parameter order at its RDX base.
    //
    // Strategy: sub RSP by a fixed MAX_LOCALS*8 locals area first, then copy
    // the params from their old stack position (now above RSP) into
    // locals[0..n_params], zeroing the remainder.  The callee only reads
    // locals[0..total_locals], so the fixed size is harmless.  Works for any
    // n_params up to MAX_LOCALS (callers pre-validate; see the OP_CALL arm
    // in jit_compile_body).
    //
    // After sub rsp, locals_size:
    //   [RSP + 0]                    = locals[0] (to be filled)
    //   [RSP + 8]                    = locals[1]
    //   ...
    //   [RSP + (n_params-1)*8]       = locals[n_params-1]
    //   ...
    //   [RSP + locals_size - 8]      = locals[MAX_LOCALS-1]
    //   [RSP + locals_size]          = param[n_params-1]  (WASM TOS before sub)
    //   [RSP + locals_size + 8]      = param[n_params-2]
    //   ...
    //   [RSP + locals_size + (n-1)*8] = param[0]
    //
    // So: locals[i] should = param[i].
    //     param[i] is at [RSP + locals_size + (n_params-1-i)*8]   (reversed on stack)
    //
    let locals_size = MAX_LOCALS * 8; // conservative; callee ignores extras
    // SUB rsp, imm32 (locals_size ≥ 128 requires the imm32 form):
    buf.emit_rex_w();
    buf.emit_u8(0x81); buf.emit_u8(0xEC); // SUB rsp, imm32
    buf.emit_u32(locals_size as u32);

    // Copy params from old WASM stack (now above RSP) into locals[0..n_params].
    // Zero declared locals (locals[n_params..MAX_LOCALS]).
    buf.emit_xor_rr(Reg::Rax, Reg::Rax);
    for i in 0..MAX_LOCALS {
        let dst_off = (i * 8) as i32;
        if i < n_params {
            // Read from WASM stack above (reversed order).
            let src_off = (locals_size + (n_params - 1 - i) * 8) as i32;
            buf.emit_load_mem(Reg::Rcx, Reg::Rsp, src_off);
            buf.emit_store_mem(Reg::Rcx, Reg::Rsp, dst_off);
        } else {
            // Zero this local.
            buf.emit_store_mem(Reg::Rax, Reg::Rsp, dst_off);
        }
    }

    // 2. Load callee fn ptr from JIT_FN_TABLE[callee_idx].
    let table_slot_addr = jit_fn_table_addr() + (callee_idx as u64) * 8;
    buf.emit_load_abs64_via_r11(Reg::Rax, table_slot_addr);

    // An empty slot means the callee was **rejected** at compile time.  Calling
    // straight through it returned 0, which is indistinguishable from a callee
    // that legitimately returns 0 — so trap instead, naming the function.
    // E1 Sprint 1, item 1.3: this is the hole that made gb-wasm diverge (four
    // rejected functions) and left DOOM at -O0 with 212 of 617 bogus results.
    buf.emit_test_rr(Reg::Rax);
    buf.emit_u8(0x0F); buf.emit_u8(0x84); // JZ rel32 → .uncompiled
    let skip_pp = buf.pos(); buf.emit_u32(0);

    // 3. Set up call args: RDI=mem, RSI=globals, RDX=&locals[0]=RSP.
    buf.emit_mov_rr(Reg::Rdi, Reg::R15);
    buf.emit_mov_rr(Reg::Rsi, Reg::R14);
    buf.emit_mov_rr(Reg::Rdx, Reg::Rsp);  // locals base = current RSP

    // 4. Call through the loaded pointer; the result comes back in RAX.
    buf.emit_call_r(Reg::Rax);
    // Result in RAX.
    buf.emit_u8(0xE9); // JMP rel32 → .done
    let done_jmp = buf.pos(); buf.emit_u32(0);

    // .uncompiled: table slot was empty.  Trap; the stub prints the index.
    let null_start = buf.pos();
    buf.patch_rel32(skip_pp, skip_pp + 4, null_start);
    emit_trap(buf, crate::wasm::engine::JIT_TRAP_UNCOMPILED,
              TrapDetail::Imm(callee_idx as u64));
    // .done:
    let done_start = buf.pos();
    buf.patch_rel32(done_jmp, done_jmp + 4, done_start);

    // 5. Free locals area + consume params from WASM stack.
    //    Total to add back: locals_size + n_params*8 (the params are still on WASM stack above).
    let total_to_free = (locals_size + n_params * 8) as u32;
    buf.emit_rex_w();
    buf.emit_u8(0x81); buf.emit_u8(0xC4); // ADD rsp, imm32
    buf.emit_u32(total_to_free);

    // 6. Push result if any (RAX from callee).
    if n_results > 0 {
        buf.emit_push(Reg::Rax);
    }
    // (Yield check is emitted by the caller right after emit_jit_call.)
}
