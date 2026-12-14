//! JIT code-generation infrastructure.
//!
//! # Overview
//!
//! A static 16 MiB buffer (`JIT_BUF`, `JIT_BUF_SIZE`) holds all generated
//! x86-64 machine code, partitioned into `MAX_INSTANCES` per-slot code regions
//! plus a shared tail (E1 1.14) so a task's code reclaims on death — see the
//! "JIT code buffer" section below.  [`make_jit_executable`] walks the x86-64
//! page tables for every 4 KiB page in the buffer, clears the NX bit (bit 63),
//! and ensures the writable bit (bit 1) is set, then flushes the TLB with
//! `invlpg`.
//!
//! [`CodeBuf`] is a cursor into `JIT_BUF`.  It exposes low-level byte
//! emitters (`emit_u8`, `emit_u32`, `emit_u64`) plus higher-level helpers
//! for common x86-64 patterns (REX prefixes, MOV, PUSH/POP, RET) and a
//! standard System-V function prologue / epilogue.
//!
//! # Calling convention
//!
//! JIT'd functions use the System V AMD64 ABI:
//! - Arguments: RDI, RSI, RDX, RCX, R8, R9
//! - Callee-saved: RBP, RBX, R12–R15
//! - Returns: RAX
//!
//! The standard prologue pushed by [`CodeBuf::emit_prologue`]:
//! ```text
//!   push rbp
//!   mov  rbp, rsp
//!   push rbx
//!   push r12
//!   push r13
//!   push r14
//!   push r15
//!   sub  rsp, 8       ; keep 16-byte stack alignment (5 pushes + rbp = 6 → +8 pad)
//!   xor  rax, rax     ; initialize return value to 0
//! ```
//! The matching epilogue:
//! ```text
//!   add  rsp, 8
//!   pop  r15
//!   pop  r14
//!   pop  r13
//!   pop  r12
//!   pop  rbx
//!   pop  rbp
//!   ret
//! ```

pub mod emit;
pub mod compile;

// ── Runtime tables ───────────────────────────────────────────────────────────
//
// JIT_FN_TABLE: absolute-function-index → JIT function pointer (as usize, 0 = not compiled).
// Populated per function as `compile_jit` (called from `spawn`) compiles each
// body.  JIT code indexes this table at runtime for JIT→JIT calls, so recursion
// and forward calls work; compilation finishes inside `spawn`, so every
// compiled callee's slot is filled before any task can run it.
pub const JIT_TABLE_SIZE: usize = 1024; // must equal MAX_FUNCS
pub static mut JIT_FN_TABLE: [usize; JIT_TABLE_SIZE] = [0usize; JIT_TABLE_SIZE];

// JIT_HOST_FN_TABLE: absolute-function-index → host fn pointer (as usize, 0 = not host).
// Parallel to JIT_FN_TABLE. Populated for indices [0, import_count) only.
// Used by the call_indirect runtime dispatcher to route to host imports when
// the indirect target is a host function.
pub static mut JIT_HOST_FN_TABLE: [usize; JIT_TABLE_SIZE] = [0usize; JIT_TABLE_SIZE];

// ── JIT code buffer ───────────────────────────────────────────────────────────
//
// `JIT_BUF` is partitioned into `JIT_NUM_REGIONS` per-slot code regions plus a
// shared tail (E1 1.14), mirroring `memory::allocator`'s per-task arenas:
//
//   [ region 0 ][ region 1 ] … [ region 7 ][ tail ]
//    1 MiB       1 MiB              1 MiB     8 MiB
//
// A task's code carves from its slot's region (the "owner"), so when the task
// dies the region is reset and the bytes come back — the DE sequence's
// small-module spawn/destroy churn no longer walks the buffer forward forever
// (it drove the old single 8 MiB monotonic buffer to 62%).  A module bigger
// than its region overflows into the monotonic tail, exactly like an arena
// allocation falling through to the global heap: graceful partial reclaim,
// never a wrong address.  nes.wasm (~628 KiB) and wm.wasm (~875 KiB) fit a
// 1 MiB region and reclaim; doom (~1.8 MiB, estimated) spills to the tail.
// Carving stays *within* the one `JIT_BUF` static, so [`make_jit_executable`]'s
// boot-time whole-buffer NX walk still covers every region and tail with zero
// per-spawn page-table work.

