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

/// Bytes handed out so far.  Because `dealloc` is a no-op this only ever
/// grows — it is the "how close to OOM are we" number the `mem` shell command
/// prints.  A long session that spawns and kills many modules walks it
/// forward monotonically (each `compile_jit` alone takes 512 KiB of scratch).
pub fn heap_used() -> usize {
    unsafe { HEAP_NEXT }
}

/// Total heap size in bytes.
pub const fn heap_size() -> usize {
    HEAP_SIZE
}
