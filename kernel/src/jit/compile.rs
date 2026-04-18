// jit/compile.rs — Sprint 4 JIT compiler: control flow + calls + comparisons.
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
use crate::wasm::interp::{read_i32_leb128, read_i64_leb128, HostFn, InterpError, MAX_LOCALS, MAX_TABLE};
use crate::wasm::opcode;
use core::ptr::addr_of_mut;

// ── Sprint 4 runtime statics ──────────────────────────────────────────────────

/// Marshalling stack for JIT → host calls.  Args are popped from the WASM x86
/// stack into this buffer; the result (if any) is read from here after the call.
pub static mut JIT_HOST_VSTACK: [i64; 64] = [0i64; 64];
/// Virtual stack pointer into JIT_HOST_VSTACK.  Set to n_args before each host call.
pub static mut JIT_HOST_VSP: usize = 0;
/// Status set by jit_call_host: 0 = ok, 1 = yielded, 2 = error/trap.
pub static mut JIT_HOST_STATUS: i32 = 0;
/// Set to true when a host call returns Yielded; propagated up JIT call chain.
pub static mut JIT_YIELDED: bool = false;

/// Per-opcode rejection counts: incremented when jit_compile_body hits `_ => return false`.
/// Index = opcode byte value. Printed by compile_jit after compilation.
pub static mut JIT_REJECT_OPS: [u32; 256] = [0u32; 256];
/// Functions rejected because result_count > 1.
pub static mut JIT_REJECT_MULTIRET: u32 = 0;
/// Functions rejected because OP_CALL_INDIRECT was encountered.
pub static mut JIT_REJECT_CALL_INDIRECT: u32 = 0;
/// Functions rejected because a direct callee was not yet JIT-compiled.
pub static mut JIT_REJECT_FWD_CALL: u32 = 0;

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

/// Number of times a defined WASM function was dispatched via the interpreter instead of JIT.
pub static mut JIT_MISS_COUNT: u64 = 0;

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
    match host_fn(&mut JIT_HOST_VSTACK, &mut JIT_HOST_VSP, mem) {
        Ok(()) => {
            if JIT_HOST_VSP > 0 { JIT_HOST_VSTACK[JIT_HOST_VSP - 1] } else { 0 }
        }
        Err(InterpError::Yielded) => {
            JIT_YIELDED = true;
            JIT_HOST_STATUS = 1;
            0
        }
        Err(_) => {
            JIT_HOST_STATUS = 2;
            0
        }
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
        old as i64
    } else {
        -1
    }
}

/// Called from JIT code to implement `memory.copy`.
/// Stack order (TOS first): count, src, dst  → args: dst, src, count, mem_ptr.
#[no_mangle]
pub unsafe extern "C" fn jit_memory_copy(dst: u64, src: u64, count: u64, mem_ptr: *mut u8) {
    let n = count as usize;
    if n == 0 { return; }
    let d = dst as usize;
    let s = src as usize;
    if d.saturating_add(n) <= JIT_MEM_LEN && s.saturating_add(n) <= JIT_MEM_LEN {
        core::ptr::copy(mem_ptr.add(s), mem_ptr.add(d), n);
    }
}

/// Called from JIT code to implement `memory.fill`.
/// Stack order (TOS first): count, val, dst  → args: dst, val, count, mem_ptr.
#[no_mangle]
pub unsafe extern "C" fn jit_memory_fill(dst: u64, val: u64, count: u64, mem_ptr: *mut u8) {
    let n = count as usize;
    if n == 0 { return; }
    let d = dst as usize;
    if d.saturating_add(n) <= JIT_MEM_LEN {
        core::ptr::write_bytes(mem_ptr.add(d), val as u8, n);
    }
}

// ── Control-flow compilation structures ──────────────────────────────────────

const MAX_JIT_CTRL: usize = 64;
const MAX_PATCHES: usize  = 48; // forward-branch patch sites per block

