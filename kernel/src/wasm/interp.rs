//! WASM stack-machine interpreter.
//!
//! State lives in fixed-size arrays.  The single exception is the
//! per-call-frame storage (`frames`), which is heap-boxed via `alloc::boxed`:
//! each [`Frame`] embeds `[i64; MAX_LOCALS]`, so an inline `[Frame; CALL_DEPTH]`
//! would put ~`MAX_LOCALS * 8 * CALL_DEPTH` bytes in every copy of the
//! [`Interpreter`] value (including the `Result<Self, _>` built by
//! `Interpreter::new`).  Construction uses
//! `alloc::vec![BLANK_FRAME; CALL_DEPTH].into_boxed_slice()` so the big array
//! is built directly on the heap.
//!
//! # Execution model
//!
//! - Values are stored as `i64`; `i32` results are sign-extended so that
//!   both types coexist on the same [`STACK_DEPTH`]-deep value stack.
//! - Host imports are resolved at instantiation time and stored as raw
//!   function pointers in `host_fns`, so there is no name-lookup overhead
//!   at call sites.
//! - Cooperative yielding happens in the engine, not here: `env.yield` and
//!   `env.sleep_ms` switch from the task's fiber stack to the engine stack
//!   and return `Ok(())`, so the native call chain is preserved verbatim.
//!   The dispatch loop returns [`InterpError::Yielded`] only when a
//!   JIT-compiled host call reported a yield through the JIT yield flag.

use super::loader::{Module, read_u32_leb128};
use super::opcode;

// Conditional imports for std vs no_std contexts
// Check if alloc crate is available (no_std context)
#[cfg(not(feature = "std"))]
extern crate alloc;
#[cfg(not(feature = "std"))]
use alloc::boxed;
#[cfg(not(feature = "std"))]
use alloc::vec;

// When std feature is enabled, use std::boxed and std::vec
#[cfg(feature = "std")]
use std::boxed;
#[cfg(feature = "std")]
use std::vec;

/// JIT function pointer type matching the calling convention in `jit/emit.rs`.
///   RDI = mem base, RSI = globals base, RDX = locals base → returns i64.
pub type JitFn = unsafe extern "C" fn(*mut u8, *mut i64, *mut i64) -> i64;

const NONE_JIT: Option<JitFn> = None;

// ── Capacity limits ───────────────────────────────────────────────────────────

/// Maximum number of functions (imports + defined) in a module.
///
/// 1024 (was 512): the DOOM port (`userland/doom`) needs 627 of them when built
/// at `-O0` — 10 host imports + 617 defined — because every translation unit
/// keeps its own private copy of the C stdlib stubs (`printf`/`memset`/`strcpy`/…)
/// and nothing is inlined away.  Its build.rs now runs `-O2`, which inlines those
/// stubs and brings the module down to 458 (448 defined + 10 imports), i.e. under
/// the old 512 — but the headroom is kept, because `TooManyFuncs` is a hard
/// load-time rejection and an unoptimised rebuild of DOOM should not hit it.
/// Same class of limit as the JIT capacity raises for gb-wasm (AGENTS.md
/// § JIT notes): a module that needs more than the table holds is rejected at
/// load with `TooManyFuncs`.
pub const MAX_FUNCS:      usize = 1024;
/// Maximum number of type-section entries (function signatures).
pub const MAX_TYPES:      usize = 128;
/// Maximum locals per function frame (parameters + declared locals).
///
/// Each interpreter [`Frame`] embeds `[i64; MAX_LOCALS]`; frames are
/// heap-boxed, so this costs `CALL_DEPTH * 8 * MAX_LOCALS` bytes of heap per
/// instance.  The JIT also zero-initialises this many slots per call site.
pub const MAX_LOCALS:     usize = 128;
/// Maximum number of global variables.
pub const MAX_GLOBALS:    usize = 32;
/// Maximum number of function-table entries (for `call_indirect`).
///
/// Element segments can start at a base offset > 0 (rustc/lld emit a base
/// offset of 1, leaving slot 0 uninitialised), so the limit must cover
/// offset + entry count.  Measured `table_size` requirements of the current
/// userland modules:
///
/// | module     | table entries |
/// |------------|---------------|
/// | asm.wasm   |             9 |
/// | gb.wasm    |            21 |
/// | test.wasm  |            48 |
/// | doom.wasm  |            63 |
/// | nes.wasm   |           111 |
///
/// 256 leaves ~2.3x headroom over the largest module.
pub const MAX_TABLE:      usize = 256;


const NULL_FUNC: u32 = u32::MAX; // sentinel for an uninitialised table entry

/// Maximum total block/loop/if nesting depth across all live call frames.
pub const MAX_CTRL_DEPTH: usize = 768;
/// Depth of the value stack (`i64` entries).
pub const STACK_DEPTH:    usize = 128;
/// Maximum call-stack depth (number of simultaneously live call frames).
pub const CALL_DEPTH:     usize = 128;
const PAGE_SIZE: usize = 65536;

const NO_ELSE: usize = usize::MAX;

// ── jit_shadow snapshot buffers ───────────────────────────────────────────────
// Snapshotting is needed because malloc/free mutate wasm linear memory; without
// save/restore the shadow interpreter sees post-JIT state and returns wrong values.
// The window must cover memory growth beyond the initial page count (malloc-style
// callees can grow it); any smaller window lets post-JIT state leak past the
// snapshot and corrupts the shadow's view.  128 pages = 8 MiB.
#[cfg(feature = "jit_shadow")]
const SHADOW_SNAP_MAX_PAGES: usize = 128;
#[cfg(feature = "jit_shadow")]
static mut SHADOW_PRE_MEM:  [u8;  SHADOW_SNAP_MAX_PAGES * PAGE_SIZE] = [0; SHADOW_SNAP_MAX_PAGES * PAGE_SIZE];
#[cfg(feature = "jit_shadow")]
static mut SHADOW_POST_MEM: [u8;  SHADOW_SNAP_MAX_PAGES * PAGE_SIZE] = [0; SHADOW_SNAP_MAX_PAGES * PAGE_SIZE];
#[cfg(feature = "jit_shadow")]
static mut SHADOW_PRE_GLOB:  [i64; MAX_GLOBALS] = [0; MAX_GLOBALS];
#[cfg(feature = "jit_shadow")]
static mut SHADOW_POST_GLOB: [i64; MAX_GLOBALS] = [0; MAX_GLOBALS];
#[cfg(feature = "jit_shadow")]
pub static mut SHADOW_TRACE_FN19: bool = false;
#[cfg(feature = "jit_shadow")]
pub static mut SHADOW_TRACE_COUNT: u32 = 0;

// ── Pre-computed jump table ───────────────────────────────────────────────────
//
// `scan_block_end` is an O(n) linear scan of the function body.  Calling it on
// every `block`/`loop`/`if` opcode during hot execution (e.g. the inner loops
// of a NES CPU emulator) causes a catastrophic slowdown — effectively O(n)
// byte-scan overhead per structural opcode hit, millions of times per second.
//
// Instead, at instantiation time, every function body is pre-scanned once and
// all `(body_idx, scan_start) → (end_pc, else_pc)` results are stored in an
// open-addressing hash table.  The dispatch loop then does a O(1) hash lookup
// instead of a repeated linear scan.

/// Size of the jump-table hash map.  Must be a power of two.
const JUMP_SLOTS: usize = 4096;

#[derive(Clone, Copy)]
struct JumpSlot {
    /// Body index into `Interpreter::bodies`.  `u16::MAX` = empty slot.
    key_body: u16,
    _pad:     u16,
    /// Scan-start PC (= opcode_pc + 2, the `start` arg to `scan_block_end`).
    key_pc:   u32,
    end_pc:   u32,
    /// `u32::MAX` = `NO_ELSE`.
    else_pc:  u32,
}

const EMPTY_JUMP_SLOT: JumpSlot = JumpSlot {
    key_body: u16::MAX, _pad: 0, key_pc: 0, end_pc: 0, else_pc: u32::MAX,
};

// ── Instrumentation counters ──────────────────────────────────────────────────

/// Total WASM opcodes dispatched across all modules since boot.
/// Exposed to guest code via the `wasm_opcount` host function.
pub static mut OPCODE_COUNT: u64 = 0;

/// Per-function call counts indexed by absolute function index.
/// Incremented on every `call` and `call_indirect` dispatch.
pub static mut FUNC_CALL_COUNT: [u32; MAX_FUNCS] = [0u32; MAX_FUNCS];

/// Last JIT function index invoked from the interpreter's JIT fast-path.
/// Used by the exception handler to print context on a JIT crash.
pub static mut LAST_JIT_CALLEE: usize = 0;
/// Locals pointer (RDX) passed to the last interpreter→JIT call.
pub static mut LAST_JIT_LOCALS: usize = 0;

/// Signature for a kernel host function callable from WASM.
///
/// - `vstack` — the interpreter's value stack (`i64` entries).
/// - `vsp`    — stack pointer (index of the next free slot).
/// - `mem`    — the module's linear memory for the current pool slot.
///
/// A host function pops its arguments from the top of `vstack` (decrementing
/// `vsp`) and, if it returns a value, pushes it back (incrementing `vsp`).
///
/// Return `Err(InterpError::Exited)` to end execution as a clean return.
/// Cooperative yields do not travel through this signature: `env.yield` and
/// `env.sleep_ms` switch to the engine's fiber stack and return `Ok(())`.
pub type HostFn = fn(vstack: &mut [i64], vsp: &mut usize, mem: &mut [u8])
    -> Result<(), InterpError>;

// ── Error type ────────────────────────────────────────────────────────────────

/// Errors (and pseudo-errors) that can arise during WASM interpretation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InterpError {
    /// The module has no code section.
    NoCodeSection,
    /// Bytecode structure is invalid (unexpected byte, truncated encoding, etc.).
    MalformedCode,
    /// More functions than [`MAX_FUNCS`].
    TooManyFuncs,
    /// More type entries than [`MAX_TYPES`].
    TooManyTypes,
    /// A function requires more locals than [`MAX_LOCALS`].
    TooManyLocals,
    /// More globals than [`MAX_GLOBALS`].
    TooManyGlobals,
    /// Block/loop/if nesting exceeded [`MAX_CTRL_DEPTH`].
    CtrlStackOverflow,
    /// `call` or `call_indirect` target is out of the function index range.
    FuncIndexOutOfRange,
    /// `local.get` / `local.set` / `local.tee` index out of range.
    LocalIndexOutOfRange,
    /// `global.get` / `global.set` index out of range.
    GlobalIndexOutOfRange,
    /// `global.set` on a `const` (immutable) global.
    GlobalImmutable,
    /// `call_indirect` on a null (uninitialised) table entry.
    IndirectCallNull,
    /// `call_indirect` type signature mismatch.
    IndirectCallTypeMismatch,
    /// `call` to an import index that was not resolved at instantiation.
    ImportNotFound,
    /// The `unreachable` opcode was executed.
    Unreachable,
    /// Value stack depth exceeded [`STACK_DEPTH`].
    StackOverflow,
    /// Value stack underflowed (pop on an empty stack).
    StackUnderflow,
    /// Call depth exceeded [`CALL_DEPTH`].
    CallStackOverflow,
    /// Linear memory access outside the allocated page range.
    MemOutOfBounds,
    /// Integer division or remainder by zero.
    DivisionByZero,
    /// A call resolved to a `JIT_FN_TABLE` slot the JIT never filled, because
    /// the callee's body was **rejected** at compile time (an unsupported
    /// opcode, or a capacity limit).
    ///
    /// E1 Sprint 1: this used to be indistinguishable from a callee that
    /// legitimately returned 0 — `emit_jit_call` called straight through the
    /// empty slot and `jit_call_indirect_dispatch` set `JIT_YIELDED`, which
    /// re-ran the same call forever.  Both now trap here instead.
    UncompiledFunction,
    /// A float-to-integer conversion was out of range or produced NaN.
    InvalidConversion,
    /// An opcode with the given byte value is not implemented.
    UnknownOpcode(u8),
    /// Not a real error — interpretation suspended.  Raised when a
    /// JIT-compiled host call sets the JIT yield flag.  `env.yield` /
    /// `env.sleep_ms` do not use this path: they switch fiber stacks in the
    /// engine and return `Ok(())`.  Interpreter state is intact; call
    /// [`Interpreter::resume`] to continue.
    ///
    /// E1 Sprint 1: indirect-call dispatch failures (OOB table index, null
    /// table entry, signature mismatch, target not dispatchable) no longer
    /// arrive here — they trap via [`InterpError::UncompiledFunction`] /
    /// [`InterpError::IndirectCallNull`] instead.  Routing them through
    /// `Yielded` meant the engine resumed the task, which re-ran the identical
    /// failing call and yielded again: an infinite loop, not a trap.
    Yielded,
    /// Not a real error — the module called `env.exit`.
    /// Treated as clean completion by the engine.
    Exited,
}

impl InterpError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoCodeSection         => "no code section",
            Self::MalformedCode         => "malformed bytecode",
            Self::TooManyFuncs          => "too many functions (increase MAX_FUNCS)",
            Self::TooManyTypes          => "too many types (increase MAX_TYPES)",
            Self::TooManyLocals         => "too many locals (increase MAX_LOCALS)",
            Self::TooManyGlobals        => "too many globals (increase MAX_GLOBALS)",
            Self::CtrlStackOverflow     => "control stack overflow (increase MAX_CTRL_DEPTH)",
            Self::FuncIndexOutOfRange   => "function index out of range",
            Self::LocalIndexOutOfRange  => "local variable index out of range",
            Self::GlobalIndexOutOfRange => "global variable index out of range",
            Self::GlobalImmutable          => "write to immutable global",
            Self::IndirectCallNull         => "call_indirect: null table entry",
            Self::IndirectCallTypeMismatch => "call_indirect: type mismatch",
            Self::ImportNotFound        => "call to unresolved import",
            Self::Unreachable           => "unreachable executed",
            Self::StackOverflow         => "value stack overflow",
            Self::StackUnderflow        => "value stack underflow",
            Self::CallStackOverflow     => "call stack overflow",
            Self::MemOutOfBounds        => "memory access out of bounds",
            Self::DivisionByZero        => "integer divide by zero",
            Self::UncompiledFunction    => "call to a function the JIT rejected (uncompiled slot)",
            Self::InvalidConversion     => "invalid float-to-integer conversion",
            Self::UnknownOpcode(_)      => "unknown opcode",
            Self::Yielded               => "task yielded",
            Self::Exited                => "module exited",
        }
    }
}

// ── Control frame (block / loop / if) ────────────────────────────────────────
#[derive(Clone, Copy, PartialEq)]
enum BlockKind { Block, Loop, If }

#[derive(Clone, Copy)]
struct CtrlFrame {
    kind:     BlockKind,
    /// For Loop: PC to jump back to (top of loop body).
    /// For Block/If: unused.
    pc_start: usize,
    /// Position OF the matching `end` opcode in the body slice.
    end_pc:   usize,
}

const BLANK_CTRL: CtrlFrame = CtrlFrame {
    kind: BlockKind::Block, pc_start: 0, end_pc: 0,
};

// ── Call-stack frame ──────────────────────────────────────────────────────────
#[derive(Clone, Copy)]
struct Frame {
    body_idx:     usize,
    pc:           usize,
    locals:       [i64; MAX_LOCALS],
    local_count:  usize,
    /// ctrl_depth at function entry (restored on return).
    ctrl_base:    usize,
    /// vsp after params were moved into locals (restored on return + results).
    vsp_base:     usize,
    /// Number of return values this function produces.
    result_count: usize,
}

const BLANK_FRAME: Frame = Frame {
    body_idx: 0, pc: 0,
    locals: [0i64; MAX_LOCALS], local_count: 0,
    ctrl_base: 0, vsp_base: 0, result_count: 0,
};

// ── Default host ──────────────────────────────────────────────────────────────

// ── Interpreter ───────────────────────────────────────────────────────────────

