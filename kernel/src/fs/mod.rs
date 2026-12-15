//! Filesystem subsystem.
//!
//! This module manages the **in-memory file table** — a static registry that
//! maps file names to `&'static [u8]` slices.  The WASM engine requires
//! `'static` slices, so all file data must be copied into one of the two
//! static pools before it can be handed to a module.
//!
//! # Sub-modules
//!
//! | Module | Role |
//! |--------|------|
//! | [`block`] | [`block::BlockDevice`] trait |
//! | [`fat`]   | FAT12/16/32 driver via `rust-fatfs`; [`fat::BlockIo`] adapter |
//!
//! # Static memory pools
//!
//! | Pool | Slots | Slot size | Purpose |
//! |------|-------|-----------|---------|
//! | `FILE_TABLE` | 64 | — | Name → `&'static [u8]` registry |
//! | `FILE_BUF`  | —  | 16 MiB arena   | Files loaded from FAT at boot |
//! | `WRITE_POOL` | 16 | 4 KiB | Files written during the session |

pub mod block;
pub mod fat;
// pub mod wasmfs; // reference flat-block filesystem; not wired into boot.
// Source kept at fs/wasmfs.rs.

const MAX_FILES: usize = 64;

#[derive(Clone, Copy)]
pub struct File {
    name:     [u8; 64],
    name_len: usize,
    pub data: &'static [u8],
}

impl File {
    pub fn name_str(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("")
    }
}

// Const sentinel used to zero-initialise the table without requiring Default.
const NONE_FILE: Option<File> = None;

static mut FILE_TABLE: [Option<File>; MAX_FILES] = [NONE_FILE; MAX_FILES];
static mut FILE_COUNT: usize = 0;

/// Zero-initialise the file table.
///
/// Must be called once at boot, before any [`register_file`] or [`find_file`]
/// call.  Needed because the bootloader does not guarantee that all BSS pages
/// from reused physical frames are zeroed.
pub fn init() {
    unsafe {
        FILE_TABLE = [NONE_FILE; MAX_FILES];
        FILE_COUNT = 0;
    }
}

/// Register a named file in the in-memory table.
///
/// `name` is copied into the static table entry; it does not need to be
/// `'static`.  `data` must already point to a `'static` buffer (e.g. from
/// [`alloc_disk_slot`] or [`alloc_write_buf`]).
///
/// Silently does nothing if the table is full (64 entries).
pub fn register_file(name: &str, data: &'static [u8]) {
    // Safety: single-core bare-metal, no preemption.
    unsafe {
        if FILE_COUNT < MAX_FILES {
            let mut name_bytes = [0u8; 64];
            let len = name.len().min(64);
            name_bytes[..len].copy_from_slice(&name.as_bytes()[..len]);
            FILE_TABLE[FILE_COUNT] = Some(File {
                name:     name_bytes,
                name_len: len,
                data,
            });
            FILE_COUNT += 1;
        }
    }
}

/// Look up a file by name and return its bytes.
///
/// The FAT root is flat, so path-shaped names are normalized first: a leading
/// `./` or `/` is stripped, so `./doom1.wad` and `/doom1.wad` name the same
/// file as `doom1.wad`.  DOOM's `IdentifyVersion` probes
/// `"$DOOMWADDIR/doom1.wad"` and its default `doomwaddir` is `.`, so every
/// probe arrives `./`-prefixed; with an exact match all of them miss, the
/// game ends up `gamemode = indetermined`, and the untrimmed episode menu
/// then asks for the `M_EPI4` lump the shareware WAD does not contain
/// (`W_GetNumForName: M_EPI4 not found!`).
///
/// The returned slice is `'static` — safe to hand directly to the WASM engine.
/// Returns `None` if no registered file has that name.
pub fn find_file(name: &str) -> Option<&'static [u8]> {
    let mut n = name;
    while let Some(rest) = n.strip_prefix("./").or_else(|| n.strip_prefix('/')) {
        n = rest;
    }
    unsafe {
        for i in 0..FILE_COUNT {
            if let Some(f) = FILE_TABLE[i] {
                if f.name_str() == n {
                    return Some(f.data);
                }
            }
        }
    }
    None
}

/// Call `f(name, size_bytes)` for every registered file in registration order.
pub fn for_each_file<F: FnMut(&str, usize)>(mut f: F) {
    unsafe {
        for i in 0..FILE_COUNT {
            if let Some(file) = FILE_TABLE[i] {
                f(file.name_str(), file.data.len());
            }
        }
    }
}

/// Remove a file from the in-memory table by name.
///
/// Returns `true` if the entry was found and removed; `false` otherwise.
/// Leaves a `None` hole in the table; all iteration helpers skip `None` slots.
pub fn remove_file(name: &str) -> bool {
    unsafe {
        for i in 0..FILE_COUNT {
            if let Some(f) = FILE_TABLE[i] {
                if f.name_str() == name {
                    FILE_TABLE[i] = None;
                    return true;
                }
            }
        }
    }
    false
}

// ── Write-buffer pool ────────────────────────────────────────────────────────
//
// Provides static storage for files created with the `write` shell command.
// No heap: each slot is a fixed 4 KiB array.  Once all slots are claimed they
// cannot be reclaimed.

const WRITE_SLOTS:    usize = 16;
const WRITE_SLOT_CAP: usize = 4096;