#[derive(Clone, Copy, PartialEq)]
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
    pub may_yield: bool,
}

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
#[inline(always)]
fn jit_call_host_addr() -> u64 {
    jit_call_host as usize as u64
}
#[inline(always)]
fn jit_mem_len_addr() -> u64 {
    addr_of_mut!(JIT_MEM_LEN) as u64
}
#[inline(always)]
fn jit_current_pages_addr() -> u64 {
    addr_of_mut!(JIT_CURRENT_PAGES) as u64
}
#[inline(always)]
fn jit_memory_grow_fn_addr() -> u64 {
    jit_memory_grow as usize as u64
}
#[inline(always)]
fn jit_wasm_table_addr() -> u64 {
    addr_of_mut!(JIT_WASM_TABLE) as u64
}
#[inline(always)]
fn jit_wasm_table_size_addr() -> u64 {
    addr_of_mut!(JIT_WASM_TABLE_SIZE) as u64
}
#[inline(always)]
fn jit_memory_copy_fn_addr() -> u64 {
    jit_memory_copy as usize as u64
}
#[inline(always)]
fn jit_memory_fill_fn_addr() -> u64 {
    jit_memory_fill as usize as u64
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

    // ── Prologue ─────────────────────────────────────────────────────────────
    buf.emit_prologue();
    buf.emit_mov_rr(Reg::R15, Reg::Rdi); // mem base
    buf.emit_mov_rr(Reg::R14, Reg::Rsi); // globals base
    buf.emit_mov_rr(Reg::R13, Reg::Rdx); // locals base (caller-provided)
    buf.emit_mov_rr(Reg::R12, Reg::Rsp); // WASM stack base (for unwind on return)

    // Zero declared locals (params already filled by caller).
    if n_declared_locals > 0 {
        buf.emit_xor_rr(Reg::Rax, Reg::Rax);
        for i in n_params..(n_params + n_declared_locals) {
            let off = (i * 8) as i32;
            buf.emit_store_mem(Reg::Rax, Reg::R13, off);
        }
    }

    // ── Control-flow stack ────────────────────────────────────────────────────
    let mut ctrl:       [JitCtrl; MAX_JIT_CTRL] = [BLANK_CTRL; MAX_JIT_CTRL];
    let mut ctrl_depth: usize = 0;

    macro_rules! ctrl_push {
        ($frame:expr) => {{
            if ctrl_depth >= MAX_JIT_CTRL { return false; }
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

    macro_rules! emit_fwd_jnz {
        ($buf:expr) => {{
            $buf.emit_u8(0x0F); $buf.emit_u8(0x85); // JNZ rel32
            let p = $buf.pos();
            $buf.emit_u32(0);
            p
        }};
    }

    // Add a patch site to a ctrl frame's patch list.
    macro_rules! add_patch {
        ($frame:expr, $patch_pos:expr) => {{
            if $frame.patch_count >= MAX_PATCHES { return false; }
            $frame.patches[$frame.patch_count] = $patch_pos;
            $frame.patch_count += 1;
        }};
    }

    // Resolve all patches in a ctrl frame to the current buf position.
    macro_rules! resolve_patches {
        ($buf:expr, $frame:expr) => {{
            let target = $buf.pos();
            for pi in 0..$frame.patch_count {
                let pp = $frame.patches[pi];
                $buf.patch_rel32(pp, pp + 4, target);
            }
        }};
    }

    // Emit early return (used when yield/trap is detected mid-function).
    // Unwinds WASM stack via R12, emits epilogue.
    macro_rules! emit_early_return {
        ($buf:expr) => {{
            $buf.emit_mov_rr(Reg::Rsp, Reg::R12);
            $buf.emit_mov_ri32(Reg::Rax, 0);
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

        match op {

            // ── Control flow ──────────────────────────────────────────────────

            opcode::OP_NOP => {}
            opcode::OP_UNREACHABLE => {
                // Emit trap (early return) but continue parsing — do NOT stop here.
                // Code after unreachable is dead but we still need to process remaining
                // opcodes (especially OP_END) so pending jz/jmp placeholders from
                // enclosing if/block frames get patched correctly.
                emit_early_return!(buf);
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
                // Pop condition: test rax, rax; jz else_or_end
                buf.emit_pop(Reg::Rax);
                buf.emit_test_rr(Reg::Rax);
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
                    emit_fn_return(buf, result_count);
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
                if !emit_br(buf, &mut ctrl, ctrl_depth, n as usize) { return false; }
            }

            opcode::OP_BR_IF => {
                let Some((n, sz)) = read_u32_leb128(&body[ip..]) else { return false; };
                ip += sz;
                // Pop condition.
                buf.emit_pop(Reg::Rax);
                buf.emit_test_rr(Reg::Rax);
                if !emit_br_if(buf, &mut ctrl, ctrl_depth, n as usize) { return false; }
            }

            opcode::OP_BR_TABLE => {
                let Some((count, sz)) = read_u32_leb128(&body[ip..]) else { return false; };
                ip += sz;
                // Collect all target labels (count entries + 1 default).
                let mut targets_arr = [0u32; 32];
                let n_entries = count as usize + 1; // +1 for default
                if n_entries > 32 { return false; }
                for i in 0..n_entries {
                    let Some((t, tsz)) = read_u32_leb128(&body[ip..]) else { return false; };
                    ip += tsz;
                    targets_arr[i] = t;
                }
                // Pop index; clamp to count.
                buf.emit_pop(Reg::Rax); // index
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
                    if !emit_br_to_frame_and_patch(buf, &mut ctrl, ctrl_depth, target_depth, patch_pos) {
                        return false;
                    }
                }
                // (All paths branch; fall-through shouldn't happen in valid WASM.)
            }

            opcode::OP_RETURN => {
                emit_fn_return(buf, result_count);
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
                if tgt.fn_ptr == 0 && !tgt.is_host {
                    // Not yet JIT'd: allow if it's a self-recursive call (this
                    // function's own slot — JIT_FN_TABLE is populated after
                    // compilation completes so the runtime call will resolve).
                    // Reject anything else (callee not yet JIT compiled).
                    if callee != func_abs_idx {
                        unsafe { JIT_REJECT_FWD_CALL += 1; }
                        return false;
                    }
                }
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

            // call_indirect: runtime table lookup + JIT dispatch.
            opcode::OP_CALL_INDIRECT => {
                let Some((type_idx, n1)) = read_u32_leb128(&body[ip..]) else { return false; };
                let Some((_, n2))       = read_u32_leb128(&body[ip + n1..]) else { return false; };
                ip += n1 + n2; // skip type_idx and table_idx (always 0)
                let type_idx = type_idx as usize;
                let ci_params  = if type_idx < type_count { type_param_counts[type_idx]  } else { 0 };
                let ci_results = if type_idx < type_count { type_result_counts[type_idx] } else { 0 };
                emit_call_indirect(buf, ci_params, ci_results);
                emit_yield_check!(buf);
            }

            // ── Select ────────────────────────────────────────────────────────

            opcode::OP_SELECT => {
                // pop cond; pop b; pop a; if cond != 0 → push a else push b
                buf.emit_pop(Reg::Rcx); // cond
                buf.emit_pop(Reg::Rdx); // b
                buf.emit_pop(Reg::Rax); // a
                buf.emit_test_rr(Reg::Rcx);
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

            // ── i32 comparisons ───────────────────────────────────────────────
            // Pattern: pop rcx (rhs), pop rax (lhs), cmp rax,rcx, setcc al, movzx rax,al, push rax

            opcode::OP_I32_EQZ => {
                buf.emit_pop(Reg::Rax);
                buf.emit_test_rr(Reg::Rax);
                emit_setcc_push(buf, Cond::E);
            }
            opcode::OP_I32_EQ => { emit_icmp(buf, Cond::E);  }
            opcode::OP_I32_NE => { emit_icmp(buf, Cond::NE); }
            opcode::OP_I32_LT_S => { emit_icmp(buf, Cond::L);  }
            opcode::OP_I32_LT_U => { emit_icmp(buf, Cond::B);  }
            opcode::OP_I32_GT_S => { emit_icmp(buf, Cond::G);  }
            opcode::OP_I32_GT_U => { emit_icmp(buf, Cond::A);  }
            opcode::OP_I32_LE_S => { emit_icmp(buf, Cond::LE); }
            opcode::OP_I32_LE_U => { emit_icmp(buf, Cond::BE); }
            opcode::OP_I32_GE_S => { emit_icmp(buf, Cond::GE); }
            opcode::OP_I32_GE_U => { emit_icmp(buf, Cond::AE); }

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
                buf.emit_shl_rcx(Reg::Rax);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I32_SHR_U => {
                buf.emit_pop(Reg::Rcx);
                buf.emit_pop(Reg::Rax);
                buf.emit_shr_rcx(Reg::Rax);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I32_SHR_S => {
                buf.emit_pop(Reg::Rcx);
                buf.emit_pop(Reg::Rax);
                buf.emit_sar_rcx(Reg::Rax);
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
                buf.emit_pop(Reg::Rax);
                // popcnt eax, eax  (F3 0F B8 /r)
                buf.emit_u8(0xF3); buf.emit_u8(0x0F); buf.emit_u8(0xB8);
                buf.emit_modrm_rr(Reg::Rax, Reg::Rax);
                buf.emit_push(Reg::Rax);
            }

            opcode::OP_I32_DIV_S => {
                buf.emit_pop(Reg::Rcx);  // divisor
                buf.emit_pop(Reg::Rax);  // dividend
                // Zero-divisor guard: test ecx, ecx; jnz .ok; trap; .ok:
                buf.emit_u8(0x85); buf.emit_u8(0xC9); // test ecx, ecx
                buf.emit_u8(0x75); // jnz rel8 (skip trap if nonzero)
                let skip_pos = buf.pos(); buf.emit_u8(0);
                let trap_start = buf.pos();
                buf.emit_mov_rr(Reg::Rsp, Reg::R12);
                buf.emit_mov_ri32(Reg::Rax, 0);
                buf.emit_epilogue();
                let trap_end = buf.pos();
                buf.patch_byte(skip_pos, (trap_end - trap_start) as u8);
                // cdq (sign-extend eax into edx:eax)
                buf.emit_u8(0x99);
                // idiv ecx
                buf.emit_u8(0xF7); buf.emit_u8(0xF9);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I32_DIV_U => {
                buf.emit_pop(Reg::Rcx);
                buf.emit_pop(Reg::Rax);
                // Zero-divisor guard: test ecx, ecx; jnz .ok; trap; .ok:
                buf.emit_u8(0x85); buf.emit_u8(0xC9); // test ecx, ecx
                buf.emit_u8(0x75); // jnz rel8
                let skip_pos = buf.pos(); buf.emit_u8(0);
                let trap_start = buf.pos();
                buf.emit_mov_rr(Reg::Rsp, Reg::R12);
                buf.emit_mov_ri32(Reg::Rax, 0);
                buf.emit_epilogue();
                let trap_end = buf.pos();
                buf.patch_byte(skip_pos, (trap_end - trap_start) as u8);
                // xor edx, edx
                buf.emit_u8(0x31); buf.emit_u8(0xD2);
                // div ecx
                buf.emit_u8(0xF7); buf.emit_u8(0xF1);
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I32_REM_S => {
                buf.emit_pop(Reg::Rcx);
                buf.emit_pop(Reg::Rax);
                // Zero-divisor guard: test ecx, ecx; jnz .ok; trap; .ok:
                buf.emit_u8(0x85); buf.emit_u8(0xC9); // test ecx, ecx
                buf.emit_u8(0x75); // jnz rel8
                let skip_pos = buf.pos(); buf.emit_u8(0);
                let trap_start = buf.pos();
                buf.emit_mov_rr(Reg::Rsp, Reg::R12);
                buf.emit_mov_ri32(Reg::Rax, 0);
                buf.emit_epilogue();
                let trap_end = buf.pos();
                buf.patch_byte(skip_pos, (trap_end - trap_start) as u8);
                buf.emit_u8(0x99); // cdq
                buf.emit_u8(0xF7); buf.emit_u8(0xF9); // idiv ecx → remainder in edx
                buf.emit_push(Reg::Rdx);
            }
            opcode::OP_I32_REM_U => {
                buf.emit_pop(Reg::Rcx);
                buf.emit_pop(Reg::Rax);
                // Zero-divisor guard: test ecx, ecx; jnz .ok; trap; .ok:
                buf.emit_u8(0x85); buf.emit_u8(0xC9); // test ecx, ecx
                buf.emit_u8(0x75); // jnz rel8
                let skip_pos = buf.pos(); buf.emit_u8(0);
                let trap_start = buf.pos();
                buf.emit_mov_rr(Reg::Rsp, Reg::R12);
                buf.emit_mov_ri32(Reg::Rax, 0);
                buf.emit_epilogue();
                let trap_end = buf.pos();
                buf.patch_byte(skip_pos, (trap_end - trap_start) as u8);
                buf.emit_u8(0x31); buf.emit_u8(0xD2); // xor edx, edx
                buf.emit_u8(0xF7); buf.emit_u8(0xF1); // div ecx → remainder in edx
                buf.emit_push(Reg::Rdx);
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
                buf.emit_pop(Reg::Rax);
                buf.emit_u8(0xF3); buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0xB8);
                buf.emit_modrm_rr(Reg::Rax, Reg::Rax); // popcnt rax, rax
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_DIV_S => {
                buf.emit_pop(Reg::Rcx); buf.emit_pop(Reg::Rax);
                // Zero-divisor guard: test rcx, rcx; jnz .ok; trap; .ok:
                buf.emit_test_rr(Reg::Rcx); // test rcx, rcx (64-bit)
                buf.emit_u8(0x75); // jnz rel8
                let skip_pos = buf.pos(); buf.emit_u8(0);
                let trap_start = buf.pos();
                buf.emit_mov_rr(Reg::Rsp, Reg::R12);
                buf.emit_mov_ri32(Reg::Rax, 0);
                buf.emit_epilogue();
                let trap_end = buf.pos();
                buf.patch_byte(skip_pos, (trap_end - trap_start) as u8);
                buf.emit_rex_w(); buf.emit_u8(0x99); // cqo
                buf.emit_rex_w(); buf.emit_u8(0xF7); buf.emit_u8(0xF9); // idiv rcx
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_DIV_U => {
                buf.emit_pop(Reg::Rcx); buf.emit_pop(Reg::Rax);
                // Zero-divisor guard: test rcx, rcx; jnz .ok; trap; .ok:
                buf.emit_test_rr(Reg::Rcx);
                buf.emit_u8(0x75); // jnz rel8
                let skip_pos = buf.pos(); buf.emit_u8(0);
                let trap_start = buf.pos();
                buf.emit_mov_rr(Reg::Rsp, Reg::R12);
                buf.emit_mov_ri32(Reg::Rax, 0);
                buf.emit_epilogue();
                let trap_end = buf.pos();
                buf.patch_byte(skip_pos, (trap_end - trap_start) as u8);
                buf.emit_xor_rr(Reg::Rdx, Reg::Rdx);
                buf.emit_rex_w(); buf.emit_u8(0xF7); buf.emit_u8(0xF1); // div rcx
                buf.emit_push(Reg::Rax);
            }
            opcode::OP_I64_REM_S => {
                buf.emit_pop(Reg::Rcx); buf.emit_pop(Reg::Rax);
                // Zero-divisor guard: test rcx, rcx; jnz .ok; trap; .ok:
                buf.emit_test_rr(Reg::Rcx);
                buf.emit_u8(0x75); // jnz rel8
                let skip_pos = buf.pos(); buf.emit_u8(0);
                let trap_start = buf.pos();
                buf.emit_mov_rr(Reg::Rsp, Reg::R12);
                buf.emit_mov_ri32(Reg::Rax, 0);
                buf.emit_epilogue();
                let trap_end = buf.pos();
                buf.patch_byte(skip_pos, (trap_end - trap_start) as u8);
                buf.emit_rex_w(); buf.emit_u8(0x99); // cqo
                buf.emit_rex_w(); buf.emit_u8(0xF7); buf.emit_u8(0xF9); // idiv rcx
                buf.emit_push(Reg::Rdx);
            }
            opcode::OP_I64_REM_U => {
                buf.emit_pop(Reg::Rcx); buf.emit_pop(Reg::Rax);
                // Zero-divisor guard: test rcx, rcx; jnz .ok; trap; .ok:
                buf.emit_test_rr(Reg::Rcx);
                buf.emit_u8(0x75); // jnz rel8
                let skip_pos = buf.pos(); buf.emit_u8(0);
                let trap_start = buf.pos();
                buf.emit_mov_rr(Reg::Rsp, Reg::R12);
                buf.emit_mov_ri32(Reg::Rax, 0);
                buf.emit_epilogue();
                let trap_end = buf.pos();
                buf.patch_byte(skip_pos, (trap_end - trap_start) as u8);
                buf.emit_xor_rr(Reg::Rdx, Reg::Rdx);
                buf.emit_rex_w(); buf.emit_u8(0xF7); buf.emit_u8(0xF1); // div rcx
                buf.emit_push(Reg::Rdx);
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
                emit_mem_bounds_and_ea(buf, offset, 4);
                buf.emit_u8(0x8B); buf.emit_u8(0x00); // MOV EAX, [RAX]
                buf.emit_push(Reg::Rax);
            }
            // i64.load / f64.load — 8 bytes
            opcode::OP_I64_LOAD | opcode::OP_F64_LOAD => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                emit_mem_bounds_and_ea(buf, offset, 8);
                buf.emit_rex_w(); buf.emit_u8(0x8B); buf.emit_u8(0x00); // MOV RAX, [RAX]
                buf.emit_push(Reg::Rax);
            }
            // i32/i64.load8_u — 1 byte, zero-extend
            opcode::OP_I32_LOAD8_U | opcode::OP_I64_LOAD8_U => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                emit_mem_bounds_and_ea(buf, offset, 1);
                buf.emit_u8(0x0F); buf.emit_u8(0xB6); buf.emit_u8(0x00); // MOVZX EAX, BYTE [RAX]
                buf.emit_push(Reg::Rax);
            }
            // i32.load8_s — 1 byte, sign-extend to 32 (zero-extends to 64)
            opcode::OP_I32_LOAD8_S => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                emit_mem_bounds_and_ea(buf, offset, 1);
                buf.emit_u8(0x0F); buf.emit_u8(0xBE); buf.emit_u8(0x00); // MOVSX EAX, BYTE [RAX]
                buf.emit_push(Reg::Rax);
            }
            // i64.load8_s — 1 byte, sign-extend to 64
            opcode::OP_I64_LOAD8_S => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                emit_mem_bounds_and_ea(buf, offset, 1);
                // REX.W 0F BE /r  (MOVSX r64, r/m8)
                buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0xBE); buf.emit_u8(0x00);
                buf.emit_push(Reg::Rax);
            }
            // i32/i64.load16_u — 2 bytes, zero-extend
            opcode::OP_I32_LOAD16_U | opcode::OP_I64_LOAD16_U => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                emit_mem_bounds_and_ea(buf, offset, 2);
                buf.emit_u8(0x0F); buf.emit_u8(0xB7); buf.emit_u8(0x00); // MOVZX EAX, WORD [RAX]
                buf.emit_push(Reg::Rax);
            }
            // i32.load16_s — 2 bytes, sign-extend to 32
            opcode::OP_I32_LOAD16_S => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                emit_mem_bounds_and_ea(buf, offset, 2);
                buf.emit_u8(0x0F); buf.emit_u8(0xBF); buf.emit_u8(0x00); // MOVSX EAX, WORD [RAX]
                buf.emit_push(Reg::Rax);
            }
            // i64.load16_s — 2 bytes, sign-extend to 64
            opcode::OP_I64_LOAD16_S => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                emit_mem_bounds_and_ea(buf, offset, 2);
                buf.emit_u8(0x48); buf.emit_u8(0x0F); buf.emit_u8(0xBF); buf.emit_u8(0x00);
                buf.emit_push(Reg::Rax);
            }
            // i64.load32_u — 4 bytes, zero-extend to 64 (same encoding as i32.load)
            opcode::OP_I64_LOAD32_U => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
                emit_mem_bounds_and_ea(buf, offset, 4);
                buf.emit_u8(0x8B); buf.emit_u8(0x00); // MOV EAX, [RAX]
                buf.emit_push(Reg::Rax);
            }
            // i64.load32_s — 4 bytes, sign-extend to 64
            opcode::OP_I64_LOAD32_S => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rax);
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
                emit_mem_bounds_and_ea(buf, offset, 4);
                buf.emit_u8(0x89); buf.emit_u8(0x10); // MOV DWORD [RAX], EDX
            }
            // i64.store / f64.store — 8-byte store
            opcode::OP_I64_STORE | opcode::OP_F64_STORE => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rdx);
                buf.emit_pop(Reg::Rax);
                emit_mem_bounds_and_ea(buf, offset, 8);
                buf.emit_u8(0x48); buf.emit_u8(0x89); buf.emit_u8(0x10); // MOV QWORD [RAX], RDX
            }
            // i32.store8 / i64.store8 — 1-byte store
            opcode::OP_I32_STORE8 | opcode::OP_I64_STORE8 => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rdx);
                buf.emit_pop(Reg::Rax);
                emit_mem_bounds_and_ea(buf, offset, 1);
                buf.emit_u8(0x88); buf.emit_u8(0x10); // MOV BYTE [RAX], DL
            }
            // i32.store16 / i64.store16 — 2-byte store
            opcode::OP_I32_STORE16 | opcode::OP_I64_STORE16 => {
                let offset = read_memarg!(body, ip);
                buf.emit_pop(Reg::Rdx);
                buf.emit_pop(Reg::Rax);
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
                    // trunc_sat (0–7): float→int, treat as no-op (value already on stack as bits)
                    0..=7 => {}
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
    emit_fn_return(buf, result_count);
    true
}