/// WASM stack-machine interpreter.
///
/// The struct is large (~110 KiB, dominated by the 64 KiB jump table and the
/// `MAX_FUNCS`-sized function tables) and is constructed on the stack inside
/// [`engine::spawn`](crate::wasm::engine::spawn).  The per-call frame storage
/// lives on the heap behind a `Box<[Frame]>` (see the `frames` field) and is
/// therefore not part of this on-stack footprint.  Borrows the module's body
/// slices and the pool slot's linear memory for lifetime `'a`.
///
/// # Execution
///
/// - [`Interpreter::call`] — push a call frame for a defined function and run.
/// - [`Interpreter::resume`] — re-enter the dispatch loop after a yield.
/// - [`Interpreter::reset_for_call`] — clear stack/frame state between
///   invocations on the same instance (memory and globals are preserved).
pub struct Interpreter<'a> {
    bodies:             [&'a [u8]; MAX_FUNCS],
    body_count:         usize,
    local_counts:       [usize; MAX_FUNCS],
    type_param_counts:  [usize; MAX_TYPES],
    type_result_counts: [usize; MAX_TYPES],
    type_count:         usize,
    func_type_indices:  [usize; MAX_FUNCS],
    /// Flat type-index table for ALL functions: imports first, then defined.
    /// Indexed by absolute function index.
    all_func_types:     [usize; MAX_FUNCS],
    pub import_count:   usize,

    /// Function reference table (populated from the element section).
    table:      [u32; MAX_TABLE],
    table_size: usize,

    pub vstack: [i64; STACK_DEPTH],
    pub vsp:    usize,

    /// Per-call frame storage.  Heap-boxed (rather than inline
    /// `[Frame; CALL_DEPTH]`) because each `Frame` embeds `[i64; MAX_LOCALS]`:
    /// ~134 KiB at the current constants, in every copy of the `Interpreter`
    /// value.
    frames: boxed::Box<[Frame]>,
    fdepth: usize,

    ctrl:       [CtrlFrame; MAX_CTRL_DEPTH],
    ctrl_depth: usize,

    globals:         [i64; MAX_GLOBALS],
    global_mutable:  [bool; MAX_GLOBALS],
    global_count:    usize,

    pub mem:           &'a mut [u8],
    pub host_fns:      [Option<HostFn>; MAX_FUNCS],

    /// JIT-compiled function pointers, indexed by absolute function index.
    /// `None` = interpreter fallback.  Populated by [`Interpreter::compile_jit`].
    pub jit_fns: [Option<JitFn>; MAX_FUNCS],

    /// Pre-computed block/loop/if → end_pc hash table (open-addressing).
    /// Populated once during `new()`; read-only during execution.
    jump_table: [JumpSlot; JUMP_SLOTS],

    /// Active WASM linear memory pages (64 KiB each).
    /// Bounds checks use `current_pages * PAGE_SIZE`; memory.grow increases this.
    pub current_pages: u32,
    max_pages:         u32,

    // Disabled: no code path sets this flag.  Was "set by host functions;
    // checked at the top of each dispatch iteration".
    // pub yield_requested: bool,

    /// Shadow-mode stop depth: `run()` exits when `fdepth` drops to this value.
    /// Normally 0 (run until all frames complete). Set by `run_shadow` so the
    /// interpreter stops after the shadow callee returns, without continuing
    /// the caller's frame.
    shadow_stop_fdepth: usize,
}

impl<'a> Interpreter<'a> {
    /// Construct an `Interpreter` from a parsed module.
    ///
    /// Parses the type, function, code, global, and element sections into
    /// the fixed-size internal tables.  `import_count` is the number of
    /// function imports (determines the import/defined split for `call`).
    /// `host_fns[i]` must be `Some` for every import index `i < import_count`.
    /// `initial_pages` sets [`Interpreter::current_pages`].
    ///
    /// # Errors
    ///
    /// Returns [`InterpError`] if any section exceeds the corresponding
    /// capacity limit or is structurally malformed.
    pub fn new(module: &Module<'a>, import_count: usize, mem: &'a mut [u8], host_fns: [Option<HostFn>; MAX_FUNCS], initial_pages: u32) -> Result<Self, InterpError> {
        let mut type_param_counts  = [0usize; MAX_TYPES];
        let mut type_result_counts = [0usize; MAX_TYPES];
        let type_count = if let Some(tb) = module.type_section {
            parse_type_section(tb, &mut type_param_counts, &mut type_result_counts)?
        } else { 0 };

        let mut func_type_indices = [0usize; MAX_FUNCS];
        if let Some(fb) = module.function_section {
            parse_function_section(fb, &mut func_type_indices)?;
        }

        let code_bytes = module.code_section.ok_or(InterpError::NoCodeSection)?;
        let mut bodies       = [&[][..] as &[u8]; MAX_FUNCS];
        let mut local_counts = [0usize; MAX_FUNCS];
        let body_count = parse_code_section(code_bytes, &mut bodies, &mut local_counts)?;

        let mut globals        = [0i64; MAX_GLOBALS];
        let mut global_mutable = [false; MAX_GLOBALS];
        let global_count = if let Some(gb) = module.global_section {
            parse_global_section(gb, &mut globals, &mut global_mutable)?
        } else { 0 };

        // Build all_func_types: type index for every function (imports then defined).
        let mut all_func_types = [0usize; MAX_FUNCS];
        if let Some(ib) = module.import_section {
            parse_import_func_types(ib, &mut all_func_types)?;
        }
        for i in 0..body_count {
            let abs = import_count + i;
            if abs < MAX_FUNCS { all_func_types[abs] = func_type_indices[i]; }
        }

        // Populate function table from element section.
        let mut table      = [NULL_FUNC; MAX_TABLE];
        let mut table_size = 0usize;
        if let Some(eb) = module.element_section {
            parse_element_section(eb, &mut table, &mut table_size)?;
        }

        // Pre-scan all function bodies to build the O(1) jump table.
        // This replaces the per-dispatch O(n) scan_block_end calls with a
        // single O(n_total) pass at instantiation time.
        let mut jump_table = [EMPTY_JUMP_SLOT; JUMP_SLOTS];
        for bi in 0..body_count {
            pre_scan_body_jumps(bodies[bi], bi, &mut jump_table);
        }

        let max_pages = (mem.len() / PAGE_SIZE) as u32;
        Ok(Self {
            bodies, body_count, local_counts,
            type_param_counts, type_result_counts, type_count, func_type_indices,
            all_func_types,
            import_count,
            table, table_size,
            vstack: [0i64; STACK_DEPTH], vsp: 0,
            // Heap-allocate the frames array directly: `vec![v; n]` writes
            // elements into the heap buffer one-at-a-time via Clone, so the
            // ~262 KiB array never lands on the stack.
            frames: vec![BLANK_FRAME; CALL_DEPTH].into_boxed_slice(),
            fdepth: 0,
            ctrl: [BLANK_CTRL; MAX_CTRL_DEPTH], ctrl_depth: 0,
            globals, global_mutable, global_count,

            mem,
            host_fns,
            jit_fns: [NONE_JIT; MAX_FUNCS],
            jump_table,
            current_pages: initial_pages,
            max_pages,
            // yield_requested: false,
            shadow_stop_fdepth: 0,
        })
    }

    #[inline]
    #[allow(dead_code)]
    fn active_mem_bytes(&self) -> usize {
        self.current_pages as usize * PAGE_SIZE
    }

    /// Call the defined function at absolute index `func_idx`.
    ///
    /// Pushes a new call frame and runs the dispatch loop until the function
    /// returns, the interpreter yields, or a trap occurs.
    ///
    /// # Errors
    ///
    /// Returns [`InterpError::ImportNotFound`] if `func_idx` is in the import
    /// range, or [`InterpError::FuncIndexOutOfRange`] if it is out of bounds.
    pub fn call(&mut self, func_idx: usize) -> Result<(), InterpError> {
        if func_idx < self.import_count { return Err(InterpError::ImportNotFound); }
        let body_idx = func_idx - self.import_count;
        if body_idx >= self.body_count { return Err(InterpError::FuncIndexOutOfRange); }

        // JIT fast path for the *entry* function itself, mirroring the
        // OP_CALL fast path.  Without it the entry — for nes.wasm, the whole
        // emulation loop living in `main` — is interpreted, so every call it
        // makes into JIT-compiled code (`tick`, `step`, …) pays an interpreter
        // dispatch: ~1.2M interpreter opcodes/frame for nes.wasm, the single
        // largest remaining cost at 77 ms/frame (Sprint 6 profiling pass).
        //
        // Shadow-mode comparison is deliberately not done for the entry; the
        // `jit_shadow` facility validates callees, and the entry is covered
        // end-to-end by the frame-checksum golden in nes-wasm.
        #[cfg(feature = "kernel_jit")]
        if let Some(jit_fn) = self.jit_fns[func_idx] {
            return self.call_jit(func_idx, jit_fn);
        }

        self.push_frame(body_idx)?;
        self.run()
    }

    /// Invoke a JIT-compiled function directly, bypassing the interpreter
    /// dispatch loop.  Arguments are popped from the value stack (pushed there
    /// by `start_task` for the entry, or by the caller for nested use); the
    /// result is pushed back so `top()` observes it.  Yield/exit propagation
    /// and page-count sync mirror the OP_CALL JIT fast path.
    #[cfg(feature = "kernel_jit")]
    fn call_jit(&mut self, callee: usize, jit_fn: JitFn) -> Result<(), InterpError> {
        let type_idx  = self.all_func_types[callee];
        let n_params  = if type_idx < self.type_count { self.type_param_counts[type_idx]  } else { 0 };
        let n_results = if type_idx < self.type_count { self.type_result_counts[type_idx] } else { 0 };

        if self.vsp < n_params { return Err(InterpError::StackUnderflow); }

        // Pop params from the value stack into the locals buffer.
        // params[0] = first param (bottom), params[n-1] = last param (top).
        let mut locals = [0i64; MAX_LOCALS];
        for i in (0..n_params).rev() {
            locals[i] = self.v_pop()?;
        }

        // Record the last interp→JIT call so a crash dump can see it.
        unsafe {
            crate::wasm::interp::LAST_JIT_CALLEE = callee;
            crate::wasm::interp::LAST_JIT_LOCALS = locals.as_mut_ptr() as usize;
        }

        let jit_result = unsafe {
            jit_fn(
                self.mem.as_mut_ptr(),
                self.globals.as_mut_ptr(),
                locals.as_mut_ptr(),
            )
        };

        // Check for a yield or exit propagated by the JIT'd code, and sync
        // page tracking in case it called memory.grow (same as OP_CALL).
        #[cfg(feature = "kernel_jit")]
        unsafe {
            if crate::jit::compile::JIT_YIELDED {
                crate::jit::compile::JIT_YIELDED = false;
                if crate::jit::compile::JIT_EXITED {
                    crate::jit::compile::JIT_EXITED = false;
                    return Err(InterpError::Exited);
                }
                return Err(InterpError::Yielded);
            }
            let jit_pages = crate::jit::compile::JIT_CURRENT_PAGES as u32;
            if jit_pages > self.current_pages {
                self.current_pages = jit_pages;
            }
        }

        if n_results > 0 {
            self.v_push(jit_result)?;
        }
        Ok(())
    }

    /// Re-enter the dispatch loop after a [`InterpError::Yielded`] suspension.
    ///
    /// All frame, value-stack, and control-stack state is preserved between
    /// yield and resume.  Do **not** call this after a normal return or trap.
    #[allow(dead_code)]
    pub fn resume(&mut self) -> Result<(), InterpError> {
        self.run()
    }

    /// Reset execution state (value stack, call frames, control stack) while
    /// preserving linear memory and globals.
    ///
    /// Use between successive calls on the same instance rather than
    /// constructing a new `Interpreter` each time.
    pub fn reset_for_call(&mut self) {
        self.vsp             = 0;
        self.fdepth          = 0;
        self.ctrl_depth      = 0;
        // self.yield_requested = false;
    }

    /// Parameter count of the function at absolute index `func_idx`
    /// (imports first, then defined bodies), via its signature index.
    ///
    /// Used by `engine::start_task` to zero-pad missing entry arguments:
    /// both execution paths (interpreter `push_frame` pops via `v_pop`, the
    /// JIT fast paths check `vsp < n_params`) fail on an underflowed entry,
    /// so `task-run mod` with no args must still supply `main`'s params.
    #[allow(dead_code)] // kernel-only caller; host-test builds don't use it
    pub fn param_count(&self, func_idx: usize) -> usize {
        if func_idx >= MAX_FUNCS { return 0; }
        let type_idx = self.all_func_types[func_idx];
        if type_idx < self.type_count { self.type_param_counts[type_idx] } else { 0 }
    }