/// Total size of the JIT code buffer in bytes (`JIT_NUM_REGIONS` × 1 MiB + an 8 MiB tail).
pub const JIT_BUF_SIZE: usize = 16 * 1024 * 1024;

/// Per-slot code region size.  Sized so nes.wasm (~628 KiB) and wm.wasm
/// (~875 KiB) fit and reclaim on task death; bigger modules spill to the tail.
pub const JIT_REGION_SIZE: usize = 1024 * 1024;

/// Number of per-slot regions — one per task-pool slot.
pub const JIT_NUM_REGIONS: usize = crate::wasm::engine::MAX_INSTANCES;

/// Static backing store for all generated machine code.
///
/// Placed in BSS; [`make_jit_executable`] marks the pages executable at
/// runtime by clearing NX bits in the page tables.
#[repr(C, align(4096))]
pub struct JitBuf([u8; JIT_BUF_SIZE]);

pub static mut JIT_BUF: JitBuf = JitBuf([0u8; JIT_BUF_SIZE]);

/// Fill offset within each slot's region.  Reset to 0 on spawn and on task
/// death (see [`jit_region_reset`]); unlike the old single monotonic cursor
/// these go *down*, which is the whole point of 1.14.
static mut JIT_REGION_NEXT: [usize; JIT_NUM_REGIONS] = [0; JIT_NUM_REGIONS];

/// Fill offset into the shared tail (the bytes past
/// `JIT_NUM_REGIONS * JIT_REGION_SIZE`).  Monotonic except for the top block:
/// [`jit_tail_reclaim`] hands a dead owner's block back, so repeated launches
/// of a tail-spilling module do not accumulate.  Buried spills stay lost.
static mut JIT_TAIL_NEXT: usize = 0;

/// Per-slot tail block: the tail cursor at this life's *first* tail spill
/// (`mark`) and after its *last* (`end`); `usize::MAX` = no spill this life.
/// Lets [`jit_tail_reclaim`] hand the top-most tail block back on task death.
static mut JIT_TAIL_MARK: [usize; JIT_NUM_REGIONS] = [usize::MAX; JIT_NUM_REGIONS];
static mut JIT_TAIL_END: [usize; JIT_NUM_REGIONS] = [usize::MAX; JIT_NUM_REGIONS];

/// Slot whose region currently serves [`jit_alloc`], or `usize::MAX` for none
/// (e.g. the synchronous shell `run` context, which is not a task slot).  Set
/// by [`JitRegionGuard`] for the duration of a spawn so the new task's code
/// carves from *its* region — keyed on the local slot, because at `compile_jit`
/// time `CURRENT_TASK_SLOT` is the *caller's* slot (the trap the mid-task-spawn
/// fix in `engine::spawn` exists for).
static mut JIT_OWNER: usize = usize::MAX;

/// Mark every 4 KiB page in [`JIT_BUF`] as present + writable + executable.
///
/// Clears the NX bit (bit 63) and sets the W bit (bit 1) in each 4 KiB PTE,
/// then issues `invlpg` to flush the TLB entry for that page.
///
/// Must be called once before any JIT'd function pointer is invoked.
/// Safe to call multiple times (idempotent).
pub fn make_jit_executable() {
    let base = unsafe { core::ptr::addr_of!(JIT_BUF.0) as usize };
    let pages = JIT_BUF_SIZE.div_ceil(4096);
    for i in 0..pages {
        let virt = base + i * 4096;
        if let Some((pte_phys, pte_val)) = crate::memory::find_pte(virt) {
            // Set present (0) + writable (1), clear NX (63).
            let new_pte = (pte_val | 0x3) & !(1u64 << 63);
            crate::memory::write_phys_u64(pte_phys, new_pte);
            // Flush TLB for this virtual page.
            unsafe {
                core::arch::asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags));
            }
        }
    }
}

