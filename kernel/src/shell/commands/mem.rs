// mem — report the guest resources a long QEMU session eventually exhausts.
//
// The global allocator is a bump heap with a no-op `dealloc`, so it only ever
// grows.  The JIT code buffer *used* to be a single monotonic static too; since
// E1 1.14 it is partitioned into per-slot regions that reclaim on task death,
// so its usage goes down as well as up — the `jit` line is now regions + tail,
// and the tail (the monotonic overflow pool) is reported separately so the
// reclamation is visible.  Neither had a readout, which made "the guest died
// part-way through the test suite" undiagnosable; this is the number to look at
// first when a session degrades.  See the heap caveat in `docs/de_work.md`.

pub fn run() {
    let heap_used = crate::memory::allocator::heap_used();
    let heap_size = crate::memory::allocator::heap_size();
    let jit_used  = crate::jit::jit_used_total();
    let jit_size  = crate::jit::JIT_BUF_SIZE;
    let jit_tail  = crate::jit::jit_tail_used();
    let arena_used = crate::memory::allocator::arena_used_total();
    let arena_size = crate::memory::allocator::TASK_ARENA_SIZE
        * crate::wasm::engine::MAX_INSTANCES;

    crate::println!("heap  {:>9} / {:>9} KiB  ({}%)",
        heap_used / 1024, heap_size / 1024, heap_used * 100 / heap_size);
    crate::println!("jit   {:>9} / {:>9} KiB  ({}%)",
        jit_used / 1024, jit_size / 1024, jit_used * 100 / jit_size);
    crate::println!("      jit tail {} KiB monotonic (regions reclaim on task death)",
        jit_tail / 1024);
    crate::println!("arena {:>9} / {:>9} KiB  ({}%)",
        arena_used / 1024, arena_size / 1024, arena_used * 100 / arena_size);
    crate::println!("tasks {}", crate::wasm::engine::instance_count());
}