    /// JIT-compile every function body this interpreter knows about.
    ///
    /// For each defined function, tries to JIT-compile the body via
    /// [`crate::jit::compile::jit_compile_body`].  On success, stores the
    /// native function pointer in [`Self::jit_fns`] indexed by the absolute
    /// function index (`import_count + body_index`).  Functions that fail to
    /// compile (unsupported opcodes, control flow, etc.) are left as `None`
    /// so the interpreter handles them as a fallback.
    ///
    /// Allocates code from the per-slot JIT code regions in
    /// [`crate::jit::JIT_BUF`] (E1 1.14): the spawn sets the region owner so
    /// this task's code carves from its own slot's region, which `destroy`
    /// reclaims on task death.  A module bigger than its region spills into the
    /// shared monotonic tail.  A `None` from `jit_alloc` (the whole buffer —
    /// region *and* tail — full) leaves the remaining functions on the
    /// interpreter fallback.
    pub fn compile_jit(&mut self) {
         #[cfg(feature = "kernel_jit")]
         {
             use crate::jit::compile::{jit_compile_body, CallTarget};
             use crate::jit::emit::CodeBuf;

            // Build the call-target table.  This gives the JIT compiler everything it
            // needs to emit direct host calls and indirect JIT→JIT calls.
            let mut targets = [CallTarget {
                fn_ptr: 0, n_params: 0, n_results: 0, is_host: false, may_yield: false,
            }; MAX_FUNCS];

            // Host imports: fill from host_fns table.
            for i in 0..self.import_count {
                if let Some(hf) = self.host_fns[i] {
                    let type_idx   = self.all_func_types[i];
                    let n_p = if type_idx < self.type_count { self.type_param_counts[type_idx]  } else { 0 };
                    let n_r = if type_idx < self.type_count { self.type_result_counts[type_idx] } else { 0 };
                    targets[i] = CallTarget {
                        fn_ptr:   hf as usize,
                        n_params:  n_p,
                        n_results: n_r,
                        is_host:   true,
                        may_yield: false,
                    };
                }
            }

            // Defined functions: JIT fn pointers filled in after compilation.
            for bi in 0..self.body_count {
                let abs_idx  = self.import_count + bi;
                let type_idx = self.func_type_indices[bi];
                let n_p = if type_idx < self.type_count { self.type_param_counts[type_idx]  } else { 0 };
                let n_r = if type_idx < self.type_count { self.type_result_counts[type_idx] } else { 0 };
                targets[abs_idx] = CallTarget {
                    fn_ptr: 0, // filled below after compilation
                    n_params: n_p, n_results: n_r,
                    is_host: false, may_yield: false,
                };
            }

            // Compile into a fixed scratch buffer so we can handle large
            // functions (e.g. CPUMemory dispatch) that exceed a safe stack
            // allocation.  Only the used bytes are copied into the JIT pool.
            //
            // BSS, not the heap: the global allocator is a bump heap whose
            // `dealloc` is a no-op, so a per-compile `Vec` here walks it forward
            // 512 KiB at a time and never gives it back — a dozen spawns in one
            // QEMU session is enough to OOM the guest (`mem` shell command shows
            // it).  One static buffer is enough because `compile_jit` runs to
            // completion atomically: it makes no host calls, never yields, and
            // already publishes the whole-module `JIT_FN_TABLE` / `JIT_CTRL`
            // globals, so two concurrent compiles could not coexist anyway.
            //
            // 1 MiB, raised from 512 KiB in E6: the WM's `main` (the whole
            // frame loop) crossed 512 KiB of emitted code once the settings
            // window and power intents landed, and a rejected entry silently
            // drops the module to the interpreter.  The cap is a CodeBuf
            // overflow valve, not a correctness boundary — a function that
            // fills it is still rejected loudly, and jit_alloc spills a
            // >1 MiB region gracefully to the shared tail (E1 1.14).
            const MAX_FN_BYTES: usize = 1024 * 1024;
            static mut JIT_SCRATCH: [u8; MAX_FN_BYTES] = [0u8; MAX_FN_BYTES];
            let mut tmp_vec: &mut [u8] =
                unsafe { &mut *core::ptr::addr_of_mut!(JIT_SCRATCH) };

            let mem_len = self.current_pages as usize * 65536;

            // Initialise runtime statics used by JIT-emitted code.
            unsafe {
                // Fresh publish: zero both fn tables so this module's ctx
                // snapshot (taken by `engine::spawn` right after compile_jit)
                // contains exactly this module's entries — no stale pointers
                // from previously spawned modules leak into a restored ctx.
                // With per-slot ctx save/restore (IPC epic, Sprint 1) several
                // JIT modules can be live at once; each must see only its own
                // dispatch tables while its fiber runs.
                // `(*&raw mut …)` wraps: a plain reference to a `static mut`
                // trips the `static_mut_refs` lint; single-core kernel.
                (*&raw mut crate::jit::JIT_FN_TABLE).fill(0);
                (*&raw mut crate::jit::JIT_HOST_FN_TABLE).fill(0);
                crate::jit::compile::JIT_MEM_LEN       = mem_len;
                crate::jit::compile::JIT_CURRENT_PAGES = self.current_pages as u64;
                crate::jit::compile::JIT_MAX_PAGES     = self.max_pages as u64;
                // Publish WASM function table for call_indirect dispatch.
                let tsz = self.table_size.min(MAX_TABLE);
                crate::jit::compile::JIT_WASM_TABLE[..tsz].copy_from_slice(&self.table[..tsz]);
                crate::jit::compile::JIT_WASM_TABLE_SIZE = tsz as u32;
                crate::jit::compile::JIT_MISS_COUNT = 0;
                // Per-module reject counters.  `print_jit_reject_stats` runs
                // right after this call, so without a reset the stats line for
                // module N also reports every reject from modules 0..N-1 (E1
                // finding #3) — misleading while diagnosing a new module.
                (*&raw mut crate::jit::compile::JIT_REJECT_OPS).fill(0);

                // Publish signature tables so the call_indirect trampoline can
                // run the same runtime type check the interpreter does.
                let nft = self.all_func_types.len().min(MAX_FUNCS);
                for i in 0..nft {
                    crate::jit::compile::JIT_ALL_FUNC_TYPES[i] = self.all_func_types[i] as u32;
                }
                let ntp = self.type_param_counts.len().min(MAX_TYPES);
                for i in 0..ntp {
                    crate::jit::compile::JIT_TYPE_PARAM_COUNTS[i]  = self.type_param_counts[i]  as u32;
                    crate::jit::compile::JIT_TYPE_RESULT_COUNTS[i] = self.type_result_counts[i] as u32;
                }

                // Publish host-import fn pointers for call_indirect targets that
                // resolve to host imports.  JIT_FN_TABLE[abs] stays 0 for hosts;
                // the call_indirect trampoline checks JIT_HOST_FN_TABLE next.
                for i in 0..self.import_count.min(crate::jit::JIT_TABLE_SIZE) {
                    crate::jit::JIT_HOST_FN_TABLE[i] = match self.host_fns[i] {
                        Some(hf) => hf as usize,
                        None     => 0,
                    };
                }
            }

            // Multi-pass: loop until no new functions compile.  Each pass lets
            // functions that call forward-referenced callees retry once those
            // callees compiled in a previous pass.
            //
            // A function rejected in one pass is rejected in every later pass —
            // rejection is a property of its body and the static limits, not of
            // the pass count — so it is remembered in `rejected` and skipped.
            // Without this the loop recompiled it on every pass, printing its
            // `REJECTED` line once per pass and inflating `JIT_REJECT_OPS`
            // (E1 finding #4).
            let mut rejected = [false; MAX_FUNCS];
            let mut changed = true;
            while changed {
                changed = false;
                for bi in 0..self.body_count {
                    let abs_idx = self.import_count + bi;
                    if self.jit_fns[abs_idx].is_some() { continue; } // already compiled
                    if rejected[abs_idx] { continue; }               // rejected earlier

                    let body      = self.bodies[bi];
                    let n_params  = targets[abs_idx].n_params;
                    let n_results = targets[abs_idx].n_results;
                    let n_declared = self.local_counts[bi];

                    // Diagnostic dump for one function at a time (see JIT_DUMP_FN).
                    if unsafe { crate::jit::compile::JIT_DUMP_FN } == abs_idx as u32 {
                        crate::println!(
                            "[jit-dump] fn={} body_len={} n_params={} n_declared={} n_results={}",
                            abs_idx, body.len(), n_params, n_declared, n_results
                        );
                        for chunk in body.chunks(16) {
                            crate::print!("[jit-dump]   ");
                            for b in chunk { crate::print!("{:02x} ", b); }
                            crate::println!("");
                        }
                    }

                    tmp_vec[..].fill(0);
                    let mut buf = CodeBuf::new(&mut tmp_vec);

                    let ok = jit_compile_body(
                        body, n_params, n_declared, n_results,
                        &targets[..self.import_count + self.body_count],
                        self.import_count,
                        mem_len,
                        abs_idx,
                        &self.type_param_counts[..self.type_count],
                        &self.type_result_counts[..self.type_count],
                        self.type_count,
                        &mut buf,
                    );
                    if !ok {
                        rejected[abs_idx] = true;
                        // Diagnostic: `jit_compile_body` records the last opcode
                        // it decoded, so a rejection names the construct rather
                        // than just saying "compile_failed".
                        unsafe {
                            // Copy into locals first: a format argument captures a
                            // *reference* to the static, which trips the
                            // `static_mut_refs` lint (single-core kernel — see the
                            // wrapper SAFETY notes; a value copy is unambiguous).
                            let last_ip = crate::jit::compile::JIT_LAST_IP;
                            let last_op = crate::jit::compile::JIT_LAST_OP;
                            crate::println!(
                                "[jit] fn abs={} REJECTED at ip={} op=0x{:02X} (body_len={})",
                                abs_idx,
                                last_ip,
                                last_op,
                                body.len(),
                            );
                        }
                        continue;
                    }

                    let code_size = buf.len();
                    if code_size == 0 { continue; }
                    // Reject functions that exactly filled the scratch buffer —
                    // CodeBuf silently drops writes when full, so the epilogue
                    // (ret) may have been lost, causing fall-through into the
                    // next function's code.
                    if code_size == MAX_FN_BYTES {
                        crate::println!("[jit] fn abs={} body={} TRUNCATED at {} bytes — rejecting",
                            abs_idx, bi, MAX_FN_BYTES);
                        continue;
                    }

                    let Some(dst) = crate::jit::jit_alloc(code_size) else {
                        // Whole buffer full: this slot's region *and* the
                        // shared tail are exhausted (E1 1.14 — a region-full
                        // alone spills to the tail, it does not fail here).
                        crate::println!("[jit] buffer exhausted at func {}", abs_idx);
                        break;
                    };
                    unsafe {
                        core::ptr::copy_nonoverlapping(tmp_vec.as_ptr(), dst, code_size);
                        let fn_ptr: JitFn = core::mem::transmute(dst);
                        self.jit_fns[abs_idx] = Some(fn_ptr);
                        crate::jit::JIT_FN_TABLE[abs_idx] = dst as usize;
                        targets[abs_idx].fn_ptr = dst as usize;
                        // crate::println!("[jit] fn abs={} body={} @ 0x{:x} sz={}",
                            // abs_idx, bi, dst as usize, code_size);
                    }
                    changed = true;

                    // Diagnostic: dump the emitted machine code for one function
                    // (see JIT_DUMP_FN) so it can be disassembled on the host and
                    // compared against the WASM body printed above.
                    //
                    // Written to the FAT volume rather than the serial console:
                    // serial output is lossy for multi-KiB dumps, and a hand-
                    // decoded byte stream is exactly what got this investigation
                    // wrong earlier.  `mcopy` the file out and run
                    //   objdump -D -b binary -m i386:x86-64 jitdump.bin
                    if unsafe { crate::jit::compile::JIT_DUMP_FN } == abs_idx as u32 {
                        let mut sum: u32 = 0;
                        for b in tmp_vec[..code_size].iter() {
                            sum = sum.wrapping_add(*b as u32);
                        }
                        let ok = crate::fs::fat::fat_write_file("jitdump.bin", &tmp_vec[..code_size]);
                        crate::println!(
                            "[jit-code] fn={} sz={} @ {:#x} checksum={:#x} fat={}",
                            abs_idx, code_size, dst as usize, sum, ok
                        );
                    }
                }
            }

            // E2 Sprint 2 fix: `compile_jit` is documented atomic, but the
            // preemption watchdog can force-suspend the fiber mid-compile (a
            // 450-function module emits for tens of ms).  When the scheduler
            // resumes it, `restore_jit_ctx` re-publishes the *other* task's
            // tables over the globals, so every slot compiled before the
            // preemption is left pointing at whatever that task had there —
            // doom's fn 0 read 0 and the first JIT->JIT call trapped with
            // "call to uncompiled fn"; the same clobber left `JIT_MEM_LEN` at
            // the other module's size and the first load trapped OOB.  Rebuild
            // *every* published global from this module's authoritative state
            // here, after the loop, so the ctx snapshot `spawn` takes right
            // after always reflects this module regardless of interleaved
            // restores (this mirrors the init block above).
            unsafe {
                for abs in self.import_count..(self.import_count + self.body_count) {
                    crate::jit::JIT_FN_TABLE[abs] = match self.jit_fns[abs] {
                        Some(f) => f as usize,
                        None    => 0,
                    };
                }
                for i in 0..self.import_count.min(crate::jit::JIT_TABLE_SIZE) {
                    crate::jit::JIT_HOST_FN_TABLE[i] = match self.host_fns[i] {
                        Some(hf) => hf as usize,
                        None     => 0,
                    };
                }
                crate::jit::compile::JIT_MEM_LEN       = mem_len;
                crate::jit::compile::JIT_CURRENT_PAGES = self.current_pages as u64;
                crate::jit::compile::JIT_MAX_PAGES     = self.max_pages as u64;
                let tsz = self.table_size.min(MAX_TABLE);
                crate::jit::compile::JIT_WASM_TABLE[..tsz].copy_from_slice(&self.table[..tsz]);
                crate::jit::compile::JIT_WASM_TABLE_SIZE = tsz as u32;
                let nft = self.all_func_types.len().min(MAX_FUNCS);
                for i in 0..nft {
                    crate::jit::compile::JIT_ALL_FUNC_TYPES[i] = self.all_func_types[i] as u32;
                }
                let ntp = self.type_param_counts.len().min(MAX_TYPES);
                for i in 0..ntp {
                    crate::jit::compile::JIT_TYPE_PARAM_COUNTS[i]  = self.type_param_counts[i]  as u32;
                    crate::jit::compile::JIT_TYPE_RESULT_COUNTS[i] = self.type_result_counts[i] as u32;
                }
            }

            let compiled = self.jit_fns[self.import_count..]
                .iter().filter(|f| f.is_some()).count();
            crate::println!("[jit] compiled {}/{} functions ({} bytes used), table_size={}",
                compiled, self.body_count, crate::jit::jit_used_total(),
                unsafe { crate::jit::compile::JIT_WASM_TABLE_SIZE });
            // Diagnostic: list which defined functions are NOT JIT-compiled and why.
            // Helps spot the silent-no-op call target.
            for bi in 0..self.body_count {
                let abs_idx = self.import_count + bi;
                if self.jit_fns[abs_idx].is_none() {
                    let in_tbl = (0..self.table_size).any(|t| self.table[t] as usize == abs_idx);
                    crate::println!(
                        "[jit] uncompiled abs={} bi={} reason=compile_failed in_table={}",
                        abs_idx, bi, in_tbl,
                    );
                }
            }
            // Print rejection breakdown.
            #[allow(static_mut_refs)]
            unsafe {
                use crate::jit::compile::*;
                if JIT_REJECT_MULTIRET > 0 {
                    crate::println!("[jit] reject multiret={}",  JIT_REJECT_MULTIRET);
                }
                // Commented out with the counters in jit/compile.rs.
                // if JIT_REJECT_CALL_INDIRECT > 0 {
                //     crate::println!("[jit] reject call_indirect={}", JIT_REJECT_CALL_INDIRECT);
                // }
                // if JIT_REJECT_FWD_CALL > 0 {
                //     crate::println!("[jit] reject fwd_call={}", JIT_REJECT_FWD_CALL);
                // }
                if JIT_REJECT_TOO_MANY_LOCALS > 0 {
                    crate::println!("[jit] reject too_many_locals={}", JIT_REJECT_TOO_MANY_LOCALS);
                }
                if JIT_REJECT_NO_CPU_FEATURE > 0 {
                    crate::println!("[jit] reject no_cpu_feature={}", JIT_REJECT_NO_CPU_FEATURE);
                }
                let ops = &JIT_REJECT_OPS;
                if ops.iter().any(|&c| c > 0) {
                    crate::print!("[jit] reject opcodes:");
                    for (op, &count) in ops.iter().enumerate() {
                        if count > 0 { crate::print!(" 0x{:02X}({})", op, count); }
                    }
                    crate::println!("");
                }
            }
        }
    }

    /// Shadow-mode helper: run `callee_body` through the interpreter and return
    /// its result for comparison with the JIT result.
    ///
    /// Pushes `params` onto the value stack, executes the function, and pops
    /// the result.  Any interpreter error returns `None` (shadow check skipped).
    ///
    /// Only compiled in when the `jit_shadow` feature is enabled.
    #[cfg(feature = "jit_shadow")]
    fn run_shadow(&mut self, callee_body: usize, params: &[i64], n_results: usize) -> Option<i64> {
        // Stop run() as soon as the callee's frame exits — do not continue the
        // caller's frame.  We do this by setting shadow_stop_fdepth to the
        // current depth; run() exits when fdepth drops back to that value.
        let saved_stop  = self.shadow_stop_fdepth;
        let saved_vsp   = self.vsp;
        self.shadow_stop_fdepth = self.fdepth;

        for &p in params {
            if self.v_push(p).is_err() {
                self.shadow_stop_fdepth = saved_stop;
                self.vsp = saved_vsp;
                return None;
            }
        }
        if self.push_frame(callee_body).is_err() {
            self.shadow_stop_fdepth = saved_stop;
            self.vsp = saved_vsp;
            return None;
        }
                                let run_result = self.run();
                                self.shadow_stop_fdepth = saved_stop;
                                if let Err(e) = run_result {
                                    if e == InterpError::Unreachable {
                                        // JIT treats unreachable as returning 0.
                                        self.vsp = saved_vsp;
                                        return Some(0);
                                    }
                                    self.vsp = saved_vsp;
                                    return None;
                                }
        if n_results > 0 && self.vsp > saved_vsp {
            let result = self.vstack[self.vsp - 1];
            self.vsp -= 1; // consume shadow result, restoring vsp to saved_vsp
            Some(result)
        } else {
            self.vsp = saved_vsp;
            Some(0)
        }
    }

    #[allow(dead_code)]
    pub fn top_i32(&self) -> Option<i32> {
        if self.vsp > 0 { Some(self.vstack[self.vsp - 1] as i32) } else { None }
    }

    /// Return the top-of-stack value (`i64`) without popping, or `None` if
    /// the stack is empty.  Used by the engine to read function return values.
    pub fn top(&self) -> Option<i64> {
        if self.vsp > 0 { Some(self.vstack[self.vsp - 1]) } else { None }
    }

    // ── Internal helpers ──────────────────────────────────────────────────────