// ── Helper functions ──────────────────────────────────────────────────────────

/// Emit effective-address computation + bounds check for a memory access.
///
/// On entry : RAX = WASM base address (i64, treated as u32).
/// On exit  : RAX = absolute host pointer (R15 + ea).
/// On fault : emits an early-return trap (function returns 0 immediately).
///
/// `offset`      — static WASM memarg immediate (added to base addr).
/// `access_size` — bytes accessed (1, 2, 4, or 8); must be ≤ 8.
fn emit_mem_bounds_and_ea(buf: &mut CodeBuf, offset: u32, access_size: u32) {
    // 1. Zero-extend to 64 bits (WASM addresses are u32).
    buf.emit_u8(0x89); buf.emit_u8(0xC0); // MOV EAX, EAX  (clears upper 32 bits)

    // 2. Add static offset (if any).
    if offset != 0 {
        if offset <= 127 {
            buf.emit_rex_w(); buf.emit_u8(0x83); buf.emit_u8(0xC0); buf.emit_u8(offset as u8);
        } else {
            buf.emit_rex_w(); buf.emit_u8(0x05); buf.emit_u32(offset); // ADD RAX, imm32
        }
    }

    // 3. rcx = JIT_MEM_LEN - access_size  (highest valid ea for this width)
    buf.emit_load_abs64_via_r11(Reg::Rcx, jit_mem_len_addr());
    buf.emit_rex_w(); buf.emit_u8(0x83); buf.emit_u8(0xE9); buf.emit_u8(access_size as u8); // SUB rcx, imm8

    // 4. cmp rax, rcx; jbe .ok  (unsigned: ea in range iff ea ≤ mem_len - size)
    buf.emit_cmp_rr(Reg::Rax, Reg::Rcx);
    buf.emit_u8(0x76); // JBE rel8  (jump over trap if in-bounds)
    let ok_skip = buf.pos(); buf.emit_u8(0); // placeholder
    let trap_start = buf.pos();
    // 5. Out-of-bounds trap: unwind WASM stack, return 0.
    buf.emit_mov_rr(Reg::Rsp, Reg::R12);
    buf.emit_mov_ri32(Reg::Rax, 0);
    buf.emit_epilogue();
    let trap_end = buf.pos();
    buf.patch_byte(ok_skip, (trap_end - trap_start) as u8);

    // 6. Compute absolute pointer: rax += R15 (mem base).
    buf.emit_add_rr(Reg::Rax, Reg::R15);
}