/// Allocate `len` bytes of JIT code, or `None` if the whole buffer is full.
///
/// Carves from the owner slot's region when there is one and it fits; otherwise
/// falls through to the shared tail (mirroring `allocator::alloc`'s
/// arena → global-heap fall-through, so overflow is never a wrong address).
/// The returned pointer is always 16-byte aligned.  Code need not be contiguous
/// with anything: each function is an independent executable block reached
/// through `JIT_FN_TABLE` / baked call targets, so a region-full split across
/// region + tail is harmless.
pub fn jit_alloc(len: usize) -> Option<*mut u8> {
    let base = unsafe { core::ptr::addr_of_mut!(JIT_BUF.0) as usize };
    unsafe {
        // 1. Owner's region, if set and it fits.
        let owner = JIT_OWNER;
        if owner < JIT_NUM_REGIONS {
            let aligned = (JIT_REGION_NEXT[owner] + 15) & !15;
            let end = aligned + len;
            if end <= JIT_REGION_SIZE {
                JIT_REGION_NEXT[owner] = end;
                return Some((base + owner * JIT_REGION_SIZE + aligned) as *mut u8);
            }
            // Region full → fall through to the tail (partial reclaim).
        }
        // 2. Shared tail (monotonic; the graceful-fallback pool).
        let tail_base = base + JIT_NUM_REGIONS * JIT_REGION_SIZE;
        let tail_size = JIT_BUF_SIZE - JIT_NUM_REGIONS * JIT_REGION_SIZE;
        let aligned = (JIT_TAIL_NEXT + 15) & !15;
        let end = aligned + len;
        if end > tail_size {
            return None; // truly exhausted: region full AND tail full
        }
        if owner < JIT_NUM_REGIONS && JIT_TAIL_MARK[owner] == usize::MAX {
            JIT_TAIL_MARK[owner] = JIT_TAIL_NEXT;   // first spill this life
        }
        JIT_TAIL_NEXT = end;
        if owner < JIT_NUM_REGIONS {
            JIT_TAIL_END[owner] = JIT_TAIL_NEXT;
        }
        Some((tail_base + aligned) as *mut u8)
    }
}

/// Total bytes emitted across all regions + the tail — the buffer's used level.
/// Goes *down* when a task's region is reset (unlike the old monotonic fill).
pub fn jit_used_total() -> usize {
    unsafe {
        let mut sum = JIT_TAIL_NEXT;
        for i in 0..JIT_NUM_REGIONS {
            sum += JIT_REGION_NEXT[i];
        }
        sum
    }
}

/// Bytes used in the shared tail alone (the monotonic, never-reclaimed part).
pub fn jit_tail_used() -> usize {
    unsafe { JIT_TAIL_NEXT }
}

/// Base virtual address of the JIT code buffer.
pub fn jit_buf_base() -> usize {
    unsafe { core::ptr::addr_of!(JIT_BUF.0) as usize }
}

/// Reset a slot's code region to empty — called at the start of each spawn (so
/// a reused slot begins clean even if a previous spawn failed part-way) and on
/// task death (after the instance is dropped, so nothing live references the
/// region).  Mirrors `allocator::arena_reset`.  The shared tail is *not* reset.
pub fn jit_region_reset(slot: usize) {
    if slot < JIT_NUM_REGIONS {
        unsafe {
            JIT_REGION_NEXT[slot] = 0;
            JIT_TAIL_MARK[slot] = usize::MAX;
            JIT_TAIL_END[slot] = usize::MAX;
        }
    }
}

/// Hand the shared tail's top-most block back when it belongs to `slot`:
/// repeated launches of a tail-spilling module (doom spills ~3.4 MiB per run
/// against an 8 MiB tail) then cost one block instead of one block per launch.
/// Only the top block is reclaimable — a spill buried under a still-live
/// slot's allocation stays lost, the partial-reclaim trade-off.  Call before
/// [`jit_region_reset`], which clears the records; safe when the slot never
/// spilled into the tail (no-op).
pub fn jit_tail_reclaim(slot: usize) {
    if slot >= JIT_NUM_REGIONS {
        return;
    }
    unsafe {
        if JIT_TAIL_END[slot] != usize::MAX && JIT_TAIL_NEXT == JIT_TAIL_END[slot] {
            JIT_TAIL_NEXT = JIT_TAIL_MARK[slot];
        }
    }
}

fn jit_set_owner(slot: usize) { unsafe { JIT_OWNER = slot; } }
fn jit_clear_owner(slot: usize) { unsafe { if JIT_OWNER == slot { JIT_OWNER = usize::MAX; } } }