    fn push_frame(&mut self, body_idx: usize) -> Result<(), InterpError> {
        if self.fdepth >= CALL_DEPTH { return Err(InterpError::CallStackOverflow); }

        let type_idx     = self.func_type_indices[body_idx];
        let param_count  = if type_idx < self.type_count { self.type_param_counts[type_idx]  } else { 0 };
        let result_count = if type_idx < self.type_count { self.type_result_counts[type_idx] } else { 0 };
        let decl_count   = self.local_counts[body_idx];
        let total        = param_count + decl_count;
        if total > MAX_LOCALS { return Err(InterpError::TooManyLocals); }

        let mut frame = Frame {
            body_idx, pc: 0,
            locals: [0i64; MAX_LOCALS], local_count: total,
            ctrl_base: self.ctrl_depth,
            vsp_base: 0,  // filled in below after params are popped
            result_count,
        };
        for i in (0..param_count).rev() {
            frame.locals[i] = self.v_pop()?;
        }
        frame.vsp_base = self.vsp; // stack base for this frame's results
        self.frames[self.fdepth] = frame;
        self.fdepth += 1;
        Ok(())
    }

    #[inline(always)]
    fn v_push(&mut self, v: i64) -> Result<(), InterpError> {
        if self.vsp >= STACK_DEPTH { return Err(InterpError::StackOverflow); }
        self.vstack[self.vsp] = v;
        self.vsp += 1;
        Ok(())
    }

    /// Pop the top value from the value stack.
    ///
    /// Returns [`InterpError::StackUnderflow`] if the stack is empty.
    #[inline(always)]
    pub fn v_pop(&mut self) -> Result<i64, InterpError> {
        if self.vsp == 0 { return Err(InterpError::StackUnderflow); }
        self.vsp -= 1;
        Ok(self.vstack[self.vsp])
    }

    /// O(1) hash-table lookup for the pre-computed `(end_pc, else_pc)` of the
    /// block/loop/if whose body starts at `scan_start` in body `body_idx`.
    ///
    /// Returns `None` only if the entry is absent (table overflow at init time,
    /// or malformed code).  Callers fall back to `scan_block_end` in that case.
    #[inline(always)]
    fn jump_lookup(&self, body_idx: usize, scan_start: usize) -> Option<(usize, usize)> {
        let mut i = jump_hash(body_idx, scan_start);
        loop {
            let s = &self.jump_table[i];
            if s.key_body == u16::MAX { return None; }
            if s.key_body as usize == body_idx && s.key_pc as usize == scan_start {
                let else_pc = if s.else_pc == u32::MAX { NO_ELSE } else { s.else_pc as usize };
                return Some((s.end_pc as usize, else_pc));
            }
            i = (i + 1) & (JUMP_SLOTS - 1);
        }
    }

    fn ctrl_push(&mut self, cf: CtrlFrame) -> Result<(), InterpError> {
        if self.ctrl_depth >= MAX_CTRL_DEPTH { return Err(InterpError::CtrlStackOverflow); }
        self.ctrl[self.ctrl_depth] = cf;
        self.ctrl_depth += 1;
        Ok(())
    }

