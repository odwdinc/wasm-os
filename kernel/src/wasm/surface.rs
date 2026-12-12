//! GUI window surfaces (DE epic, Sprint 3 — docs/DE_Agile_plan.md).
//!
//! A GUI app (`nes-wasm` 256×240, `gb-wasm` 160×144, `doom` 640×400) renders a
//! full frame each tick via `env.fb_blit`.  When the window manager attaches a
//! *surface* to the app's task slot (`env.win_attach`), every redirected blit
//! is copied into that surface instead of the global framebuffer, and the WM
//! composites the surface into its window — scaled, nearest-neighbour — with
//! `env.win_blit`.  The app is unchanged: it still calls `env.fb_blit`.
//!
//! # Purity
//!
//! Like [`super::console`] / [`super::input`], the pool state machine below has
//! **no kernel dependencies**: it is host-side unit-testable via `#[path]`
//! include (`wasm-test/tests/surface.rs`).  The thin `static mut STATE` /
//! `static mut SURF_BUF` wrappers at the bottom are the kernel coupling.
//!
//! # Lifetime
//!
//! Surfaces are keyed by *task pool slot* (the handle `env.task_spawn` returns),
//! the same currency as the console rings and IPC mailboxes.  `engine::destroy`
//! detaches a dying task's surface so the slot can be reused; the WM reads the
//! surface's final pixels (bumped [`Surface::version`] on detach) one last time
//! before closing the window.
//!
//! # Pool, not a bump arena
//!
//! The plan sketches a bump arena, but a bump arena cannot reclaim, and this
//! sprint must free a surface when its task dies (spawn/kill cycles).  A fixed
//! pool of [`MAX_SURFACES`] reusable slots gives the same "no OOM panic — return
//! `-1` when exhausted" contract *and* reclaim.  Each slot is sized for the
//! largest windowed app (DOOM at 640×400); narrower apps simply use less.

// ── Capacity ──────────────────────────────────────────────────────────────────

/// Number of surface slots in the pool.  Exhaustion makes [`SurfaceState::attach`]
/// (and the `win_attach` host fn) return "none" — the WM shows an alert.
pub const MAX_SURFACES: usize = 4;

/// Surface buffer width in pixels.  Must fit the largest windowed app — DOOM
/// blits 640×400 (its internal 320×200 framebuffer scaled 2×).
pub const SURF_MAX_W: usize = 640;

/// Surface buffer height in pixels.
pub const SURF_MAX_H: usize = 400;

/// Bytes per pixel (the app's `fb_blit` layout: little-endian u32 `0x00RRGGBB`,
/// i.e. bytes `[B, G, R, 0]` — the same layout [`super::..vga::blit_rgb32`] reads).
pub const SURF_BPP: usize = 4;

/// Bytes per surface slot.
pub const SURF_BUF_BYTES: usize = SURF_MAX_W * SURF_MAX_H * SURF_BPP;

/// Task-pool slots that can own a surface.  Asserted `== MAX_INSTANCES` in
/// `engine::init_host_fns` (same contract as `console::CONSOLE_SLOTS`).
pub const TASK_SLOTS: usize = 8;

/// Sentinel in [`SurfaceState::by_task`] meaning "no surface".
pub const NONE: usize = usize::MAX;

// ── Pure pool state (host-testable) ───────────────────────────────────────────

/// One surface slot.
#[derive(Clone, Copy, Debug)]
pub struct Surface {
    /// Whether the slot is in use.
    pub active: bool,
    /// Logical (native) width the attached app renders at.
    pub w: usize,
    /// Logical height.
    pub h: usize,
    /// Bumped on every redirected blit *and* on detach — the WM's only sync
    /// primitive (no locks are held across tasks).
    pub version: u32,
    /// Task pool slot this surface is attached to, or [`NONE`].
    pub task: usize,
}

/// The surface pool: a fixed array of reusable slots plus a per-task-slot index.
#[derive(Clone, Debug)]
pub struct SurfaceState {
    /// The slots.
    pub slots: [Surface; MAX_SURFACES],
    /// `by_task[task_slot]` = surface index, or [`NONE`].  This is the map
    /// `host_fb_blit` consults to decide whether to redirect a blit.
    pub by_task: [usize; TASK_SLOTS],
}