/// RAII owner guard for [`jit_alloc`], mirroring `allocator::ArenaOwnerGuard`.
/// Created in `engine::spawn` around `compile_jit` so the new task's code
/// carves from its own region; the region is reset on spawn-start and death.
pub struct JitRegionGuard(usize);
impl JitRegionGuard {
    pub fn new(slot: usize) -> Self { jit_set_owner(slot); Self(slot) }
}
impl Drop for JitRegionGuard {
    fn drop(&mut self) { jit_clear_owner(self.0); }
}

// ── CPU capability flags (E1 finding #1) ─────────────────────────────────────
//
// The JIT emits a handful of instructions that are *not* baseline SSE2:
// `roundss`/`roundsd` (f32/f64 ceil/floor/trunc/nearest — SSE4.1) and
// `popcnt` (SSE4.2).  `enable_sse()` (main.rs) turns the SSE unit on via CR4
// but nothing ever CPUID-checked that the CPU actually *has* SSE4.x, so on a
// CPU without it those arms faulted `#UD` (vec 6) — a guest crash, not a trap
// (observed: f32.wasm's rounding ops under a TCG `-cpu qemu64` guest, which
// lacks SSE4.1; KVM passes the host CPU through, which has it).  The
// interpreter is unaffected — it uses `libm` software float (interp.rs
// `0x8D`–`0x9E`), so it stays the oracle; these flags let `compile.rs`
// *reject* the affected functions instead of emitting an illegal instruction
// (a reject leaves an empty `JIT_FN_TABLE` slot → traps loudly on a JIT→JIT
// call, or falls back to the interpreter when interpreter-dispatched).
//
// Set once at boot, read by the compile path; single-core kernel, no atomics
// (mirrors the other set-once `static mut` capability/state globals).
//
// Known limitation, deliberately *not* gated: `lzcnt`/`tzcnt` (clz/ctz,
// compile.rs `OP_I32/I64_CLZ`/`CTZ`) are the same `#UD` class on a CPU without
// them, but their CPUID feature bit (ABM, pre-BMI) could not be confirmed
// against the Intel SDM with confidence, so they are recorded as a known
// limitation rather than gated on a guessed bit.  See docs/jit_opcode_coverage.md.

/// CPU supports SSE4.1 (`roundss`/`roundsd`).  Set by [`check_cpu_features`].
pub static mut CPU_SSE41: bool = false;
/// CPU supports SSE4.2 (`popcnt`).  Set by [`check_cpu_features`].
pub static mut CPU_SSE42: bool = false;

/// One-shot CPUID leaf-1 probe.  Sets [`CPU_SSE41`]/[`CPU_SSE42`] and prints a
/// boot line.  Must run before any `compile_jit`.  CPUID has no dependency on
/// CR4 state, so ordering vs `enable_sse()` is free.
pub unsafe fn check_cpu_features() {
    // CPUID leaf 1: ECX bit 19 = SSE4.1, bit 20 = SSE4.2.  cpuid clobbers
    // eax/ebx/ecx/edx.  eax is fed the leaf number as input (its result is
    // unused); ecx/edx are declared as outputs.  RBX cannot be an asm operand
    // on this target (LLVM reserves it), so it is saved/restored with a raw
    // push/pop around the instruction instead — balanced, so the stack is
    // unchanged from the caller's view (hence no `nostack` hint needed).
    let leaf = 1u32;
    let eax_out: u32;
    let ecx: u32;
    let edx: u32;
    core::arch::asm!(
        "push rbx",
        "cpuid",
        "pop rbx",
        inlateout("eax") leaf => eax_out,
        lateout("ecx") ecx,
        lateout("edx") edx,
        options(preserves_flags, nomem),
    );
    let _ = (eax_out, edx);
    CPU_SSE41 = (ecx >> 19) & 1 == 1;
    CPU_SSE42 = (ecx >> 20) & 1 == 1;
    crate::println!(
        "[jit] cpu: sse4.1={} sse4.2={} (roundss/roundsd/popcnt gated)",
        if CPU_SSE41 { "yes" } else { "no" },
        if CPU_SSE42 { "yes" } else { "no" },
    );
}