static mut WRITE_POOL: [[u8; WRITE_SLOT_CAP]; WRITE_SLOTS] =
    [[0u8; WRITE_SLOT_CAP]; WRITE_SLOTS];
static mut WRITE_POOL_NEXT: usize = 0;

/// Claim a write-pool slot, copy `data` into it, and return a `'static` slice.
///
/// Write-pool slots are 4 KiB each and are never reclaimed within a session.
/// Returns `None` if all 16 slots are exhausted or `data.len()` exceeds 4 KiB.
pub fn alloc_write_buf(data: &[u8]) -> Option<&'static [u8]> {
    if data.len() > WRITE_SLOT_CAP {
        return None;
    }
    unsafe {
        if WRITE_POOL_NEXT >= WRITE_SLOTS {
            return None;
        }
        let slot = WRITE_POOL_NEXT;
        WRITE_POOL_NEXT += 1;
        WRITE_POOL[slot][..data.len()].copy_from_slice(data);
        Some(&WRITE_POOL[slot][..data.len()])
    }
}

// ── Static file-data arena for files loaded from disk at boot ────────────────
//
// A dedicated bump arena separate from the kernel heap.  No heap competition,
// no panic on OOM — alloc_disk_slot simply returns None when full.
//
// Total capacity: 16 MiB — enough for all WASM modules + ROM files combined.
// Increase FILE_BUF_SIZE if more space is needed.

const FILE_BUF_SIZE: usize = 16 * 1024 * 1024; // 16 MiB
const DISK_SLOTS:    usize = 64;

// SAFETY: accessed only on the single kernel thread, before any tasks start.
#[repr(C, align(8))]
struct FileBuf([u8; FILE_BUF_SIZE]);
static mut FILE_BUF:      FileBuf = FileBuf([0u8; FILE_BUF_SIZE]);
static mut FILE_BUF_NEXT: usize   = 0;

/// Carve `len` bytes from the static file-data arena.
///
/// Returns a raw pointer aligned to 8 bytes, or `None` if the arena is
/// exhausted or `len == 0`.  Callers must write all `len` bytes before
/// constructing a `&'static [u8]` slice.
pub fn alloc_disk_slot(len: usize) -> Option<*mut u8> {
    if len == 0 { return None; }
    // SAFETY: single-core bare-metal — no concurrent access possible.
    unsafe {
        let base    = (FILE_BUF_NEXT + 7) & !7; // 8-byte alignment
        let new_end = base + len;
        if new_end > FILE_BUF_SIZE { return None; }
        FILE_BUF_NEXT = new_end;
        Some((core::ptr::addr_of_mut!(FILE_BUF) as *mut u8).add(base))
    }
}

// ── FAT boot loader ──────────────────────────────────────────────────────────

/// Read every file from the mounted FAT volume into the static file-data arena
/// and register each one in the in-memory table.
///
/// The walk is whole-volume and depth-first (E9): files inside subdirectories
/// are registered under their **path-qualified** name (`"apps/hello.wasm"`),
/// so `find_file` — and with it `fs_read`, `fs_size` and `task_spawn` — reach
/// any depth with no path parsing of their own.  Directories themselves are
/// not table entries.
///
/// Must be called once at boot after a successful FAT mount.  Files that
/// exceed the arena's remaining capacity are silently skipped.
pub fn load_fat_files_to_table() {
    // Collect names first to avoid holding the FAT lock while writing to pool.
    let mut names: [Option<([u8; 64], usize)>; DISK_SLOTS] = [None; DISK_SLOTS];
    let mut count = 0usize;
    fat::fat_walk_all(|name, _size, is_dir| {
        if is_dir { return; } // shortcut: the table holds files only; a
                              // path-qualified name's directory prefix is how
                              // callers (and the WM's Files window) see folders
        if count < DISK_SLOTS {
            let mut buf = [0u8; 64];
            let len = name.len().min(64);
            buf[..len].copy_from_slice(&name.as_bytes()[..len]);
            names[count] = Some((buf, len));
            count += 1;
        }
    });

    for slot in names[..count].iter().flatten() {
        let (buf, len) = slot;
        let name = core::str::from_utf8(&buf[..*len]).unwrap_or(""); // buf is 64 bytes
        if name.is_empty() { continue; }
        if let Some(data) = fat::fat_read_path(name) {
            if let Some(ptr) = alloc_disk_slot(data.len()) {
                // Safety: ptr is valid, unique, static-lifetime (backed by FILE_BUF).
                unsafe {
                    core::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
                    let slice = core::slice::from_raw_parts(ptr, data.len());
                    register_file(name, slice);
                }
            }
        }
    }
}

// ── Persist: write current in-memory file to FAT disk ────────────────────────

/// Flush all registered in-memory files back to the FAT volume.
///
/// Iterates the file table and calls [`fat::fat_write_file`] for each entry.
/// Returns the number of files successfully written.
///
/// `write`, `edit` (`:w`), and the `fs_write` host function already persist
/// their changes as they go; this rewrites the whole table in one pass.
pub fn save_to_fat() -> usize {
    let mut saved = 0usize;
    unsafe {
        for i in 0..FILE_COUNT {
            if let Some(f) = FILE_TABLE[i] {
                if fat::fat_write_file(f.name_str(), f.data) {
                    saved += 1;
                }
            }
        }
    }
    saved
}