impl SurfaceState {
    /// An empty pool.
    pub const fn new() -> Self {
        SurfaceState {
            slots: [Surface { active: false, w: 0, h: 0, version: 0, task: NONE }; MAX_SURFACES],
            by_task: [NONE; TASK_SLOTS],
        }
    }

    /// Attach a surface of logical size `w × h` to task slot `task`.
    ///
    /// Returns the surface index, or `None` when the task slot is out of range,
    /// `w`/`h` are zero or exceed the buffer, or the pool is full.  Re-attaching
    /// a slot that already owns a surface updates its size and returns that same
    /// index (the WM attaches once per window, so this is just a guard).
    pub fn attach(&mut self, task: usize, w: usize, h: usize) -> Option<usize> {
        if task >= TASK_SLOTS { return None; }
        if w == 0 || h == 0 || w > SURF_MAX_W || h > SURF_MAX_H { return None; }

        // Already attached?  Re-attach in place.
        if let Some(idx) = self.slot_of_task(task) {
            self.slots[idx].w = w;
            self.slots[idx].h = h;
            return Some(idx);
        }

        // Find a free slot.
        let idx = self.slots.iter().position(|s| !s.active)?;
        self.slots[idx] = Surface { active: true, w, h, version: 0, task };
        self.by_task[task] = idx;
        Some(idx)
    }

    /// The surface index attached to `task`, or `None`.
    pub fn slot_of_task(&self, task: usize) -> Option<usize> {
        if task >= TASK_SLOTS { return None; }
        let idx = self.by_task[task];
        if idx == NONE || idx >= MAX_SURFACES || !self.slots[idx].active {
            return None;
        }
        Some(idx)
    }

    /// Detach whatever surface `task` owns (called from `engine::destroy`).
    /// Bumps the version so a WM still showing it repaints once more.
    pub fn detach_task(&mut self, task: usize) {
        if let Some(idx) = self.slot_of_task(task) {
            self.detach_idx(idx);
        }
    }

    /// Free surface `idx` and clear its task mapping.
    pub fn detach_idx(&mut self, idx: usize) {
        if idx >= MAX_SURFACES { return; }
        let task = self.slots[idx].task;
        self.slots[idx] = Surface { active: false, w: 0, h: 0, version: 0, task: NONE };
        if task != NONE && task < TASK_SLOTS && self.by_task[task] == idx {
            self.by_task[task] = NONE;
        }
    }

    /// Current version of surface `idx` (0 if out of range).
    pub fn version(&self, idx: usize) -> u32 {
        if idx >= MAX_SURFACES { return 0; }
        self.slots[idx].version
    }

    /// Bump surface `idx`'s version (wrapping).  No-op if out of range.
    pub fn bump(&mut self, idx: usize) {
        if idx < MAX_SURFACES {
            self.slots[idx].version = self.slots[idx].version.wrapping_add(1);
        }
    }

    /// Logical `(w, h)` of surface `idx`, or `(0, 0)` if out of range.
    pub fn dims(&self, idx: usize) -> (usize, usize) {
        if idx >= MAX_SURFACES { return (0, 0); }
        (self.slots[idx].w, self.slots[idx].h)
    }
}

impl Default for SurfaceState {
    fn default() -> Self {
        Self::new()
    }
}

// ── Pure pixel copy (host-testable) ───────────────────────────────────────────

/// Copy a `w × h` frame of `0x00RRGGBB` pixels from `src` into `buf`, writing
/// row by row at `stride` bytes per row.
///
/// `src` is a contiguous `w * h * SURF_BPP`-byte frame, so a source row is
/// `w * SURF_BPP` bytes apart.  The copy is clamped to `buf.len() / stride` rows
/// and `stride / SURF_BPP` columns (the leftmost columns of each row are kept),
/// so an over-large frame is truncated rather than corrupting neighbouring
/// memory — the no-stack-guard lesson from DE Sprint 2.  If `src` is shorter
/// than the frame, only the bytes present are copied and the rest is left
/// untouched.
pub fn write_frame(buf: &mut [u8], stride: usize, src: &[u8], w: usize, h: usize) {
    if stride == 0 || stride % SURF_BPP != 0 { return; }
    let max_cols   = stride / SURF_BPP;
    let max_rows   = buf.len() / stride;
    let cols       = w.min(max_cols);          // pixels copied per row
    let copy_bytes = cols * SURF_BPP;          // bytes copied per row
    let src_row    = w * SURF_BPP;             // bytes between source rows

    for y in 0..h.min(max_rows) {
        let src_off = y * src_row;
        if src_off >= src.len() { break; }     // source exhausted
        let avail  = (src.len() - src_off).min(copy_bytes);
        let dst_off = y * stride;
        buf[dst_off..dst_off + avail].copy_from_slice(&src[src_off..src_off + avail]);
    }
}