/// Emit the function return sequence.
fn emit_fn_return(buf: &mut CodeBuf, result_count: usize) {
    if result_count > 0 {
        buf.emit_pop(Reg::Rax);  // pop WASM TOS into return register
    }
    buf.emit_mov_rr(Reg::Rsp, Reg::R12); // unwind WASM operand stack
    if result_count == 0 {
        buf.emit_mov_ri32(Reg::Rax, 0);
    }
    buf.emit_epilogue();
}

/// Emit `pop rcx; pop rax; cmp rax,rcx; setcc al; movzx rax,al; push rax`.
fn emit_icmp(buf: &mut CodeBuf, cond: Cond) {
    buf.emit_pop(Reg::Rcx); // rhs
    buf.emit_pop(Reg::Rax); // lhs
    buf.emit_cmp_rr(Reg::Rax, Reg::Rcx);
    emit_setcc_push(buf, cond);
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

/// Emit `br N` — unconditional branch to label depth N.
/// Returns false if the ctrl stack is too shallow.
fn emit_br(buf: &mut CodeBuf, ctrl: &mut [JitCtrl; MAX_JIT_CTRL], ctrl_depth: usize, n: usize) -> bool {
    if n >= ctrl_depth { return false; }
    let idx = ctrl_depth - 1 - n;
    let frame = &ctrl[idx];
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
            if ctrl[idx].patch_count >= MAX_PATCHES { return false; }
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
    match frame.kind {
        JitBlockKind::Loop => {
            let target = frame.loop_start;
            let cur = buf.pos() + 6; // after jnz rel32
            let rel = (target as i64 - cur as i64) as i32;
            buf.emit_jnz_rel32(rel);
        }
        JitBlockKind::Block | JitBlockKind::If => {
            buf.emit_u8(0x0F); buf.emit_u8(0x85); // JNZ rel32
            let pp = buf.pos();
            buf.emit_u32(0);
            if ctrl[idx].patch_count >= MAX_PATCHES { return false; }
            ctrl[idx].patches[ctrl[idx].patch_count] = pp;
            ctrl[idx].patch_count += 1;
        }
    }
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
            let target = frame.loop_start;
            // patch the je at patch_pos
            buf.patch_rel32(patch_pos, patch_pos + 4, target);
        }
        JitBlockKind::Block | JitBlockKind::If => {
            // We need to emit the jmp and also add a patch for this block's end.
            // But the je at patch_pos points here — so when the je is taken, we land here.
            let here = buf.pos();
            buf.patch_rel32(patch_pos, patch_pos + 4, here);
            // Emit a forward jmp, and record it in the block's patch list.
            buf.emit_u8(0xE9);
            let pp = buf.pos();
            buf.emit_u32(0);
            if ctrl[idx].patch_count >= MAX_PATCHES { return false; }
            ctrl[idx].patches[ctrl[idx].patch_count] = pp;
            ctrl[idx].patch_count += 1;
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
    // Trap path:
    let trap_start = buf.pos();
    buf.patch_byte(trap_skip, (trap_start - trap_skip - 1) as u8);
    buf.emit_mov_rr(Reg::Rsp, Reg::R12);
    buf.emit_mov_ri32(Reg::Rax, 0);
    buf.emit_epilogue();

    // .ok path:
    let ok_start = buf.pos();
    buf.patch_byte(ok_skip, (ok_start - ok_skip - 1) as u8);
    if n_results > 0 {
        // Read result from JIT_HOST_VSTACK[JIT_HOST_VSP - 1] — already in RAX from trampoline.
        buf.emit_push(Reg::Rax);
    }
}

/// Emit a `call_indirect` dispatch: pop func_table_idx, look up in JIT_WASM_TABLE,
/// call the JIT fn (or return 0 if not compiled).  n_params / n_results come from
/// the WASM type section (known at JIT-compile time from type_idx).
///
/// Stack on entry: [..., param_0, ..., param_{n_params-1}, func_table_idx]
/// Stack on exit:  [...] or [..., result]  (same as a direct JIT→JIT call)
fn emit_call_indirect(buf: &mut CodeBuf, n_params: usize, n_results: usize) {
    let locals_size = MAX_LOCALS * 8;

    // 1. Pop func_table_idx into R9 (caller-saved scratch).
    //    pop r9: REX.B(0x41) + POP_BASE(0x58) + R9.enc(1) = 0x41 0x59
    buf.emit_u8(0x41); buf.emit_u8(0x59);

    // 2. Allocate locals area on x86 stack.
    buf.emit_rex_w();
    buf.emit_u8(0x81); buf.emit_u8(0xEC);
    buf.emit_u32(locals_size as u32);

    // 3. Copy params into locals[0..n_params], zero the rest.
    //    Same layout as emit_jit_call: params are above locals area, in reversed order.
    buf.emit_xor_rr(Reg::Rax, Reg::Rax);
    for i in 0..MAX_LOCALS {
        let dst_off = (i * 8) as i32;
        if i < n_params {
            let src_off = (locals_size + (n_params - 1 - i) * 8) as i32;
            buf.emit_load_mem(Reg::Rcx, Reg::Rsp, src_off);
            buf.emit_store_mem(Reg::Rcx, Reg::Rsp, dst_off);
        } else {
            buf.emit_store_mem(Reg::Rax, Reg::Rsp, dst_off);
        }
    }

    // 4. Bounds check: R9 < JIT_WASM_TABLE_SIZE (unsigned).
    //    Load size into RAX (zero-extended 32-bit).
    buf.emit_mov_ri64(Reg::R11, jit_wasm_table_size_addr());
    buf.emit_u8(0x41); buf.emit_u8(0x8B); buf.emit_u8(0x03); // mov eax, [r11]
    // cmp r9, rax  (REX.W.R = 0x4C; CMP r64 r/m64 = 0x3B; ModRM = 0xC8)
    buf.emit_u8(0x4C); buf.emit_u8(0x3B); buf.emit_u8(0xC8);
    // jb .inbounds (rel32): jump if R9 < table_size (in-bounds)
    buf.emit_u8(0x0F); buf.emit_u8(0x82);
    let inbounds_pp = buf.pos(); buf.emit_u32(0);
    // OOB trap: restore WASM stack and do epilogue.
    buf.emit_mov_rr(Reg::Rsp, Reg::R12);
    buf.emit_mov_ri32(Reg::Rax, 0);
    buf.emit_epilogue();
    let inbounds_pos = buf.pos();
    buf.patch_rel32(inbounds_pp, inbounds_pp + 4, inbounds_pos);

    // 5. Load abs_fn_idx = JIT_WASM_TABLE[R9 * 4].
    //    mov eax, [r11 + r9*4]
    //    REX=0x43 (X=1 for R9 index, B=1 for R11 base), 8B /r, ModRM=0x04, SIB=0x8B
    //    SIB: scale=2(×4), index=R9.enc()=1, base=R11.enc()=3 → (2<<6)|(1<<3)|3 = 0x8B
    buf.emit_mov_ri64(Reg::R11, jit_wasm_table_addr());
    buf.emit_u8(0x43); buf.emit_u8(0x8B); buf.emit_u8(0x04); buf.emit_u8(0x8B);

    // 6. Null check: cmp eax, -1 (= u32::MAX); jne .not_null
    buf.emit_u8(0x83); buf.emit_u8(0xF8); buf.emit_u8(0xFF); // cmp eax, -1
    buf.emit_u8(0x75); // jne rel8
    let not_null_skip = buf.pos(); buf.emit_u8(0);
    let null_trap_start = buf.pos();
    buf.emit_mov_rr(Reg::Rsp, Reg::R12);
    buf.emit_mov_ri32(Reg::Rax, 0);
    buf.emit_epilogue();
    let null_trap_end = buf.pos();
    buf.patch_byte(not_null_skip, (null_trap_end - null_trap_start) as u8);

    // 7. Load JIT fn ptr: rax = JIT_FN_TABLE[rax * 8].
    //    (rax = abs_fn_idx, zero-extended from 32-bit load above)
    //    shl rax, 3:  REX.W(0x48) + C1 E0 03
    buf.emit_u8(0x48); buf.emit_u8(0xC1); buf.emit_u8(0xE0); buf.emit_u8(0x03);
    buf.emit_mov_ri64(Reg::R11, jit_fn_table_addr());
    buf.emit_add_rr(Reg::Rax, Reg::R11);
    // mov rax, [rax]: REX.W(0x48) + 8B 00
    buf.emit_rex_w(); buf.emit_u8(0x8B); buf.emit_u8(0x00);

    // 8. If RAX == 0 (callee not JIT-compiled), skip to no_jit path.
    buf.emit_test_rr(Reg::Rax);
    buf.emit_u8(0x0F); buf.emit_u8(0x84); // jz rel32
    let no_jit_pp = buf.pos(); buf.emit_u32(0);

    // 9. Call JIT fn: RDI=mem, RSI=globals, RDX=locals(RSP).
    buf.emit_mov_rr(Reg::Rdi, Reg::R15);
    buf.emit_mov_rr(Reg::Rsi, Reg::R14);
    buf.emit_mov_rr(Reg::Rdx, Reg::Rsp);
    buf.emit_call_r(Reg::Rax);
    // Result in RAX.
    buf.emit_u8(0xE9); // jmp .done (rel32)
    let done_pp = buf.pos(); buf.emit_u32(0);

    // no_jit: result = 0 (callee not compiled yet)
    let no_jit_pos = buf.pos();
    buf.patch_rel32(no_jit_pp, no_jit_pp + 4, no_jit_pos);
    if n_results > 0 {
        buf.emit_xor_rr(Reg::Rax, Reg::Rax);
    }

    // done: free locals area + consumed params, push result.
    let done_pos = buf.pos();
    buf.patch_rel32(done_pp, done_pp + 4, done_pos);
    let total_free = (locals_size + n_params * 8) as u32;
    buf.emit_rex_w(); buf.emit_u8(0x81); buf.emit_u8(0xC4); buf.emit_u32(total_free);
    if n_results > 0 {
        buf.emit_push(Reg::Rax);
    }
}

/// Emit a JIT→JIT call to absolute function index `callee_idx`.
///
/// The callee's fn pointer is loaded at runtime from JIT_FN_TABLE[callee_idx]
/// so recursive calls work after the table is populated.
///
/// If the table slot is 0 (not compiled), we do a no-op (result = 0 / void).
/// This is safe for Sprint 4 because we reject functions whose callees didn't compile.
fn emit_jit_call(
    buf: &mut CodeBuf,
    callee_idx: usize,
    n_params: usize,
    n_results: usize,
) {
    // 1. Pop n_params from WASM stack, saving to temp locals on x86 stack.
    //    We'll allocate space for total_locals later — for now just pop params
    //    and push them in the right order by using a fixed-size scratch area.
    //
    //    Simplest correct approach: params are on WASM stack (TOS = param[n-1]).
    //    We need locals[0]=param[0]...locals[n-1]=param[n-1].
    //    So the params are in REVERSED order on the stack vs what we need.
    //
    //    Strategy: pop all params into registers/stack, then store into a
    //    sub-allocated area in the right order.
    //
    //    For n_params <= 6: pop into r8..r13 scratch, store.
    //    For general case: pop all into temporary area below current RSP,
    //    then move RSP down further and copy in correct order.
    //
    //    Simplest for Sprint 4: We pop params into RAX, store to [RSP-8*i].
    //    Since we pop from TOS→bottom: pop→locals[n-1], pop→locals[n-2],...
    //    But we need the locals area to be contiguous AND below our current WASM stack.
    //    After popping params, RSP is back at "below params" position.
    //    We then allocate declared-locals space + params space.

    // Allocate locals area: we'll use a fixed MAX_LOCALS sized area.
    // For correctness, we sub rsp by total_locals*8 and store params in reverse.
    //
    // The calling convention requires RDX = &locals[0].
    //
    // Since we don't know n_declared_locals here (only the compile ctx has it),
    // we reserve MAX_LOCALS slots = 64 * 8 = 512 bytes.
    // The callee only reads locals[0..total_locals], so extra space is harmless.

    let locals_size = MAX_LOCALS * 8; // conservative; callee ignores extras

    // 1. Pop params from WASM stack into scratch registers then into locals area.
    //    We use up to 6 scratch registers: R8..R11 and RCX/RDX (but RDX is arg).
    //    For Sprint 4 simplicity: use a save area below RSP.

    // Pop params into temporary save area: [RSP - n_params*8 .. RSP)
    // (we haven't sub'd rsp yet, so this is "above" current stack frames in x86 terms
    //  but below current RSP — safe as scratch).
    // Actually, it IS safe to write below RSP on x86 (red zone is 128 bytes on SysV).
    // But we're in a kernel — red zone may not be available. Use registers instead.

    // Use sub-RSP + memory-copy approach: allocate the locals area first, then
    // read params directly from the WASM stack above it.  Works for any n_params
    // up to MAX_LOCALS (callers must pre-validate; see jit_compile_body OP_CALL).
    //
    // MUCH simpler than register-based passing: just sub RSP by locals_size FIRST
    // (allocating the locals area), then write params into locals[i] slots directly
    // from the WASM stack above.
    // The WASM stack is just above our new RSP, so params are at [RSP + locals_size + 0],
    // [RSP + locals_size + 8], etc. We can read them without popping!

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
    // Copy from WASM stack area into locals:
    //   for i in 0..n_params:
    //     mov rax, [rsp + locals_size + (n_params-1-i)*8]
    //     mov [rsp + i*8], rax

    // Sub RSP to allocate locals area.
    // sub rsp, locals_size (>= 128, so need imm32 form):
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

    // If RAX == 0 (not compiled), skip call and push 0 result.
    buf.emit_test_rr(Reg::Rax);
    buf.emit_u8(0x0F); buf.emit_u8(0x84); // JZ rel32
    let skip_pp = buf.pos(); buf.emit_u32(0);

    // 3. Set up call args: RDI=mem, RSI=globals, RDX=&locals[0]=RSP.
    buf.emit_mov_rr(Reg::Rdi, Reg::R15);
    buf.emit_mov_rr(Reg::Rsi, Reg::R14);
    buf.emit_mov_rr(Reg::Rdx, Reg::Rsp);  // locals base = current RSP

    // 4. Call the JIT function (using RBX to save RSP is not needed — see design notes).
    //    RBX is callee-saved so it's preserved across this call.
    buf.emit_call_r(Reg::Rax);
    // Result in RAX.

    // Patch the skip jump to here.
    let after_call = buf.pos();
    buf.patch_rel32(skip_pp, skip_pp + 4, after_call);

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
