// memory/allocator.rs — Bump heap allocator (no_std + alloc)
//
// Provides a simple bump allocator that satisfies `GlobalAlloc`.
// Allocation advances a pointer forward; deallocation is a no-op.
// Total heap: 20 MiB — covers fatfs structures, shell state, heap-backed file
// pool (for large WASM modules and ROM data), and WASM runtime heap allocs.
//
// Single-core bare-metal: uses a raw static for the next pointer
// (no atomics needed, no preemption).

use core::alloc::{GlobalAlloc, Layout};

const HEAP_SIZE: usize = 20 * 1024 * 1024; // 20 MiB

#[repr(C, align(16))]
struct HeapBuf([u8; HEAP_SIZE]);

static mut HEAP: HeapBuf = HeapBuf([0u8; HEAP_SIZE]);
static mut HEAP_NEXT: usize = 0;

pub struct BumpAllocator;

unsafe impl GlobalAlloc for BumpAllocator {
    // SAFETY: single-core bare-metal — no concurrent access possible.
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // Task-arena path (Sprint 3): while an owner is set, serve from that
        // slot's bounded arena.  Overflow falls through to the global bump
        // allocator — partial reclaim for a module whose span exceeds the
        // arena, never a wrong address.
        let owner = unsafe { ARENA_OWNER };
        if owner != usize::MAX && owner < crate::wasm::engine::MAX_INSTANCES {
            let cur     = unsafe { TASK_ARENA_NEXT[owner] };
            let align   = layout.align();
            let aligned = (cur + align - 1) & !(align - 1);
            let end     = aligned + layout.size();
            if end <= TASK_ARENA_SIZE {
                // SAFETY: single-core bare-metal — no concurrent access possible.
                unsafe { TASK_ARENA_NEXT[owner] = end; }
                // Rows are align-1 and exactly TASK_ARENA_SIZE bytes, so the
                // 2-D static is contiguous: address the row by flat offset.
                // SAFETY: single-core bare-metal — no concurrent access possible.
                return unsafe {
                    (core::ptr::addr_of_mut!(TASK_ARENA) as *mut u8)
                        .add(owner * TASK_ARENA_SIZE)
                        .add(aligned)
                };
            }
        }
        // Global bump path.
        // SAFETY: single-core bare-metal — no concurrent access possible.
        let current = unsafe { HEAP_NEXT };
        let align   = layout.align();
        let aligned = (current + align - 1) & !(align - 1);
        let end     = aligned + layout.size();
        if end > HEAP_SIZE {
            return core::ptr::null_mut(); // OOM
        }
        // SAFETY: single-core bare-metal — no concurrent access possible.
        unsafe { HEAP_NEXT = end };
        // SAFETY: single-core bare-metal — no concurrent access possible.
        unsafe { (core::ptr::addr_of_mut!(HEAP) as *mut u8).add(aligned) }
    }

    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {
        // Bump allocator — no deallocation.
    }
}

#[global_allocator]
pub static ALLOCATOR: BumpAllocator = BumpAllocator;

/// Bytes handed out by the **global** bump heap so far.  Because `dealloc` is
/// a no-op this only ever grows — it is the "how close to OOM are we" number
/// the `mem` shell command prints.  Task spawn-time allocations live in the
/// per-slot arenas below and are *not* counted here, which is the point: a
/// spawn-heavy session no longer walks this number forward monotonically.
pub fn heap_used() -> usize {
    unsafe { HEAP_NEXT }
}

// ── Per-slot task arenas (E1 Sprint 3, finding 1.13) ─────────────────────────
//
// The bump allocator never frees, so every `spawn`'s module parse and
// interpreter construction accumulated forever and a spawn-heavy session
// walked the 20 MiB heap monotonically toward its ceiling (`mem` showed the
// DE test sequence alone costing +6.3 MiB before the JIT-scratch fix).  A
// *global* rewind cannot fix that soundly: the bump pointer may only move back
// to a watermark below every live allocation, and a task's own completion path
// allocates after `spawn` returns, which defeats any "was I the last
// allocator" test — measured, the post-spawn contaminant is ~272 B, so the
// equality gate never fires.
//
// So task spawn-time allocations get their own bounded arenas instead.  While
// [`ARENA_OWNER`] names a slot, `alloc` carves from that slot's fixed-size
// arena; [`ArenaOwnerGuard`] sets and clears it around `engine::spawn` (its
// `Drop` runs on every exit path, including the `?` ones, so the owner window
// cannot leak through an early return).  On task death the arena is reset
// wholesale, so the whole span is reclaimed regardless of who allocated later.
// An allocation that does not fit falls through to the global bump allocator —
// partial reclaim for a module whose span exceeds the arena, never a wrong
// address.
//
// Only *spawn-time* allocations are routed here.  A running task's allocations
// (rare — host fns use static rings, not the heap) stay on the global heap and
// are not reclaimed; that is the conservative direction.  8 slots × 512 KiB
// ≈ 4 MiB of BSS; the largest measured spawn span is ~137 KiB (hello), so 512
// KiB leaves generous headroom — re-check if a much bigger module appears.

/// Per-slot arena size in bytes.
pub const TASK_ARENA_SIZE: usize = 512 * 1024;

static mut TASK_ARENA: [[u8; TASK_ARENA_SIZE]; crate::wasm::engine::MAX_INSTANCES] =
    [[0u8; TASK_ARENA_SIZE]; crate::wasm::engine::MAX_INSTANCES];
static mut TASK_ARENA_NEXT: [usize; crate::wasm::engine::MAX_INSTANCES] =
    [0; crate::wasm::engine::MAX_INSTANCES];
/// Slot whose arena currently serves `alloc`, or `usize::MAX` for none.
static mut ARENA_OWNER: usize = usize::MAX;

/// Route subsequent allocations to `slot`'s arena until the matching
/// [`ArenaOwnerGuard`] is dropped.  See the section comment.
pub fn arena_set_owner(slot: usize) {
    unsafe { ARENA_OWNER = slot; }
}

fn arena_clear_owner(slot: usize) {
    unsafe { if ARENA_OWNER == slot { ARENA_OWNER = usize::MAX; } }
}

/// Reset `slot`'s arena — reclaim everything allocated into it.  Called on
/// task death and at the start of each spawn (so a reused slot begins clean
/// even if a previous spawn failed part-way and leaked arena bytes).
pub fn arena_reset(slot: usize) {
    unsafe { TASK_ARENA_NEXT[slot] = 0; }
}

/// Total bytes currently handed out across all task arenas — the `mem` shell
/// command's arena line.  Unlike [`heap_used`] this *does* go down (task
/// death resets its slot's arena), which is the whole point of the arenas.
pub fn arena_used_total() -> usize {
    let mut sum = 0usize;
    for i in 0..crate::wasm::engine::MAX_INSTANCES {
        sum += unsafe { TASK_ARENA_NEXT[i] };
    }
    sum
}

/// Sets [`arena_set_owner`] on construction and clears it on drop, so the
/// owner window around `engine::spawn` cannot leak through an early return.
pub struct ArenaOwnerGuard(usize);

impl ArenaOwnerGuard {
    pub fn new(slot: usize) -> Self {
        arena_set_owner(slot);
        Self(slot)
    }
}

impl Drop for ArenaOwnerGuard {
    fn drop(&mut self) {
        arena_clear_owner(self.0);
    }
}

/// Total heap size in bytes.
pub const fn heap_size() -> usize {
    HEAP_SIZE
}