    // ── Main dispatch loop ─────────────────────────────────────────────────────
    fn run(&mut self) -> Result<(), InterpError> {
        // Pre-compute active memory bytes once; updated only on memory.grow.
        let mut active_mem = self.current_pages as usize * PAGE_SIZE;

        macro_rules! oob_trap {
            ($ea:expr, $size:expr) => {{
                // `fdepth` is read inline in the format args: the test harness's
                // `crate::println!` stub (wasm-test/src/lib.rs) drops its
                // arguments outside `cfg(test)`, so a local used *only* there
                // (a `let fi = …` binding) warns as unused in that build.
                crate::println!("[interp] OOB: fn={} pc={} ea=0x{:x} size={} active=0x{:x}",
                    self.frames[self.fdepth.saturating_sub(1)].body_idx,
                    self.frames[self.fdepth.saturating_sub(1)].pc,
                    $ea, $size, active_mem);
                return Err(InterpError::MemOutOfBounds);
            }};
        }

        'outer: while self.fdepth > self.shadow_stop_fdepth {
            // Disabled with the `yield_requested` field: no code path sets it.
            // if self.yield_requested {
            //     self.yield_requested = false;
            //     return Err(InterpError::Yielded);
            // }

            // Hoist frame fields into locals — avoids repeated array indexing
            // through the hot loop.  Written back at the end of each iteration
            // (or before any operation that changes the frame stack).
            let fi       = self.fdepth - 1;
            let body_idx = self.frames[fi].body_idx;
            let body     = self.bodies[body_idx];
            let mut pc   = self.frames[fi].pc;

            if pc >= body.len() {
                // Implicit return at end of body.
                do_return(self);
                continue 'outer;
            }

            let opcode = body[pc];
            #[cfg(feature = "jit_shadow")]
            unsafe {
                if SHADOW_TRACE_FN19 && SHADOW_TRACE_COUNT < 200 {
                    let top = if self.vsp > 0 { self.vstack[self.vsp - 1] } else { i64::MIN };
                    crate::println!("[fn19/trace] body={} pc={} op=0x{:02x} vsp={} top={} l0={} l1={} l3={}",
                        body_idx, pc, opcode, self.vsp, top,
                        self.frames[fi].locals[0], self.frames[fi].locals[1], self.frames[fi].locals[3]);
                    SHADOW_TRACE_COUNT += 1;
                }
            }
            pc += 1; // advance past opcode byte (local only; written back below)
            unsafe { OPCODE_COUNT = OPCODE_COUNT.wrapping_add(1); }

            match opcode {

                // ── nop / unreachable ─────────────────────────────────────────
                opcode::OP_NOP => {}
                opcode::OP_UNREACHABLE => return Err(InterpError::Unreachable),

                // ── block <blocktype> ─────────────────────────────────────────
                opcode::OP_BLOCK => {
                    // Skip blocktype (single byte in MVP).
                    let pc_body = pc + 1;
                    pc = pc_body;
                    let (end_pc, _) = self.jump_lookup(body_idx, pc_body)
                        .or_else(|| scan_block_end(body, pc_body))
                        .ok_or(InterpError::MalformedCode)?;
                    self.ctrl_push(CtrlFrame {
                        kind: BlockKind::Block,
                        pc_start: pc_body, end_pc,
                    })?;
                }

                // ── loop <blocktype> ─────────────────────────────────────────
                opcode::OP_LOOP => {
                    let pc_body = pc + 1;
                    pc = pc_body;
                    let (end_pc, _) = self.jump_lookup(body_idx, pc_body)
                        .or_else(|| scan_block_end(body, pc_body))
                        .ok_or(InterpError::MalformedCode)?;
                    self.ctrl_push(CtrlFrame {
                        kind: BlockKind::Loop,
                        pc_start: pc_body, end_pc,
                    })?;
                }

                // ── if <blocktype> ────────────────────────────────────────────
                opcode::OP_IF => {
                    let pc_body = pc + 1; // after blocktype
                    pc = pc_body;
                    let (end_pc, else_pc) = self.jump_lookup(body_idx, pc_body)
                        .or_else(|| scan_block_end(body, pc_body))
                        .ok_or(InterpError::MalformedCode)?;
                    let cond = self.v_pop()?;
                    if cond != 0 {
                        // Enter then-branch.
                        self.ctrl_push(CtrlFrame {
                            kind: BlockKind::If,
                            pc_start: pc_body, end_pc,
                        })?;
                    } else if else_pc != NO_ELSE {
                        // Condition false, has else: jump to else body.
                        self.ctrl_push(CtrlFrame {
                            kind: BlockKind::If,
                            pc_start: pc_body, end_pc,
                        })?;
                        pc = else_pc + 1;
                    } else {
                        // Condition false, no else: skip to after end.
                        pc = end_pc + 1;
                    }
                }

                // ── else ──────────────────────────────────────────────────────
                opcode::OP_ELSE => {
                    // Reached end of then-branch; jump past the else block.
                    let end_pc = self.ctrl[self.ctrl_depth - 1].end_pc;
                    self.ctrl_depth -= 1; // pop the if ctrl frame
                    pc = end_pc + 1;
                }

                // ── end ───────────────────────────────────────────────────────
                opcode::OP_END => {
                    if self.ctrl_depth > self.frames[fi].ctrl_base {
                        // End of a block/loop/if.
                        self.ctrl_depth -= 1;
                    } else {
                        // End of function body — treat as implicit return.
                        do_return(self);
                        continue 'outer;
                    }
                }

                // ── br <labelidx> ─────────────────────────────────────────────
                opcode::OP_BR => {
                    let (n, consumed) = read_u32_leb128(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    self.frames[fi].pc = pc;
                    do_br(self, n as usize)?;
                    continue 'outer;
                }

                // ── br_if <labelidx> ──────────────────────────────────────────
                opcode::OP_BR_IF => {
                    let (n, consumed) = read_u32_leb128(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let cond = self.v_pop()?;
                    if cond != 0 {
                        self.frames[fi].pc = pc;
                        do_br(self, n as usize)?;
                        continue 'outer;
                    }
                    // cond == 0: fall through with updated pc
                }

                // ── br_table <count> <labels…> <default> ──────────────────────
                opcode::OP_BR_TABLE => {
                    let (count, n) = read_u32_leb128(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    let i = self.v_pop()? as u32;
                    // Walk labels to find target and compute end position.
                    let mut pos = pc + n;
                    let mut target_label = 0u32;
                    for k in 0..=count {
                        let (label, ln) = read_u32_leb128(&body[pos..])
                            .ok_or(InterpError::MalformedCode)?;
                        if k == (if i < count { i } else { count }) {
                            target_label = label;
                        }
                        pos += ln;
                    }
                    self.frames[fi].pc = pos;
                    do_br(self, target_label as usize)?;
                    continue 'outer;
                }

                // ── return ────────────────────────────────────────────────────
                opcode::OP_RETURN => {
                    do_return(self);
                    continue 'outer;
                }

                // ── drop / select ─────────────────────────────────────────────
                opcode::OP_DROP => { self.v_pop()?; }
                opcode::OP_SELECT => {
                    let cond = self.v_pop()?;
                    let b    = self.v_pop()?;
                    let a    = self.v_pop()?;
                    self.v_push(if cond != 0 { a } else { b })?;
                }

                // ── local.get/set/tee ─────────────────────────────────────────
                opcode::OP_LOCAL_GET => {
                    let (idx, consumed) = read_u32_leb128(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let idx = idx as usize;
                    if idx >= self.frames[fi].local_count { return Err(InterpError::LocalIndexOutOfRange); }
                    let val = self.frames[fi].locals[idx];
                    self.v_push(val)?;
                }
                opcode::OP_LOCAL_SET => {
                    let (idx, consumed) = read_u32_leb128(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let idx = idx as usize;
                    if idx >= self.frames[fi].local_count { return Err(InterpError::LocalIndexOutOfRange); }
                    let val = self.v_pop()?;
                    self.frames[fi].locals[idx] = val;
                }
                opcode::OP_LOCAL_TEE => {
                    let (idx, consumed) = read_u32_leb128(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let idx = idx as usize;
                    if idx >= self.frames[fi].local_count { return Err(InterpError::LocalIndexOutOfRange); }
                    if self.vsp == 0 { return Err(InterpError::StackUnderflow); }
                    let val = self.vstack[self.vsp - 1];
                    self.frames[fi].locals[idx] = val;
                }

                // ── global.get / global.set ───────────────────────────────────
                opcode::OP_GLOBAL_GET => {
                    let (idx, consumed) = read_u32_leb128(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let idx = idx as usize;
                    if idx >= self.global_count { return Err(InterpError::GlobalIndexOutOfRange); }
                    let val = self.globals[idx];
                    self.v_push(val)?;
                }
                opcode::OP_GLOBAL_SET => {
                    let (idx, consumed) = read_u32_leb128(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let idx = idx as usize;
                    if idx >= self.global_count { return Err(InterpError::GlobalIndexOutOfRange); }
                    if !self.global_mutable[idx] { return Err(InterpError::GlobalImmutable); }
                    self.globals[idx] = self.v_pop()?;
                }

                // ── memory loads ──────────────────────────────────────────────
                opcode::OP_I32_LOAD => {
                    let (offset, consumed) = read_memarg(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 4 > active_mem { oob_trap!(ea, 0); }
                    let val = i32::from_le_bytes([
                        self.mem[ea], self.mem[ea+1], self.mem[ea+2], self.mem[ea+3],
                    ]);
                    self.v_push(val as i64)?;
                }
                opcode::OP_I32_LOAD8_U => {
                    let (offset, consumed) = read_memarg(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea >= active_mem { oob_trap!(ea, 0); }
                    self.v_push(self.mem[ea] as i64)?;
                }
                opcode::OP_I64_LOAD => {
                    let (offset, consumed) = read_memarg(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 8 > active_mem { oob_trap!(ea, 0); }
                    let val = i64::from_le_bytes([
                        self.mem[ea], self.mem[ea+1], self.mem[ea+2], self.mem[ea+3],
                        self.mem[ea+4], self.mem[ea+5], self.mem[ea+6], self.mem[ea+7],
                    ]);
                    self.v_push(val)?;
                }

                // f32.load (0x2A) — load 4 bytes as f32 bits
                0x2A => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 4 > active_mem { oob_trap!(ea, 0); }
                    let bits = u32::from_le_bytes([self.mem[ea], self.mem[ea+1], self.mem[ea+2], self.mem[ea+3]]);
                    self.v_push(bits as i64)?;
                }
                // f64.load (0x2B) — load 8 bytes as f64 bits
                0x2B => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 8 > active_mem { oob_trap!(ea, 0); }
                    let bits = u64::from_le_bytes([
                        self.mem[ea], self.mem[ea+1], self.mem[ea+2], self.mem[ea+3],
                        self.mem[ea+4], self.mem[ea+5], self.mem[ea+6], self.mem[ea+7],
                    ]);
                    self.v_push(bits as i64)?;
                }
                // narrow loads
                opcode::OP_I32_LOAD8_S => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea >= active_mem { oob_trap!(ea, 0); }
                    self.v_push(self.mem[ea] as i8 as i32 as i64)?;
                }
                opcode::OP_I32_LOAD16_S => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 2 > active_mem { oob_trap!(ea, 0); }
                    let v = i16::from_le_bytes([self.mem[ea], self.mem[ea+1]]);
                    self.v_push(v as i32 as i64)?;
                }
                opcode::OP_I32_LOAD16_U => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 2 > active_mem { oob_trap!(ea, 0); }
                    let v = u16::from_le_bytes([self.mem[ea], self.mem[ea+1]]);
                    self.v_push(v as i64)?;
                }
                opcode::OP_I64_LOAD8_S => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea >= active_mem { oob_trap!(ea, 0); }
                    self.v_push(self.mem[ea] as i8 as i64)?;
                }
                opcode::OP_I64_LOAD8_U => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea >= active_mem { oob_trap!(ea, 0); }
                    self.v_push(self.mem[ea] as i64)?;
                }
                opcode::OP_I64_LOAD16_S => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 2 > active_mem { oob_trap!(ea, 0); }
                    let v = i16::from_le_bytes([self.mem[ea], self.mem[ea+1]]);
                    self.v_push(v as i64)?;
                }
                opcode::OP_I64_LOAD16_U => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 2 > active_mem { oob_trap!(ea, 0); }
                    let v = u16::from_le_bytes([self.mem[ea], self.mem[ea+1]]);
                    self.v_push(v as i64)?;
                }
                opcode::OP_I64_LOAD32_S => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 4 > active_mem { oob_trap!(ea, 0); }
                    let v = i32::from_le_bytes([self.mem[ea], self.mem[ea+1], self.mem[ea+2], self.mem[ea+3]]);
                    self.v_push(v as i64)?;
                }
                opcode::OP_I64_LOAD32_U => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 4 > active_mem { oob_trap!(ea, 0); }
                    let v = u32::from_le_bytes([self.mem[ea], self.mem[ea+1], self.mem[ea+2], self.mem[ea+3]]);
                    self.v_push(v as i64)?;
                }

                // ── memory stores ─────────────────────────────────────────────
                opcode::OP_I32_STORE => {
                    let (offset, consumed) = read_memarg(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let val  = self.v_pop()? as i32;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 4 > active_mem { oob_trap!(ea, 0); }
                    self.mem[ea..ea+4].copy_from_slice(&val.to_le_bytes());
                }
                opcode::OP_I32_STORE8 => {
                    let (offset, consumed) = read_memarg(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let val  = self.v_pop()? as u8;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea >= active_mem { oob_trap!(ea, 0); }
                    self.mem[ea] = val;
                }
                opcode::OP_I64_STORE => {
                    let (offset, consumed) = read_memarg(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let val  = self.v_pop()?;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 8 > active_mem { oob_trap!(ea, 0); }
                    self.mem[ea..ea+8].copy_from_slice(&val.to_le_bytes());
                }
                // f32.store (0x38) — store 4 bytes of f32 bits
                0x38 => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let val  = self.v_pop()? as u32;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 4 > active_mem { oob_trap!(ea, 0); }
                    self.mem[ea..ea+4].copy_from_slice(&val.to_le_bytes());
                }
                // f64.store (0x39) — store 8 bytes of f64 bits
                0x39 => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let val  = self.v_pop()? as u64;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 8 > active_mem { oob_trap!(ea, 0); }
                    self.mem[ea..ea+8].copy_from_slice(&val.to_le_bytes());
                }
                // narrow stores
                opcode::OP_I32_STORE16 => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let val  = self.v_pop()? as u16;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 2 > active_mem { oob_trap!(ea, 0); }
                    self.mem[ea..ea+2].copy_from_slice(&val.to_le_bytes());
                }
                opcode::OP_I64_STORE8 => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let val  = self.v_pop()? as u8;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea >= active_mem { oob_trap!(ea, 0); }
                    self.mem[ea] = val;
                }
                opcode::OP_I64_STORE16 => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let val  = self.v_pop()? as u16;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 2 > active_mem { oob_trap!(ea, 0); }
                    self.mem[ea..ea+2].copy_from_slice(&val.to_le_bytes());
                }
                opcode::OP_I64_STORE32 => {
                    let (offset, consumed) = read_memarg(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let val  = self.v_pop()? as u32;
                    let addr = self.v_pop()? as u32 as usize;
                    let ea   = addr.wrapping_add(offset as usize);
                    if ea + 4 > active_mem { oob_trap!(ea, 0); }
                    self.mem[ea..ea+4].copy_from_slice(&val.to_le_bytes());
                }

                // ── memory.size / memory.grow ─────────────────────────────────
                opcode::OP_MEMORY_SIZE => {
                    pc += 1; // skip reserved 0x00 byte
                    self.v_push(self.current_pages as i64)?;
                }
                opcode::OP_MEMORY_GROW => {
                    pc += 1; // skip reserved 0x00 byte
                    let delta = self.v_pop()? as u32;
                    let old   = self.current_pages;
                    if old.saturating_add(delta) <= self.max_pages {
                        let old_bytes = old as usize * PAGE_SIZE;
                        let new_bytes = (old + delta) as usize * PAGE_SIZE;
                        self.mem[old_bytes..new_bytes].fill(0);
                        self.current_pages = old + delta;
                        active_mem = self.current_pages as usize * PAGE_SIZE; // update cache
                        #[cfg(feature = "kernel_jit")]
                        unsafe {
                            crate::jit::compile::JIT_CURRENT_PAGES = self.current_pages as u64;
                            crate::jit::compile::JIT_MEM_LEN       = active_mem;
                        }
                        self.v_push(old as i64)?;
                    } else {
                        self.v_push(-1i64)?;
                    }
                }

                // ── i32.const / i64.const ────────────────────────────────────
                opcode::OP_I32_CONST => {
                    let (val, consumed) = read_i32_leb128(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    self.v_push(val as i64)?;
                }
                opcode::OP_I64_CONST => {
                    let (val, consumed) = read_i64_leb128(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    self.v_push(val)?;
                }

                // ── i32 comparisons ───────────────────────────────────────────
                opcode::OP_I32_EQZ  => { let a = self.v_pop()? as i32; self.v_push(if a == 0 { 1 } else { 0 })?; }
                opcode::OP_I32_EQ   => { let b = self.v_pop()? as i32; let a = self.v_pop()? as i32; self.v_push(if a == b { 1 } else { 0 })?; }
                opcode::OP_I32_NE   => { let b = self.v_pop()? as i32; let a = self.v_pop()? as i32; self.v_push(if a != b { 1 } else { 0 })?; }
                opcode::OP_I32_LT_S => { let b = self.v_pop()? as i32; let a = self.v_pop()? as i32; self.v_push(if a <  b { 1 } else { 0 })?; }
                opcode::OP_I32_LT_U => { let b = self.v_pop()? as u32; let a = self.v_pop()? as u32; self.v_push(if a <  b { 1 } else { 0 })?; }
                opcode::OP_I32_GT_S => { let b = self.v_pop()? as i32; let a = self.v_pop()? as i32; self.v_push(if a >  b { 1 } else { 0 })?; }
                opcode::OP_I32_GT_U => { let b = self.v_pop()? as u32; let a = self.v_pop()? as u32; self.v_push(if a >  b { 1 } else { 0 })?; }
                opcode::OP_I32_LE_S => { let b = self.v_pop()? as i32; let a = self.v_pop()? as i32; self.v_push(if a <= b { 1 } else { 0 })?; }
                opcode::OP_I32_LE_U => { let b = self.v_pop()? as u32; let a = self.v_pop()? as u32; self.v_push(if a <= b { 1 } else { 0 })?; }
                opcode::OP_I32_GE_S => { let b = self.v_pop()? as i32; let a = self.v_pop()? as i32; self.v_push(if a >= b { 1 } else { 0 })?; }
                opcode::OP_I32_GE_U => { let b = self.v_pop()? as u32; let a = self.v_pop()? as u32; self.v_push(if a >= b { 1 } else { 0 })?; }

                // ── i64 comparisons ───────────────────────────────────────────
                opcode::OP_I64_EQZ  => { let a = self.v_pop()?; self.v_push(if a == 0 { 1 } else { 0 })?; }
                opcode::OP_I64_EQ   => { let b = self.v_pop()?; let a = self.v_pop()?; self.v_push(if a == b { 1 } else { 0 })?; }
                opcode::OP_I64_NE   => { let b = self.v_pop()?; let a = self.v_pop()?; self.v_push(if a != b { 1 } else { 0 })?; }
                opcode::OP_I64_LT_S => { let b = self.v_pop()?; let a = self.v_pop()?; self.v_push(if a <  b { 1 } else { 0 })?; }
                opcode::OP_I64_LT_U => { let b = self.v_pop()? as u64; let a = self.v_pop()? as u64; self.v_push(if a <  b { 1 } else { 0 })?; }
                opcode::OP_I64_GT_S => { let b = self.v_pop()?; let a = self.v_pop()?; self.v_push(if a >  b { 1 } else { 0 })?; }
                opcode::OP_I64_GT_U => { let b = self.v_pop()? as u64; let a = self.v_pop()? as u64; self.v_push(if a >  b { 1 } else { 0 })?; }
                opcode::OP_I64_LE_S => { let b = self.v_pop()?; let a = self.v_pop()?; self.v_push(if a <= b { 1 } else { 0 })?; }
                opcode::OP_I64_LE_U => { let b = self.v_pop()? as u64; let a = self.v_pop()? as u64; self.v_push(if a <= b { 1 } else { 0 })?; }
                opcode::OP_I64_GE_S => { let b = self.v_pop()?; let a = self.v_pop()?; self.v_push(if a >= b { 1 } else { 0 })?; }
                opcode::OP_I64_GE_U => { let b = self.v_pop()? as u64; let a = self.v_pop()? as u64; self.v_push(if a >= b { 1 } else { 0 })?; }

                // ── i32 arithmetic ────────────────────────────────────────────
                opcode::OP_I32_CLZ    => { let a = self.v_pop()? as i32; self.v_push((a as u32).leading_zeros() as i64)?; }
                opcode::OP_I32_CTZ    => { let a = self.v_pop()? as i32; self.v_push((a as u32).trailing_zeros() as i64)?; }
                opcode::OP_I32_POPCNT => { let a = self.v_pop()? as i32; self.v_push((a as u32).count_ones() as i64)?; }
                opcode::OP_I32_ADD    => { let b = self.v_pop()? as i32; let a = self.v_pop()? as i32; self.v_push(a.wrapping_add(b) as i64)?; }
                opcode::OP_I32_SUB    => { let b = self.v_pop()? as i32; let a = self.v_pop()? as i32; self.v_push(a.wrapping_sub(b) as i64)?; }
                opcode::OP_I32_MUL    => { let b = self.v_pop()? as i32; let a = self.v_pop()? as i32; self.v_push(a.wrapping_mul(b) as i64)?; }
                opcode::OP_I32_DIV_S  => {
                    let b = self.v_pop()? as i32; let a = self.v_pop()? as i32;
                    if b == 0 { return Err(InterpError::DivisionByZero); }
                    self.v_push(a.wrapping_div(b) as i64)?;
                }
                opcode::OP_I32_DIV_U  => {
                    let b = self.v_pop()? as u32; let a = self.v_pop()? as u32;
                    if b == 0 { return Err(InterpError::DivisionByZero); }
                    self.v_push((a / b) as i64)?;
                }
                opcode::OP_I32_REM_S  => {
                    let b = self.v_pop()? as i32; let a = self.v_pop()? as i32;
                    if b == 0 { return Err(InterpError::DivisionByZero); }
                    self.v_push(a.wrapping_rem(b) as i64)?;
                }
                opcode::OP_I32_REM_U  => {
                    let b = self.v_pop()? as u32; let a = self.v_pop()? as u32;
                    if b == 0 { return Err(InterpError::DivisionByZero); }
                    self.v_push((a % b) as i64)?;
                }
                opcode::OP_I32_AND    => {
                    let b = self.v_pop()? as i32;
                    let a = self.v_pop()? as i32;
                    let r = a & b;
                    #[cfg(feature = "jit_shadow")]
                    unsafe {
                        if SHADOW_TRACE_FN19 {
                            crate::println!("[AND] a={} b={} r={}  vsp={} body={} pc={}",
                                a, b, r, self.vsp, body_idx, pc);
                        }
                    }
                    self.v_push(r as i64)?;
                }
                opcode::OP_I32_OR     => { let b = self.v_pop()? as i32; let a = self.v_pop()? as i32; self.v_push((a | b) as i64)?; }
                opcode::OP_I32_XOR    => { let b = self.v_pop()? as i32; let a = self.v_pop()? as i32; self.v_push((a ^ b) as i64)?; }
                opcode::OP_I32_SHL    => { let b = self.v_pop()? as u32; let a = self.v_pop()? as i32; self.v_push(a.wrapping_shl(b & 31) as i64)?; }
                opcode::OP_I32_SHR_S  => { let b = self.v_pop()? as u32; let a = self.v_pop()? as i32; self.v_push(a.wrapping_shr(b & 31) as i64)?; }
                opcode::OP_I32_SHR_U  => { let b = self.v_pop()? as u32; let a = self.v_pop()? as u32; self.v_push(a.wrapping_shr(b & 31) as i64)?; }
                opcode::OP_I32_ROTL   => { let b = self.v_pop()? as u32; let a = self.v_pop()? as u32; self.v_push(a.rotate_left(b & 31) as i32 as i64)?; }
                opcode::OP_I32_ROTR   => { let b = self.v_pop()? as u32; let a = self.v_pop()? as u32; self.v_push(a.rotate_right(b & 31) as i32 as i64)?; }

                // ── i64 arithmetic ────────────────────────────────────────────
                opcode::OP_I64_CLZ    => { let a = self.v_pop()?; self.v_push((a as u64).leading_zeros() as i64)?; }
                opcode::OP_I64_CTZ    => { let a = self.v_pop()?; self.v_push((a as u64).trailing_zeros() as i64)?; }
                opcode::OP_I64_POPCNT => { let a = self.v_pop()?; self.v_push((a as u64).count_ones() as i64)?; }
                opcode::OP_I64_ADD    => { let b = self.v_pop()?; let a = self.v_pop()?; self.v_push(a.wrapping_add(b))?; }
                opcode::OP_I64_SUB    => { let b = self.v_pop()?; let a = self.v_pop()?; self.v_push(a.wrapping_sub(b))?; }
                opcode::OP_I64_MUL    => { let b = self.v_pop()?; let a = self.v_pop()?; self.v_push(a.wrapping_mul(b))?; }
                opcode::OP_I64_DIV_S  => {
                    let b = self.v_pop()?; let a = self.v_pop()?;
                    if b == 0 { return Err(InterpError::DivisionByZero); }
                    // No MIN/-1 trap.  WASM defines `i64.div_s(INT64_MIN, -1)`
                    // as INT64_MIN (the quotient wraps; it does not trap), and
                    // `wrapping_div` already gives exactly that.  This arm used
                    // to return `DivisionByZero` here, which diverged from the
                    // i32 arms below (which never trapped) and from the JIT,
                    // whose `idiv` would have raised #DE.  See E1 Sprint 1.
                    self.v_push(a.wrapping_div(b))?;
                }
                opcode::OP_I64_DIV_U  => {
                    let b = self.v_pop()? as u64; let a = self.v_pop()? as u64;
                    if b == 0 { return Err(InterpError::DivisionByZero); }
                    self.v_push((a / b) as i64)?;
                }
                opcode::OP_I64_REM_S  => {
                    let b = self.v_pop()?; let a = self.v_pop()?;
                    if b == 0 { return Err(InterpError::DivisionByZero); }
                    self.v_push(a.wrapping_rem(b))?;
                }
                opcode::OP_I64_REM_U  => {
                    let b = self.v_pop()? as u64; let a = self.v_pop()? as u64;
                    if b == 0 { return Err(InterpError::DivisionByZero); }
                    self.v_push((a % b) as i64)?;
                }
                opcode::OP_I64_AND    => { let b = self.v_pop()?; let a = self.v_pop()?; self.v_push(a & b)?; }
                opcode::OP_I64_OR     => { let b = self.v_pop()?; let a = self.v_pop()?; self.v_push(a | b)?; }
                opcode::OP_I64_XOR    => { let b = self.v_pop()?; let a = self.v_pop()?; self.v_push(a ^ b)?; }
                opcode::OP_I64_SHL    => { let b = self.v_pop()? as u64; let a = self.v_pop()?; self.v_push(a.wrapping_shl((b & 63) as u32))?; }
                opcode::OP_I64_SHR_S  => { let b = self.v_pop()? as u64; let a = self.v_pop()?; self.v_push(a.wrapping_shr((b & 63) as u32))?; }
                opcode::OP_I64_SHR_U  => { let b = self.v_pop()? as u64; let a = self.v_pop()? as u64; self.v_push(a.wrapping_shr((b & 63) as u32) as i64)?; }
                opcode::OP_I64_ROTL   => { let b = self.v_pop()? as u64; let a = self.v_pop()? as u64; self.v_push(a.rotate_left((b & 63) as u32) as i64)?; }
                opcode::OP_I64_ROTR   => { let b = self.v_pop()? as u64; let a = self.v_pop()? as u64; self.v_push(a.rotate_right((b & 63) as u32) as i64)?; }

                // ── type conversions ──────────────────────────────────────────
                opcode::OP_I32_WRAP_I64     => { let a = self.v_pop()?; self.v_push(a as i32 as i64)?; }
                opcode::OP_I64_EXTEND_I32_S => { let a = self.v_pop()? as i32; self.v_push(a as i64)?; }
                opcode::OP_I64_EXTEND_I32_U => { let a = self.v_pop()? as u32; self.v_push(a as i64)?; }

                // ── sign-extension (0xC0–0xC4) ────────────────────────────────
                opcode::OP_I32_EXTEND8_S  => { let v = self.v_pop()? as i32; self.v_push((v as i8)  as i32 as i64)?; }
                opcode::OP_I32_EXTEND16_S => { let v = self.v_pop()? as i32; self.v_push((v as i16) as i32 as i64)?; }
                opcode::OP_I64_EXTEND8_S  => { let v = self.v_pop()?;        self.v_push((v as i8)  as i64)?; }
                opcode::OP_I64_EXTEND16_S => { let v = self.v_pop()?;        self.v_push((v as i16) as i64)?; }
                opcode::OP_I64_EXTEND32_S => { let v = self.v_pop()?;        self.v_push((v as i32) as i64)?; }

                // ── f32/f64 constants ─────────────────────────────────────────
                0x43 => { // f32.const — 4-byte LE IEEE 754
                    if pc + 4 > body.len() { return Err(InterpError::MalformedCode); }
                    let bits = u32::from_le_bytes([body[pc], body[pc+1], body[pc+2], body[pc+3]]);
                    pc += 4;
                    self.v_push(bits as i64)?;
                }
                0x44 => { // f64.const — 8-byte LE IEEE 754
                    if pc + 8 > body.len() { return Err(InterpError::MalformedCode); }
                    let bits = u64::from_le_bytes([
                        body[pc], body[pc+1], body[pc+2], body[pc+3],
                        body[pc+4], body[pc+5], body[pc+6], body[pc+7],
                    ]);
                    pc += 8;
                    self.v_push(bits as i64)?;
                }

                // ── f32 comparisons (0x5B–0x60) ───────────────────────────────
                0x5B => { let b = f32::from_bits(self.v_pop()? as u32); let a = f32::from_bits(self.v_pop()? as u32); self.v_push(if a == b { 1 } else { 0 })?; }
                0x5C => { let b = f32::from_bits(self.v_pop()? as u32); let a = f32::from_bits(self.v_pop()? as u32); self.v_push(if a != b { 1 } else { 0 })?; }
                0x5D => { let b = f32::from_bits(self.v_pop()? as u32); let a = f32::from_bits(self.v_pop()? as u32); self.v_push(if a <  b { 1 } else { 0 })?; }
                0x5E => { let b = f32::from_bits(self.v_pop()? as u32); let a = f32::from_bits(self.v_pop()? as u32); self.v_push(if a >  b { 1 } else { 0 })?; }
                0x5F => { let b = f32::from_bits(self.v_pop()? as u32); let a = f32::from_bits(self.v_pop()? as u32); self.v_push(if a <= b { 1 } else { 0 })?; }
                0x60 => { let b = f32::from_bits(self.v_pop()? as u32); let a = f32::from_bits(self.v_pop()? as u32); self.v_push(if a >= b { 1 } else { 0 })?; }

                // ── f64 comparisons (0x61–0x66) ───────────────────────────────
                0x61 => { let b = f64::from_bits(self.v_pop()? as u64); let a = f64::from_bits(self.v_pop()? as u64); self.v_push(if a == b { 1 } else { 0 })?; }
                0x62 => { let b = f64::from_bits(self.v_pop()? as u64); let a = f64::from_bits(self.v_pop()? as u64); self.v_push(if a != b { 1 } else { 0 })?; }
                0x63 => { let b = f64::from_bits(self.v_pop()? as u64); let a = f64::from_bits(self.v_pop()? as u64); self.v_push(if a <  b { 1 } else { 0 })?; }
                0x64 => { let b = f64::from_bits(self.v_pop()? as u64); let a = f64::from_bits(self.v_pop()? as u64); self.v_push(if a >  b { 1 } else { 0 })?; }
                0x65 => { let b = f64::from_bits(self.v_pop()? as u64); let a = f64::from_bits(self.v_pop()? as u64); self.v_push(if a <= b { 1 } else { 0 })?; }
                0x66 => { let b = f64::from_bits(self.v_pop()? as u64); let a = f64::from_bits(self.v_pop()? as u64); self.v_push(if a >= b { 1 } else { 0 })?; }

                // ── f32 arithmetic (0x8B–0x98) ────────────────────────────────
                0x8B => { let a = f32::from_bits(self.v_pop()? as u32); self.v_push(a.abs().to_bits() as i64)?; }
                0x8C => { let a = f32::from_bits(self.v_pop()? as u32); self.v_push((-a).to_bits() as i64)?; }
                0x8D => { let a = f32::from_bits(self.v_pop()? as u32); self.v_push(libm::ceilf(a).to_bits() as i64)?; }
                0x8E => { let a = f32::from_bits(self.v_pop()? as u32); self.v_push(libm::floorf(a).to_bits() as i64)?; }
                0x8F => { let a = f32::from_bits(self.v_pop()? as u32); self.v_push(libm::truncf(a).to_bits() as i64)?; }
                0x90 => { let a = f32::from_bits(self.v_pop()? as u32); self.v_push(libm::rintf(a).to_bits() as i64)?; }
                0x91 => { let a = f32::from_bits(self.v_pop()? as u32); self.v_push(libm::sqrtf(a).to_bits() as i64)?; }
                0x92 => { let b = f32::from_bits(self.v_pop()? as u32); let a = f32::from_bits(self.v_pop()? as u32); self.v_push((a + b).to_bits() as i64)?; }
                0x93 => { let b = f32::from_bits(self.v_pop()? as u32); let a = f32::from_bits(self.v_pop()? as u32); self.v_push((a - b).to_bits() as i64)?; }
                0x94 => { let b = f32::from_bits(self.v_pop()? as u32); let a = f32::from_bits(self.v_pop()? as u32); self.v_push((a * b).to_bits() as i64)?; }
                0x95 => { let b = f32::from_bits(self.v_pop()? as u32); let a = f32::from_bits(self.v_pop()? as u32); self.v_push((a / b).to_bits() as i64)?; }
                0x96 => { let b = f32::from_bits(self.v_pop()? as u32); let a = f32::from_bits(self.v_pop()? as u32); self.v_push(libm::fminf(a, b).to_bits() as i64)?; }
                0x97 => { let b = f32::from_bits(self.v_pop()? as u32); let a = f32::from_bits(self.v_pop()? as u32); self.v_push(libm::fmaxf(a, b).to_bits() as i64)?; }
                0x98 => { let b = f32::from_bits(self.v_pop()? as u32); let a = f32::from_bits(self.v_pop()? as u32); self.v_push(libm::copysignf(a, b).to_bits() as i64)?; }

                // ── f64 arithmetic (0x99–0xA6) ────────────────────────────────
                0x99 => { let a = f64::from_bits(self.v_pop()? as u64); self.v_push(a.abs().to_bits() as i64)?; }
                0x9A => { let a = f64::from_bits(self.v_pop()? as u64); self.v_push((-a).to_bits() as i64)?; }
                0x9B => { let a = f64::from_bits(self.v_pop()? as u64); self.v_push(libm::ceil(a).to_bits() as i64)?; }
                0x9C => { let a = f64::from_bits(self.v_pop()? as u64); self.v_push(libm::floor(a).to_bits() as i64)?; }
                0x9D => { let a = f64::from_bits(self.v_pop()? as u64); self.v_push(libm::trunc(a).to_bits() as i64)?; }
                0x9E => { let a = f64::from_bits(self.v_pop()? as u64); self.v_push(libm::rint(a).to_bits() as i64)?; }
                0x9F => { let a = f64::from_bits(self.v_pop()? as u64); self.v_push(libm::sqrt(a).to_bits() as i64)?; }
                0xA0 => { let b = f64::from_bits(self.v_pop()? as u64); let a = f64::from_bits(self.v_pop()? as u64); self.v_push((a + b).to_bits() as i64)?; }
                0xA1 => { let b = f64::from_bits(self.v_pop()? as u64); let a = f64::from_bits(self.v_pop()? as u64); self.v_push((a - b).to_bits() as i64)?; }
                0xA2 => { let b = f64::from_bits(self.v_pop()? as u64); let a = f64::from_bits(self.v_pop()? as u64); self.v_push((a * b).to_bits() as i64)?; }
                0xA3 => { let b = f64::from_bits(self.v_pop()? as u64); let a = f64::from_bits(self.v_pop()? as u64); self.v_push((a / b).to_bits() as i64)?; }
                0xA4 => { let b = f64::from_bits(self.v_pop()? as u64); let a = f64::from_bits(self.v_pop()? as u64); self.v_push(libm::fmin(a, b).to_bits() as i64)?; }
                0xA5 => { let b = f64::from_bits(self.v_pop()? as u64); let a = f64::from_bits(self.v_pop()? as u64); self.v_push(libm::fmax(a, b).to_bits() as i64)?; }
                0xA6 => { let b = f64::from_bits(self.v_pop()? as u64); let a = f64::from_bits(self.v_pop()? as u64); self.v_push(libm::copysign(a, b).to_bits() as i64)?; }

                // ── float → integer conversions ───────────────────────────────
                0xA8 => { // i32.trunc_f32_s
                    let a = f32::from_bits(self.v_pop()? as u32);
                    if a.is_nan() || a >= 2147483648.0_f32 || a < -2147483648.0_f32 { return Err(InterpError::InvalidConversion); }
                    self.v_push(a as i32 as i64)?;
                }
                0xA9 => { // i32.trunc_f32_u
                    let a = f32::from_bits(self.v_pop()? as u32);
                    if a.is_nan() || a >= 4294967296.0_f32 || a < 0.0_f32 { return Err(InterpError::InvalidConversion); }
                    self.v_push(a as u32 as i64)?;
                }
                0xAA => { // i32.trunc_f64_s
                    let a = f64::from_bits(self.v_pop()? as u64);
                    if a.is_nan() || a >= 2147483648.0_f64 || a < -2147483648.0_f64 { return Err(InterpError::InvalidConversion); }
                    self.v_push(a as i32 as i64)?;
                }
                0xAB => { // i32.trunc_f64_u
                    let a = f64::from_bits(self.v_pop()? as u64);
                    if a.is_nan() || a >= 4294967296.0_f64 || a < 0.0_f64 { return Err(InterpError::InvalidConversion); }
                    self.v_push(a as u32 as i64)?;
                }
                0xAE => { // i64.trunc_f32_s
                    let a = f32::from_bits(self.v_pop()? as u32);
                    if a.is_nan() || a >= 9223372036854775808.0_f32 || a < -9223372036854775808.0_f32 { return Err(InterpError::InvalidConversion); }
                    self.v_push(a as i64)?;
                }
                0xAF => { // i64.trunc_f32_u
                    let a = f32::from_bits(self.v_pop()? as u32);
                    if a.is_nan() || a >= 18446744073709551616.0_f32 || a < 0.0_f32 { return Err(InterpError::InvalidConversion); }
                    self.v_push(a as u64 as i64)?;
                }
                0xB0 => { // i64.trunc_f64_s
                    let a = f64::from_bits(self.v_pop()? as u64);
                    if a.is_nan() || a >= 9223372036854775808.0_f64 || a < -9223372036854775808.0_f64 { return Err(InterpError::InvalidConversion); }
                    self.v_push(a as i64)?;
                }
                0xB1 => { // i64.trunc_f64_u
                    let a = f64::from_bits(self.v_pop()? as u64);
                    if a.is_nan() || a >= 18446744073709551616.0_f64 || a < 0.0_f64 { return Err(InterpError::InvalidConversion); }
                    self.v_push(a as u64 as i64)?;
                }
                // ── integer → float conversions ───────────────────────────────
                0xB2 => { let a = self.v_pop()? as i32; self.v_push((a as f32).to_bits() as i64)?; } // f32.convert_i32_s
                0xB3 => { let a = self.v_pop()? as u32; self.v_push((a as f32).to_bits() as i64)?; } // f32.convert_i32_u
                0xB4 => { let a = self.v_pop()?;        self.v_push((a as f32).to_bits() as i64)?; } // f32.convert_i64_s
                0xB5 => { let a = self.v_pop()? as u64; self.v_push((a as f32).to_bits() as i64)?; } // f32.convert_i64_u
                0xB6 => { let a = f64::from_bits(self.v_pop()? as u64); self.v_push((a as f32).to_bits() as i64)?; } // f32.demote_f64
                0xB7 => { let a = self.v_pop()? as i32; self.v_push((a as f64).to_bits() as i64)?; } // f64.convert_i32_s
                0xB8 => { let a = self.v_pop()? as u32; self.v_push((a as f64).to_bits() as i64)?; } // f64.convert_i32_u
                0xB9 => { let a = self.v_pop()?;        self.v_push((a as f64).to_bits() as i64)?; } // f64.convert_i64_s
                0xBA => { let a = self.v_pop()? as u64; self.v_push((a as f64).to_bits() as i64)?; } // f64.convert_i64_u
                0xBB => { let a = f32::from_bits(self.v_pop()? as u32); self.v_push((a as f64).to_bits() as i64)?; } // f64.promote_f32
                // ── reinterpret ───────────────────────────────────────────────
                // ── reinterpret ───────────────────────────────────────────────
                // A reinterpret changes the slot's *type*, not its bits.  The
                // two 64-bit forms are genuine no-ops.  The two 32-bit forms
                // normalise to the f32 slot convention — low 32 bits,
                // zero-extended — which matters for `f32.reinterpret_i32`: an
                // i32 that came from `i32.const` is **sign**-extended in its
                // slot, so a bare no-op would leave garbage in the upper half
                // and diverge from the JIT (which emits `mov eax, eax`).  Both
                // sides must agree, so this is a mask rather than `{}`.
                0xBC => { let a = self.v_pop()? as u32; self.v_push(a as i64)?; } // i32.reinterpret_f32
                0xBD => {} // i64.reinterpret_f64 — bits already correct, no-op
                0xBE => { let a = self.v_pop()? as u32; self.v_push(a as i64)?; } // f32.reinterpret_i32
                0xBF => {} // f64.reinterpret_i64 — bits already correct, no-op

                // ── saturating trunc (0xFC prefix) ────────────────────────────
                opcode::OP_MISCELLANEOUS_0XFC => {
                    let (sub_op, consumed) = read_u32_leb128(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    match sub_op {
                        0 => { // i32.trunc_sat_f32_s
                            let a = f32::from_bits(self.v_pop()? as u32);
                            let v = if a.is_nan() { 0i32 } else if a >= 2147483648.0_f32 { i32::MAX } else if a < -2147483648.0_f32 { i32::MIN } else { a as i32 };
                            self.v_push(v as i64)?;
                        }
                        1 => { // i32.trunc_sat_f32_u
                            let a = f32::from_bits(self.v_pop()? as u32);
                            let v = if a.is_nan() || a < 0.0 { 0u32 } else if a >= 4294967296.0_f32 { u32::MAX } else { a as u32 };
                            self.v_push(v as i64)?;
                        }
                        2 => { // i32.trunc_sat_f64_s
                            let a = f64::from_bits(self.v_pop()? as u64);
                            let v = if a.is_nan() { 0i32 } else if a >= 2147483648.0_f64 { i32::MAX } else if a < -2147483648.0_f64 { i32::MIN } else { a as i32 };
                            self.v_push(v as i64)?;
                        }
                        3 => { // i32.trunc_sat_f64_u
                            let a = f64::from_bits(self.v_pop()? as u64);
                            let v = if a.is_nan() || a < 0.0 { 0u32 } else if a >= 4294967296.0_f64 { u32::MAX } else { a as u32 };
                            self.v_push(v as i64)?;
                        }
                        4 => { // i64.trunc_sat_f32_s
                            let a = f32::from_bits(self.v_pop()? as u32);
                            let v = if a.is_nan() { 0i64 } else if a >= 9223372036854775808.0_f32 { i64::MAX } else if a < -9223372036854775808.0_f32 { i64::MIN } else { a as i64 };
                            self.v_push(v)?;
                        }
                        5 => { // i64.trunc_sat_f32_u
                            let a = f32::from_bits(self.v_pop()? as u32);
                            let v = if a.is_nan() || a < 0.0 { 0u64 } else if a >= 18446744073709551616.0_f32 { u64::MAX } else { a as u64 };
                            self.v_push(v as i64)?;
                        }
                        6 => { // i64.trunc_sat_f64_s
                            let a = f64::from_bits(self.v_pop()? as u64);
                            let v = if a.is_nan() { 0i64 } else if a >= 9223372036854775808.0_f64 { i64::MAX } else if a < -9223372036854775808.0_f64 { i64::MIN } else { a as i64 };
                            self.v_push(v)?;
                        }
                        7 => { // i64.trunc_sat_f64_u
                            let a = f64::from_bits(self.v_pop()? as u64);
                            let v = if a.is_nan() || a < 0.0 { 0u64 } else if a >= 18446744073709551616.0_f64 { u64::MAX } else { a as u64 };
                            self.v_push(v as i64)?;
                        }
                        // ── bulk-memory ops ───────────────────────────────────────
                        8 => { // memory.init <seg> 0x00
                            let (_seg, n) = read_u32_leb128(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                            pc += n + 1; // skip segment idx + reserved 0x00
                            let count = self.v_pop()? as usize;
                            let _src  = self.v_pop()? as usize;
                            let _dst  = self.v_pop()? as usize;
                            if count != 0 {
                                crate::println!("[wasm] memory.init with count={} not supported", count);
                                return Err(InterpError::UnknownOpcode(opcode::OP_MISCELLANEOUS_0XFC));
                            }
                        }
                        9 => { // data.drop <seg>
                            let (_seg, n) = read_u32_leb128(&body[pc..]).ok_or(InterpError::MalformedCode)?;
                            pc += n;
                        }
                        10 => { // memory.copy 0x00 0x00
                            pc += 2; // skip two reserved 0x00 bytes
                            let n   = self.v_pop()? as usize;
                            let src = self.v_pop()? as usize;
                            let dst = self.v_pop()? as usize;
                            if src.saturating_add(n) > active_mem || dst.saturating_add(n) > active_mem {
                                // `fdepth` read inline: see the `oob_trap!` note —
                                // the test stub drops println args outside cfg(test).
                                crate::println!("[interp] OOB memcpy: fn={} src=0x{:x} dst=0x{:x} n={} active=0x{:x}", self.frames[self.fdepth.saturating_sub(1)].body_idx, src, dst, n, active_mem);
                                return Err(InterpError::MemOutOfBounds);
                            }
                            self.mem.copy_within(src..src + n, dst);
                        }
                        11 => { // memory.fill 0x00
                            pc += 1; // skip reserved 0x00 byte
                            let n   = self.v_pop()? as usize;
                            let val = self.v_pop()? as u8;
                            let dst = self.v_pop()? as usize;
                            if dst.saturating_add(n) > active_mem {
                                // `fdepth` read inline: see the `oob_trap!` note.
                                crate::println!("[interp] OOB memfill: fn={} dst=0x{:x} n={} active=0x{:x}", self.frames[self.fdepth.saturating_sub(1)].body_idx, dst, n, active_mem);
                                return Err(InterpError::MemOutOfBounds);
                            }
                            self.mem[dst..dst + n].fill(val);
                        }
                        sub => {
                            crate::println!("[wasm] unknown 0xFC sub-opcode: 0x{:02X} ({})", sub, sub);
                            let _ = sub;
                            return Err(InterpError::UnknownOpcode(opcode::OP_MISCELLANEOUS_0XFC));
                        }
                    }
                }

                // ── call ──────────────────────────────────────────────────────
                opcode::OP_CALL => {
                    let (callee, consumed) = read_u32_leb128(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += consumed;
                    let callee = callee as usize;
                    if callee < MAX_FUNCS {
                        unsafe { FUNC_CALL_COUNT[callee] = FUNC_CALL_COUNT[callee].saturating_add(1); }
                    }
                    self.frames[fi].pc = pc; // write back before frame change
                    if callee < self.import_count {
                        let host = self.host_fns[callee].ok_or(InterpError::ImportNotFound)?;
                        host(&mut self.vstack, &mut self.vsp, &mut *self.mem)?;
                        // Host fns (e.g. fs_read) may auto-grow visible memory.
                        // Sync the interpreter's page tracking from the shared
                        // JIT counters so subsequent bounds checks see the new size.
                        #[cfg(feature = "kernel_jit")]
                        unsafe {
                            let jit_pages = crate::jit::compile::JIT_CURRENT_PAGES as u32;
                            if jit_pages > self.current_pages {
                                self.current_pages = jit_pages;
                                active_mem = jit_pages as usize * PAGE_SIZE;
                            }
                        }
                    } else {
                        let callee_body = callee - self.import_count;
                        if callee_body >= self.body_count { return Err(InterpError::FuncIndexOutOfRange); }

                        // ── JIT fast path ──────────────────────────────────
                        #[cfg(feature = "kernel_jit")]
                        if let Some(jit_fn) = self.jit_fns[callee] {
                            let type_idx  = self.all_func_types[callee];
                            let n_params  = if type_idx < self.type_count { self.type_param_counts[type_idx]  } else { 0 };
                            let n_results = if type_idx < self.type_count { self.type_result_counts[type_idx] } else { 0 };

                            if self.vsp < n_params { return Err(InterpError::StackUnderflow); }

                            // Pop params from interpreter vstack into locals buffer.
                            // params[0] = first param (bottom), params[n-1] = last param (top).
                            let mut locals = [0i64; MAX_LOCALS];
                            for i in (0..n_params).rev() {
                                locals[i] = self.v_pop()?;
                            }

                            // Record the last interp→JIT call so we can see it in crash output.
                            unsafe {
                                crate::wasm::interp::LAST_JIT_CALLEE    = callee;
                                crate::wasm::interp::LAST_JIT_LOCALS    = locals.as_mut_ptr() as usize;
                            }

                            // Snapshot state before JIT (needed for shadow comparison of
                            // side-effecting functions like malloc that mutate wasm memory).
                            // Snap the ENTIRE backing memory so JIT-grown pages don't leak
                            // into the shadow's view once we "restore" pre-JIT state.
                            #[cfg(feature = "jit_shadow")]
                            let shadow_snap_len = {
                                let len = self.mem.len().min(SHADOW_SNAP_MAX_PAGES * PAGE_SIZE);
                                unsafe {
                                    SHADOW_PRE_MEM[..len].copy_from_slice(&self.mem[..len]);
                                    SHADOW_PRE_GLOB = self.globals;
                                }
                                len
                            };
                            #[cfg(feature = "jit_shadow")]
                            let shadow_pre_pages = self.current_pages;
                            #[cfg(feature = "jit_shadow")]
                            let (shadow_pre_jit_pages, shadow_pre_jit_mem_len) = unsafe {
                                (crate::jit::compile::JIT_CURRENT_PAGES,
                                 crate::jit::compile::JIT_MEM_LEN)
                            };

                            let jit_result = unsafe {
                                jit_fn(
                                    self.mem.as_mut_ptr(),
                                    self.globals.as_mut_ptr(),
                                    locals.as_mut_ptr(),
                                )
                            };

                            #[cfg(feature = "jit_shadow")]
                            {
                                unsafe {
                                    // Save post-JIT state so we can restore it after shadow.
                                    SHADOW_POST_MEM[..shadow_snap_len]
                                        .copy_from_slice(&self.mem[..shadow_snap_len]);
                                    SHADOW_POST_GLOB = self.globals;
                                    // Restore pre-JIT state for the shadow interpreter.
                                    self.mem[..shadow_snap_len]
                                        .copy_from_slice(&SHADOW_PRE_MEM[..shadow_snap_len]);
                                    self.globals = SHADOW_PRE_GLOB;
                                }
                                // Capture post-JIT page counts so shadow's view of memory.size
                                // matches the pre-JIT state, then restore them after.
                                let saved_pages = self.current_pages;
                                let (post_jit_pages, post_jit_mem_len) = unsafe {
                                    (crate::jit::compile::JIT_CURRENT_PAGES,
                                     crate::jit::compile::JIT_MEM_LEN)
                                };
                                self.current_pages = shadow_pre_pages;
                                unsafe {
                                    crate::jit::compile::JIT_CURRENT_PAGES = shadow_pre_jit_pages;
                                    crate::jit::compile::JIT_MEM_LEN       = shadow_pre_jit_mem_len;
                                }

                                // Trace fn19 only when the free-list head is non-zero —
                                // calls with head==0 correctly return 0 in both JIT and interp;
                                // the mismatch only happens when the allocator should succeed.
                                let trace_this = callee == 19
                                    && unsafe { SHADOW_TRACE_COUNT == 0 }
                                    && {
                                        let ea = locals[2] as usize;
                                        ea + 4 <= self.mem.len() && u32::from_le_bytes([
                                            self.mem[ea], self.mem[ea+1],
                                            self.mem[ea+2], self.mem[ea+3],
                                        ]) != 0
                                    };
                                if trace_this {
                                    unsafe { SHADOW_TRACE_FN19 = true; SHADOW_TRACE_COUNT = 0; }
                                }
                                let shadow_result = self.run_shadow(
                                    callee_body, &locals[..n_params], n_results
                                );
                                if trace_this {
                                    unsafe { SHADOW_TRACE_FN19 = false; }
                                }

                                // Restore post-JIT state for correct execution continuation.
                                unsafe {
                                    self.mem[..shadow_snap_len]
                                        .copy_from_slice(&SHADOW_POST_MEM[..shadow_snap_len]);
                                    self.globals = SHADOW_POST_GLOB;
                                    crate::jit::compile::JIT_CURRENT_PAGES = post_jit_pages;
                                    crate::jit::compile::JIT_MEM_LEN       = post_jit_mem_len;
                                }
                                self.current_pages = saved_pages;

                                if let Some(sr) = shadow_result {
                                    if n_results > 0 && sr != jit_result {
                                        crate::println!(
                                            "[jit_shadow] MISMATCH func {}: jit={} interp={}",
                                            callee, jit_result, sr
                                        );
                                        if callee == 19 {
                                            crate::println!(
                                                "[fn19] params: p0={} p1={} p2={}  pre_pages={} post_pages={}",
                                                locals[0], locals[1], locals[2],
                                                shadow_pre_pages, saved_pages
                                            );
                                            crate::println!(
                                                "[fn19] JIT_CURRENT_PAGES pre={} post={}",
                                                shadow_pre_jit_pages, post_jit_pages
                                            );
                                        }
                                    }
                                } else if callee == 19 {
                                    crate::println!("[fn19] shadow returned None (interpreter error)");
                                }
                            }

                            // Check if the JIT function propagated a yield or exit.
                            #[cfg(feature = "kernel_jit")]
                            unsafe {
                                if crate::jit::compile::JIT_YIELDED {
                                    crate::jit::compile::JIT_YIELDED = false;
                                    if crate::jit::compile::JIT_EXITED {
                                        crate::jit::compile::JIT_EXITED = false;
                                        return Err(InterpError::Exited);
                                    }
                                    return Err(InterpError::Yielded);
                                }
                                // Sync active_mem in case the JIT called memory.grow.
                                let jit_pages = crate::jit::compile::JIT_CURRENT_PAGES as u32;
                                if jit_pages > self.current_pages {
                                    self.current_pages = jit_pages;
                                    active_mem = jit_pages as usize * PAGE_SIZE;
                                }
                            }

                            if n_results > 0 {
                                self.v_push(jit_result)?;
                            }
                            continue 'outer;
                        }

                        // ── Interpreter fallback ───────────────────────────
                        #[cfg(feature = "kernel_jit")]
                        unsafe { crate::jit::compile::JIT_MISS_COUNT += 1; }
                        self.push_frame(callee_body)?;
                    }
                    continue 'outer;
                }

                // ── call_indirect <type_idx> <table_idx> ──────────────────────
                opcode::OP_CALL_INDIRECT => {
                    let (expected_type, n1) = read_u32_leb128(&body[pc..])
                        .ok_or(InterpError::MalformedCode)?;
                    let (_table_idx, n2) = read_u32_leb128(&body[pc + n1..])
                        .ok_or(InterpError::MalformedCode)?;
                    pc += n1 + n2;

                    let i = self.v_pop()? as u32 as usize;
                    if i >= self.table_size || self.table[i] == NULL_FUNC {
                        return Err(InterpError::IndirectCallNull);
                    }
                    let callee = self.table[i] as usize;
                    if callee < MAX_FUNCS {
                        unsafe { FUNC_CALL_COUNT[callee] = FUNC_CALL_COUNT[callee].saturating_add(1); }
                    }

                    // Runtime type check.
                    let actual_type = if callee < MAX_FUNCS { self.all_func_types[callee] } else { usize::MAX };
                    if actual_type != expected_type as usize {
                        return Err(InterpError::IndirectCallTypeMismatch);
                    }

                    self.frames[fi].pc = pc; // write back before frame change
                    if callee < self.import_count {
                        let host = self.host_fns[callee].ok_or(InterpError::ImportNotFound)?;
                        host(&mut self.vstack, &mut self.vsp, &mut *self.mem)?;
                        // Host fns (e.g. fs_read) may auto-grow visible memory.
                        // Sync the interpreter's page tracking from the shared
                        // JIT counters so subsequent bounds checks see the new size.
                        #[cfg(feature = "kernel_jit")]
                        unsafe {
                            let jit_pages = crate::jit::compile::JIT_CURRENT_PAGES as u32;
                            if jit_pages > self.current_pages {
                                self.current_pages = jit_pages;
                                active_mem = jit_pages as usize * PAGE_SIZE;
                            }
                        }
                    } else {
                        let callee_body = callee - self.import_count;
                        if callee_body >= self.body_count { return Err(InterpError::FuncIndexOutOfRange); }
                        self.push_frame(callee_body)?;
                    }
                    continue 'outer;
                }

                other => {
                    crate::println!("[wasm] unknown opcode: 0x{:02X} ({})", other, other);
                    return Err(InterpError::UnknownOpcode(other));
                }
            }

            // Write updated pc back to the frame for all non-branching ops.
            self.frames[fi].pc = pc;
        }
        Ok(())
    }
}

// ── br helper (shared by OP_BR and OP_BR_IF) ─────────────────────────────────

/// Collapse the current call frame's stack to exactly result_count values,
/// moving them to sit just above vsp_base, then pop the frame.
fn do_return(interp: &mut Interpreter) {
    let fi           = interp.fdepth - 1;
    let result_count = interp.frames[fi].result_count;
    let vsp_base     = interp.frames[fi].vsp_base;
    // Copy the top result_count values down to vsp_base.
    let src = interp.vsp.saturating_sub(result_count);
    for i in 0..result_count {
        interp.vstack[vsp_base + i] = interp.vstack[src + i];
    }
    interp.vsp        = vsp_base + result_count;
    interp.ctrl_depth = interp.frames[fi].ctrl_base;
    interp.fdepth    -= 1;
}

fn do_br(interp: &mut Interpreter, n: usize) -> Result<(), InterpError> {
    let fi        = interp.fdepth - 1;
    let ctrl_base = interp.frames[fi].ctrl_base;
    let available = interp.ctrl_depth - ctrl_base;

    if n >= available {
        // Branch past function boundary → implicit return.
        do_return(interp);
        return Ok(());
    }

    let target_abs = interp.ctrl_depth - 1 - n;
    let cf = interp.ctrl[target_abs];

    match cf.kind {
        BlockKind::Loop => {
            // Keep the loop frame; jump to loop start.
            interp.ctrl_depth = target_abs + 1;
            interp.frames[fi].pc = cf.pc_start;
        }
        BlockKind::Block | BlockKind::If => {
            // Pop the block/if frame; jump past its end.
            interp.ctrl_depth = target_abs;
            interp.frames[fi].pc = cf.end_pc + 1;
        }
    }
    Ok(())
}

// ── Jump-table helpers ────────────────────────────────────────────────────────

/// Map `(body_idx, scan_start)` to a slot index (power-of-two mask).
#[inline(always)]
fn jump_hash(body_idx: usize, scan_start: usize) -> usize {
    let h = (body_idx as u64).wrapping_mul(2654435761)
        ^ (scan_start as u64).wrapping_mul(2246822519);
    (h ^ (h >> 16)) as usize & (JUMP_SLOTS - 1)
}

/// Insert one entry into the jump table using linear probing.
/// Silently drops if body_idx exceeds u16 range or the table is full.
fn jump_insert(
    table:      &mut [JumpSlot; JUMP_SLOTS],
    body_idx:   usize,
    scan_start: usize,
    end_pc:     usize,
    else_pc:    usize,
) {
    if body_idx >= u16::MAX as usize { return; }
    let mut i = jump_hash(body_idx, scan_start);
    for _ in 0..JUMP_SLOTS {
        if table[i].key_body == u16::MAX {
            table[i] = JumpSlot {
                key_body: body_idx as u16,
                _pad:     0,
                key_pc:   scan_start as u32,
                end_pc:   end_pc as u32,
                else_pc:  if else_pc == NO_ELSE { u32::MAX } else { else_pc as u32 },
            };
            return;
        }
        i = (i + 1) & (JUMP_SLOTS - 1);
    }
    // Table full — entry dropped; dispatch will fall back to scan_block_end.
}

/// Walk one function body and populate the jump table for every block/loop/if
/// found inside it (including nested ones).  Uses the same immediate-skipping
/// rules as `scan_block_end` so raw immediate bytes cannot be mistaken for
/// structural opcodes.
fn pre_scan_body_jumps(
    body:     &[u8],
    body_idx: usize,
    table:    &mut [JumpSlot; JUMP_SLOTS],
) {
    let mut i = 0usize;
    while i < body.len() {
        let op = body[i];
        i += 1;
        match op {
            // Structural opcodes: record jump entry, then continue INSIDE the
            // body so that nested blocks are also recorded in a single pass.
            0x02 | 0x03 | 0x04 => {
                // i now points to the blocktype byte.
                if i >= body.len() { return; }
                let scan_start = i + 1; // first byte of block body
                i += 1; // advance past blocktype
                if let Some((end_pc, else_pc)) = scan_block_end(body, scan_start) {
                    jump_insert(table, body_idx, scan_start, end_pc, else_pc);
                }
                // Do NOT skip to end_pc: continue from scan_start (i) so that
                // nested blocks inside this body are discovered.
            }
            // Single LEB-128 immediate.
            0x0C | 0x0D |            // br, br_if
            0x10 |                   // call
            0x20 | 0x21 | 0x22 |    // local.get/set/tee
            0x23 | 0x24 |            // global.get/set
            0x41 | 0x42 => {         // i32.const, i64.const
                i += skip_leb128(body, i).unwrap_or(0);
            }
            // call_indirect: two LEB-128.
            0x11 => {
                i += skip_leb128(body, i).unwrap_or(0);
                i += skip_leb128(body, i).unwrap_or(0);
            }
            // br_table: count + (count+1) labels.
            0x0E => {
                if let Some((count, n)) = read_u32_leb128(&body[i..]) {
                    i += n;
                    for _ in 0..=count {
                        i += skip_leb128(body, i).unwrap_or(1);
                    }
                } else { return; }
            }
            // Memory load/store: align + offset (two LEB-128).
            0x28..=0x3E => {
                i += skip_leb128(body, i).unwrap_or(0);
                i += skip_leb128(body, i).unwrap_or(0);
            }
            0x3F | 0x40 => { i += 1; } // memory.size/grow: reserved byte
            0x43 => { i += 4; }         // f32.const: 4-byte IEEE literal
            0x44 => { i += 8; }         // f64.const: 8-byte IEEE literal
            // 0xFC prefix (saturating trunc, bulk-memory): sub-opcode LEB128.
            opcode::OP_MISCELLANEOUS_0XFC => { i += skip_leb128(body, i).unwrap_or(0); }
            // All other opcodes: no immediates.
            _ => {}
        }
    }
}

// ── Scan ahead for matching end/else ─────────────────────────────────────────

/// Starting at `start` (right after opcode + blocktype), scan forward to find
/// the matching `end` and optional `else`.  Returns `(end_pc, else_pc)` where
/// both are positions OF the opcode byte.  `else_pc` is `NO_ELSE` if absent.
///
/// Correctly skips all LEB-128 and fixed-width immediates so their bytes are
/// never mistaken for structural opcodes.  Safe because 0x02/0x03/0x04/0x0B
/// all have the high bit clear and therefore can only appear as the *final*
/// byte of a LEB-128 (never as a continuation byte).
fn scan_block_end(body: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut depth    = 1usize;
    let mut i        = start;
    let mut else_pc  = NO_ELSE;

    while i < body.len() {
        let op = body[i];
        i += 1;
        match op {
            // Nested structured blocks — consume blocktype (1 byte MVP).
            0x02 | 0x03 | 0x04 => { i += 1; depth += 1; }
            0x05 => { if depth == 1 { else_pc = i - 1; } }
            0x0B => {
                depth -= 1;
                if depth == 0 { return Some((i - 1, else_pc)); }
            }
            // Single LEB-128 immediate.
            0x0C | 0x0D |            // br, br_if
            0x10 |                   // call
            0x20 | 0x21 | 0x22 |    // local.get/set/tee
            0x23 | 0x24 |            // global.get/set
            0x41 | 0x42 => {         // i32.const, i64.const
                i += skip_leb128(body, i)?;
            }
            // call_indirect: two LEB-128.
            0x11 => {
                i += skip_leb128(body, i)?;
                i += skip_leb128(body, i)?;
            }
            // br_table: count + (count+1) labels.
            0x0E => {
                let (count, n) = read_u32_leb128(&body[i..])?;
                i += n;
                for _ in 0..=count { i += skip_leb128(body, i)?; }
            }
            // Memory instructions: align + offset (two LEB-128).
            0x28..=0x3E => {
                i += skip_leb128(body, i)?;
                i += skip_leb128(body, i)?;
            }
            // memory.size / memory.grow: one reserved byte.
            0x3F | 0x40 => { i += 1; }
            // f32.const: 4 bytes literal.
            0x43 => { i += 4; }
            // f64.const: 8 bytes literal.
            0x44 => { i += 8; }
            // 0xFC prefix (saturating trunc, bulk-memory, etc.): consume sub-opcode.
            // Without this, sub-opcodes 0x02–0x05 would be mis-read as block/loop/if/else.
            opcode::OP_MISCELLANEOUS_0XFC => { i += skip_leb128(body, i)?; }
            // All other opcodes have no immediates.
            _ => {}
        }
    }
    None
}

/// Advance past one LEB-128 value starting at `bytes[start]`.
/// Returns the number of bytes consumed, or None on truncation.
fn skip_leb128(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i]; i += 1;
        if b & 0x80 == 0 { return Some(i - start); }
    }
    None
}

// ── Memory immediate helper ───────────────────────────────────────────────────

fn read_memarg(bytes: &[u8]) -> Option<(u32, usize)> {
    let (_align, n1) = read_u32_leb128(bytes)?;
    let (offset, n2) = read_u32_leb128(&bytes[n1..])?;
    Some((offset, n1 + n2))
}

// ── Section parsers ───────────────────────────────────────────────────────────

fn parse_type_section(
    bytes:      &[u8],
    param_out:  &mut [usize; MAX_TYPES],
    result_out: &mut [usize; MAX_TYPES],
) -> Result<usize, InterpError> {
    let mut cur = 0usize;
    let (count, n) = read_u32_leb128(bytes).ok_or(InterpError::MalformedCode)?;
    cur += n;
    let count = count as usize;
    if count > MAX_TYPES { return Err(InterpError::TooManyTypes); }

    for i in 0..count {
        if cur >= bytes.len() { return Err(InterpError::MalformedCode); }
        cur += 1; // skip 0x60 func-type marker
        let (param_count, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
        cur += n;
        param_out[i] = param_count as usize;
        cur += param_count as usize; // skip param valtypes (1 byte each)
        let (result_count, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
        cur += n;
        result_out[i] = result_count as usize;
        cur += result_count as usize; // skip result valtypes
    }
    Ok(count)
}

fn parse_function_section(bytes: &[u8], out: &mut [usize; MAX_FUNCS]) -> Result<(), InterpError> {
    let mut cur = 0usize;
    let (count, n) = read_u32_leb128(bytes).ok_or(InterpError::MalformedCode)?;
    cur += n;
    let count = count as usize;
    if count > MAX_FUNCS { return Err(InterpError::TooManyFuncs); }

    for i in 0..count {
        let (type_idx, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
        cur += n;
        out[i] = type_idx as usize;
    }
    Ok(())
}

fn parse_code_section<'a>(
    bytes: &'a [u8],
    bodies: &mut [&'a [u8]; MAX_FUNCS],
    local_counts: &mut [usize; MAX_FUNCS],
) -> Result<usize, InterpError> {
    let mut cur = 0usize;
    let (count, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
    cur += n;
    let count = count as usize;
    if count > MAX_FUNCS { return Err(InterpError::TooManyFuncs); }

    for i in 0..count {
        let (body_size, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
        cur += n;
        let entry_start = cur;
        let entry_end   = cur + body_size as usize;
        if entry_end > bytes.len() { return Err(InterpError::MalformedCode); }
        let entry = &bytes[entry_start..entry_end];

        let (local_groups, n) = read_u32_leb128(entry).ok_or(InterpError::MalformedCode)?;
        let mut lc = n;
        let mut total_declared = 0usize;
        for _ in 0..local_groups {
            let (group_count, n) = read_u32_leb128(&entry[lc..]).ok_or(InterpError::MalformedCode)?;
            lc += n + 1;
            total_declared += group_count as usize;
        }
        if lc > entry.len() { return Err(InterpError::MalformedCode); }

        bodies[i]       = &entry[lc..];
        local_counts[i] = total_declared;
        cur = entry_end;
    }
    Ok(count)
}

/// Scan the import section and record the type index for each function import
/// into `out[0..func_import_count]` (skipping table/memory/global imports).
fn parse_import_func_types(bytes: &[u8], out: &mut [usize; MAX_FUNCS]) -> Result<usize, InterpError> {
    let mut cur = 0usize;
    let (count, n) = read_u32_leb128(bytes).ok_or(InterpError::MalformedCode)?;
    cur += n;
    let mut func_count = 0usize;

    for _ in 0..count as usize {
        // module name
        let (mod_len, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
        cur += n + mod_len as usize;
        // field name
        let (name_len, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
        cur += n + name_len as usize;
        // import kind
        if cur >= bytes.len() { return Err(InterpError::MalformedCode); }
        let kind = bytes[cur]; cur += 1;
        match kind {
            0 => { // func: type index
                let (type_idx, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
                cur += n;
                if func_count < MAX_FUNCS { out[func_count] = type_idx as usize; }
                func_count += 1;
            }
            1 => { // table: reftype (1 byte) + limits
                cur += 1;
                if cur >= bytes.len() { return Err(InterpError::MalformedCode); }
                let flag = bytes[cur]; cur += 1;
                let (_, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
                cur += n;
                if flag != 0 {
                    let (_, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
                    cur += n;
                }
            }
            2 => { // memory: limits
                if cur >= bytes.len() { return Err(InterpError::MalformedCode); }
                let flag = bytes[cur]; cur += 1;
                let (_, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
                cur += n;
                if flag != 0 {
                    let (_, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
                    cur += n;
                }
            }
            3 => { cur += 2; } // global: valtype + mutability
            _ => return Err(InterpError::MalformedCode),
        }
    }
    Ok(func_count)
}

/// Parse element section (kind=0 active segments only) and populate the table.
fn parse_element_section(
    bytes:      &[u8],
    table:      &mut [u32; MAX_TABLE],
    table_size: &mut usize,
) -> Result<(), InterpError> {
    let mut cur = 0usize;
    let (seg_count, n) = read_u32_leb128(bytes).ok_or(InterpError::MalformedCode)?;
    cur += n;

    for _ in 0..seg_count as usize {
        let (kind, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
        cur += n;
        match kind {
            0 => {
                // Active segment: table 0, implicit funcref.
                // Offset init expr: i32.const <offset> end
                if cur >= bytes.len() || bytes[cur] != 0x41 { return Err(InterpError::MalformedCode); }
                cur += 1;
                let (offset, n) = read_i32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
                cur += n;
                if cur >= bytes.len() || bytes[cur] != 0x0B { return Err(InterpError::MalformedCode); }
                cur += 1;

                let (elem_count, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
                cur += n;
                let base = offset as usize;
                let mut hi = 0usize; // highest module table index written this segment
                for j in 0..elem_count as usize {
                    let (func_idx, n) = read_u32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
                    cur += n;
                    let ti = base + j;
                    if ti + 1 > hi { hi = ti + 1; }
                    if ti < MAX_TABLE {
                        table[ti] = func_idx;
                    }
                }
                if hi > *table_size { *table_size = hi; }
            }
            _ => break, // unsupported segment kind — stop, don't error
        }
    }
    // `table_size` is used directly as an array bound at the `call_indirect`
    // site (`self.table[i]`), so it must never exceed MAX_TABLE even if the
    // module declared a larger table.  Warn loudly if we actually dropped
    // entries — that silently turns valid indirect calls into null traps.
    if *table_size > MAX_TABLE {
        crate::println!(
            "[wasm] WARNING: module table ({} entries) exceeds MAX_TABLE ({}); \
             entries >= {} are dropped and will trap as null",
            *table_size, MAX_TABLE, MAX_TABLE
        );
        *table_size = MAX_TABLE;
    }
    Ok(())
}

fn parse_global_section(
    bytes:       &[u8],
    vals:        &mut [i64; MAX_GLOBALS],
    mutability:  &mut [bool; MAX_GLOBALS],
) -> Result<usize, InterpError> {
    let mut cur = 0usize;
    let (count, n) = read_u32_leb128(bytes).ok_or(InterpError::MalformedCode)?;
    cur += n;
    let count = count as usize;
    if count > MAX_GLOBALS { return Err(InterpError::TooManyGlobals); }

    for i in 0..count {
        // valtype (1 byte) + mutability flag (1 byte: 0x00=const, 0x01=var)
        if cur + 2 > bytes.len() { return Err(InterpError::MalformedCode); }
        cur += 1; // skip valtype
        mutability[i] = bytes[cur] == 0x01;
        cur += 1;
        // Init expression: i32.const or i64.const, then end (0x0B)
        if cur >= bytes.len() { return Err(InterpError::MalformedCode); }
        let init_op = bytes[cur]; cur += 1;
        let val = match init_op {
            0x41 => { // i32.const
                let (v, n) = read_i32_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
                cur += n;
                v as i64
            }
            0x42 => { // i64.const
                let (v, n) = read_i64_leb128(&bytes[cur..]).ok_or(InterpError::MalformedCode)?;
                cur += n;
                v
            }
            _ => return Err(InterpError::MalformedCode),
        };
        if cur >= bytes.len() || bytes[cur] != 0x0B { return Err(InterpError::MalformedCode); }
        cur += 1;
        vals[i] = val;
    }
    Ok(count)
}

// ── Signed LEB-128 ────────────────────────────────────────────────────────────

/// Decode a signed 64-bit LEB-128 integer from the front of `bytes`.
///
/// Returns `Some((value, bytes_consumed))` on success, or `None` if the
/// encoding is truncated or would overflow an `i64`.
/// Used for `i64.const` immediates and global initializers.
pub fn read_i64_leb128(bytes: &[u8]) -> Option<(i64, usize)> {
    let mut result: i64 = 0;
    let mut shift: u32  = 0;
    for (i, &byte) in bytes.iter().enumerate() {
        if shift >= 70 { return None; }
        result |= ((byte & 0x7F) as i64) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            if shift < 64 && (byte & 0x40) != 0 {
                result |= !0i64 << shift;
            }
            return Some((result, i + 1));
        }
    }
    None
}

/// Decode a signed 32-bit LEB-128 integer from the front of `bytes`.
///
/// Returns `Some((value, bytes_consumed))` on success, or `None` if the
/// encoding is truncated or would overflow an `i32`.
/// Used for `i32.const` immediates and data-segment offsets.
pub fn read_i32_leb128(bytes: &[u8]) -> Option<(i32, usize)> {
    let mut result: i32 = 0;
    let mut shift: u32  = 0;
    for (i, &byte) in bytes.iter().enumerate() {
        if shift >= 35 { return None; }
        result |= ((byte & 0x7F) as i32) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            if shift < 32 && (byte & 0x40) != 0 {
                result |= !0i32 << shift;
            }
            return Some((result, i + 1));
        }
    }
    None
}