// ── Kernel wrappers ───────────────────────────────────────────────────────────
//
// The engine owns one pool; every caller is single-core cooperative (host fns
// on the caller's fiber, `destroy` in scheduler context).  Host tests drive
// `SurfaceState` / `write_frame` directly and never touch these.

// SAFETY: single-core cooperative kernel; no ISR touches this state.
//
// NOTE: the wrappers below access STATE through `(*&raw mut STATE)` — a
// plain reference to a `static mut` trips the warn-by-default
// `static_mut_refs` lint; the single-core invariant above is what makes
// the raw-pointer form sound.
static mut STATE: SurfaceState = SurfaceState::new();

/// One buffer per slot.  ~3.9 MiB of BSS — the kernel already reserves hundreds
/// of MiB, and these pages are only touched by windowed GUI apps.
#[repr(C, align(4))]
struct SurfBuf([u8; SURF_BUF_BYTES]);
// SAFETY: zero-initialised BSS, single-core access only.
static mut SURF_BUF: [SurfBuf; MAX_SURFACES] = {
    const EMPTY: SurfBuf = SurfBuf([0u8; SURF_BUF_BYTES]);
    [EMPTY; MAX_SURFACES]
};

/// See [`SurfaceState::attach`].  Returns the surface index or `-1`.
#[allow(dead_code)]
pub fn attach(task: usize, w: usize, h: usize) -> i32 {
    match unsafe { (*&raw mut STATE).attach(task, w, h) } {
        Some(idx) => idx as i32,
        None => -1,
    }
}

/// See [`SurfaceState::slot_of_task`].
#[allow(dead_code)]
pub fn surface_of_task(task: usize) -> Option<usize> {
    unsafe { (*&raw mut STATE).slot_of_task(task) }
}

/// See [`SurfaceState::detach_task`].
#[allow(dead_code)]
pub fn detach_task(task: usize) {
    unsafe { (*&raw mut STATE).detach_task(task); }
}

/// See [`SurfaceState::version`].
#[allow(dead_code)]
pub fn version(idx: usize) -> u32 {
    unsafe { (*&raw mut STATE).version(idx) }
}

/// See [`SurfaceState::dims`].
#[allow(dead_code)]
pub fn dims(idx: usize) -> (usize, usize) {
    unsafe { (*&raw mut STATE).dims(idx) }
}

/// Redirect one `fb_blit` into surface `idx`: copy `src` (`w × h` pixels) into
/// the slot's buffer at the fixed [`SURF_MAX_W`] stride and bump the version.
///
/// `w`/`h` come from the `fb_blit` call; they are clamped to the slot's logical
/// size *and* the buffer, so a mismatch can never overrun.  Out-of-range `idx`
/// is a silent no-op (the caller has already checked).
#[allow(dead_code)]
pub fn blit_frame(idx: usize, src: &[u8], w: usize, h: usize) {
    let (sw, sh) = unsafe { (*&raw mut STATE).dims(idx) };
    // Clamp to the attached logical size, then to the physical buffer.
    let w = w.min(sw.max(1)).min(SURF_MAX_W);
    let h = h.min(sh.max(1)).min(SURF_MAX_H);
    unsafe {
        let stride = SURF_MAX_W * SURF_BPP;
        write_frame(&mut SURF_BUF[idx].0, stride, src, w, h);
        (*&raw mut STATE).bump(idx);
    }
}

/// Read-only view of surface `idx`'s pixels (for `win_blit` compositing).
/// `None` if out of range.
#[allow(dead_code)]
pub fn buffer(idx: usize) -> Option<&'static [u8]> {
    if idx >= MAX_SURFACES { return None; }
    // SAFETY: single-core cooperative kernel; the buffer is stable BSS and no
    // task mutates it while a host fn is running on another fiber.
    unsafe { Some(&SURF_BUF[idx].0) }
}