//! Cooperative task abstraction over the WASM engine instance pool.
//!
//! Each [`Task`] owns one [`engine`](crate::wasm::engine) pool slot and
//! carries a [`TaskState`] that drives the round-robin scheduler in
//! [`crate::scheduler`].
//!
//! A task's execution state is its private fiber stack in the engine:
//! yielding switches away from it and resuming switches back, so no
//! interpreter state is serialised or reset between yield/resume cycles.

use super::engine::{self, RunError, TaskResult, MAX_INSTANCES};
use super::ipc;
use core::sync::atomic::{AtomicBool, Ordering};

// ── Capacity ──────────────────────────────────────────────────────────────────

pub const MAX_TASKS: usize = MAX_INSTANCES; // one task per pool slot at most
const MAX_NAME: usize = 32;

// ── Kill request (Ctrl+C) ─────────────────────────────────────────────────────

/// Set by the serial ISR (raw `0x03`), the PS/2 Ctrl+C key path, or the
/// shell; consumed by the scheduler loop and the synchronous `run` drain
/// loop, which kill the most recently run task.
static KILL_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Request termination of the current/foreground task (Ctrl+C).
pub fn request_kill() {
    KILL_REQUESTED.store(true, Ordering::Relaxed);
}

/// `true` if a kill has been requested (does not clear the request).
#[allow(dead_code)]
pub fn kill_requested() -> bool {
    KILL_REQUESTED.load(Ordering::Relaxed)
}

/// Atomically take the kill request: returns `true` once if a kill was
/// pending, and clears it.
pub fn take_kill_request() -> bool {
    KILL_REQUESTED.swap(false, Ordering::Relaxed)
}

// ── Task state ────────────────────────────────────────────────────────────────

/// Execution state of a WASM task.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    /// Spawned; the entry function (`main`) has not been called yet.
    Ready,
    /// Selected by the scheduler and currently executing.
    Running,
    /// Called `env.yield`; waiting for the scheduler to call [`task_step`] again.
    Suspended,
    /// Called `env.sleep_ms`; will become [`TaskState::Suspended`] once
    /// [`crate::drivers::pit::ticks`] reaches the stored wake tick.
    Sleeping(u64),
    // Commented out: never constructed — completed and killed tasks are
    // removed from the queue instead (see `task_step` and `task_kill`).
    // #[allow(dead_code)]
    // Done,
}

// ── Task record ───────────────────────────────────────────────────────────────

const MAX_TASK_ARGS: usize = 8;

struct Task {
    state:      TaskState,
    /// Handle into the engine's instance pool.
    instance:   usize,
    name:       [u8; MAX_NAME],
    name_len:   usize,
    /// Parsed i32 arguments forwarded to `main` on first step.
    wasm_args:  [i32; MAX_TASK_ARGS],
    wasm_argc:  usize,
    /// PIT tick at spawn — the task manager's uptime baseline (DE epic).
    spawned_tick: u64,
}

// ── Static queue ──────────────────────────────────────────────────────────────

const BLANK: Option<Task> = None;
// SAFETY: single-core, no preemption during mutations.
static mut TASK_QUEUE: [Option<Task>; MAX_TASKS] = [BLANK; MAX_TASKS];

// ── Public API ────────────────────────────────────────────────────────────────

/// Instantiate `bytes` as a new task and return its task ID.
///
/// `args` are the i32 values passed to the `main` export on first execution.
/// They are stored in the task record and forwarded by [`task_step`] when the
/// task transitions from [`TaskState::Ready`] to [`TaskState::Running`].
///
/// Calls [`engine::spawn`](crate::wasm::engine::spawn) to obtain a pool slot,
/// then registers the slot in the static task queue.
///
/// # Errors
///
/// Propagates [`RunError`](crate::wasm::engine::RunError) from the engine
/// (e.g. `PoolFull`, `ImportNotFound`, parse errors).
pub fn task_spawn(name: &str, bytes: &'static [u8], args: &[i32]) -> Result<usize, RunError> {
    spawn_task_full(name, bytes, args).map(|(id, _)| id)
}

/// Like [`task_spawn`], but also returns the engine pool *handle* of the new
/// instance — the currency the DE-epic host functions use (`env.console_read`,
/// `env.input_push`, `env.task_list` records).  Returns `(task id, handle)`.
pub fn spawn_task_full(name: &str, bytes: &'static [u8], args: &[i32]) -> Result<(usize, usize), RunError> {
    let slot = unsafe {
        (*core::ptr::addr_of!(TASK_QUEUE)).iter().position(|t| t.is_none()).ok_or(RunError::PoolFull)?
    };

    let instance = engine::spawn(name, bytes)?;

    let nb = name.as_bytes();
    let nl = nb.len().min(MAX_NAME);
    let mut task_name = [0u8; MAX_NAME];
    task_name[..nl].copy_from_slice(&nb[..nl]);

    let mut wasm_args = [0i32; MAX_TASK_ARGS];
    let wasm_argc = args.len().min(MAX_TASK_ARGS);
    wasm_args[..wasm_argc].copy_from_slice(&args[..wasm_argc]);

    unsafe {
        TASK_QUEUE[slot] = Some(Task {
            state:    TaskState::Ready,
            instance,
            name:     task_name,
            name_len: nl,
            wasm_args,
            wasm_argc,
            spawned_tick: crate::drivers::pit::ticks(),
        });
    }
    Ok((slot, instance))
}

/// Kill a task: remove it from the queue and free its engine pool slot.
///
/// No-op if `id >= MAX_TASKS` or the slot is already empty.
pub fn task_kill(id: usize) {
    if id >= MAX_TASKS { return; }
    unsafe {
        if let Some(t) = TASK_QUEUE[id].take() {
            engine::destroy(t.instance);
        }
    }
}

/// Return the [`TaskState`] of task `id`, or `None` if the slot is empty.
#[allow(dead_code)]
pub fn task_state(id: usize) -> Option<TaskState> {
    if id >= MAX_TASKS { return None; }
    unsafe { TASK_QUEUE[id].as_ref().map(|t| t.state) }
}

/// Advance task `id` by one step.
///
/// - If the task is [`TaskState::Ready`], calls
///   [`engine::start_task`](crate::wasm::engine::start_task) with entry
///   `"main"`.
/// - If the task is [`TaskState::Suspended`] (or a [`TaskState::Sleeping`]
///   task whose wake tick has elapsed), calls
///   [`engine::resume_task`](crate::wasm::engine::resume_task).
///
/// Updates [`TaskState`] based on the outcome:
/// - `Completed` → removes the task and destroys the pool slot.
/// - `Yielded` with pending sleep → transitions to `Sleeping(wake_tick)`.
/// - `Yielded` without sleep → transitions to `Suspended`.
/// - Error → removes the task and destroys the pool slot.
///
/// Returns `None` if the slot is empty or the task is not currently runnable.
pub fn task_step(id: usize) -> Option<Result<TaskResult, RunError>> {
    if id >= MAX_TASKS { return None; }

    // Wake a sleeping task if its timer has elapsed.
    unsafe {
        if let Some(t) = TASK_QUEUE[id].as_mut() {
            if let TaskState::Sleeping(wake) = t.state {
                if crate::drivers::pit::ticks() >= wake {
                    t.state = TaskState::Suspended;
                } else {
                    return None; // still sleeping
                }
            }
        }
    }

    let (state, instance) = unsafe {
        let t = TASK_QUEUE[id].as_mut()?;
        (t.state, t.instance)
    };

    let result = match state {
        TaskState::Ready => {
            let (wasm_args, wasm_argc) = unsafe {
                TASK_QUEUE[id].as_mut().map(|t| {
                    t.state = TaskState::Running;
                    (t.wasm_args, t.wasm_argc)
                }).unwrap_or(([0i32; MAX_TASK_ARGS], 0))
            };
            Some(engine::start_task(instance, "main", &wasm_args[..wasm_argc]))
        }
        TaskState::Suspended => {
            unsafe { if let Some(t) = TASK_QUEUE[id].as_mut() { t.state = TaskState::Running; } }
            Some(engine::resume_task(instance))
        }
        _ => None,
    }?;

    // Update state based on outcome.
    unsafe {
        if let Some(t) = TASK_QUEUE[id].as_mut() {
            match &result {
                Ok(TaskResult::Completed(v)) => {
                    // DE epic: a normal return is the task's exit status —
                    // the entry function's value when it has one, else 0
                    // (the Unix convention for "main returned").  Recorded
                    // before `destroy` so a launcher can read it afterwards.
                    //
                    // But if the task called `env.exit(code)`, `host_exit`
                    // already recorded that code and `InterpError::Exited`
                    // surfaces here as `Completed(None)` — writing the
                    // normal-return default would clobber the real status.
                    if !engine::exit_code_set(t.instance) {
                        engine::note_exit_code(t.instance, v.map_or(0, |v| v as i32));
                    }
                    engine::destroy(t.instance);
                    TASK_QUEUE[id] = None;
                }
                Ok(TaskResult::Yielded) => {
                    let sleep_ms = engine::take_pending_sleep_ms();
                    if sleep_ms > 0 {
                        // PIT runs at 1000 Hz (1 tick = 1 ms).  Add one tick of
                        // slack: we may already be partway through the current
                        // tick, so a bare `ticks + ms` can fire ~1 ms early.
                        let wake = crate::drivers::pit::ticks() + sleep_ms as u64 + 1;
                        t.state = TaskState::Sleeping(wake);
                    } else {
                        t.state = TaskState::Suspended;
                    }
                }
                Err(_) => {
                    engine::destroy(t.instance);
                    TASK_QUEUE[id] = None;
                }
            }
        }
    }

    Some(result)
}

/// Return `true` if task `id` exists and can be stepped right now.
///
/// A `Sleeping` task becomes runnable once its wake tick is reached.  A task
/// blocked inside an `ipc.call` (waiting for another task's response,
/// timeout, or death) is never runnable — see [`ipc::IpcState::is_blocked`].
pub fn is_task_runnable(id: usize) -> bool {
    if id >= MAX_TASKS { return false; }
    unsafe {
        let t = match TASK_QUEUE[id].as_ref() { Some(t) => t, None => return false };
        let runnable = match t.state {
            TaskState::Ready | TaskState::Suspended => true,
            TaskState::Sleeping(wake) => crate::drivers::pit::ticks() >= wake,
            _ => false,
        };
        runnable && !ipc::is_blocked(t.instance)
    }
}

/// Find the task id whose engine pool slot is `instance`, or `None`.
/// Inverse of [`instance_of`]; used by `env.task_kill` (handle-addressed).
pub fn task_id_of_instance(instance: usize) -> Option<usize> {
    if instance >= MAX_TASKS { return None; }
    unsafe {
        (*core::ptr::addr_of!(TASK_QUEUE)).iter().position(|t| {
            t.as_ref().map_or(false, |t| t.instance == instance)
        })
    }
}

/// Kill the task occupying engine pool slot `instance` (no-op if none).
/// Returns `true` if a task was killed.
pub fn kill_by_instance(instance: usize) -> bool {
    match task_id_of_instance(instance) {
        Some(id) => { task_kill(id); true }
        None     => false,
    }
}

/// Call `f(id, name, state, spawned_tick)` for every non-empty task slot.
///
/// Used by `env.task_list` (DE epic) — the uptime baseline is `spawned_tick`.
pub fn for_each_task_with_tick<F: FnMut(usize, &str, TaskState, u64)>(mut f: F) {
    unsafe {
        for (i, slot) in (*core::ptr::addr_of!(TASK_QUEUE)).iter().enumerate() {
            if let Some(t) = slot {
                let name = core::str::from_utf8(&t.name[..t.name_len]).unwrap_or("?");
                f(i, name, t.state, t.spawned_tick);
            }
        }
    }
}

/// Find a live task by name (as given to `task-run`); returns the task id.
///
/// Used by the IPC layer to resolve `ipc.call` callee names.  Names are
/// stored truncated to [`MAX_NAME`](super::task::MAX_NAME) bytes at spawn.
pub fn find_by_name(name: &[u8]) -> Option<usize> {
    unsafe {
        (*core::ptr::addr_of!(TASK_QUEUE)).iter().position(|t| {
            t.as_ref().map_or(false, |t| &t.name[..t.name_len] == name)
        })
    }
}

/// Pool slot (engine instance handle) of task `id`, or `None` if the slot
/// is empty.  The IPC layer keys mailboxes by pool slot.
pub fn instance_of(id: usize) -> Option<usize> {
    if id >= MAX_TASKS { return None; }
    unsafe { TASK_QUEUE[id].as_ref().map(|t| t.instance) }
}

/// `true` if engine pool slot `instance` belongs to a registered task
/// (spawned via [`task_spawn`]).  Foreground `engine::run` instances are not
/// registered: the scheduler never steps them, so an `ipc.call` from that
/// context could never be answered and is rejected with `ERR_FOREGROUND`.
pub fn is_task_slot(instance: usize) -> bool {
    unsafe {
        (*core::ptr::addr_of!(TASK_QUEUE)).iter().any(|t| {
            t.as_ref().map_or(false, |t| t.instance == instance)
        })
    }
}

/// Call `f(id, name, state)` for every non-empty task slot.
///
/// Used by the `tasks` shell command.
pub fn for_each_task<F: FnMut(usize, &str, TaskState)>(mut f: F) {
    unsafe {
        for (i, slot) in (*core::ptr::addr_of!(TASK_QUEUE)).iter().enumerate() {
            if let Some(t) = slot {
                let name = core::str::from_utf8(&t.name[..t.name_len]).unwrap_or("?");
                f(i, name, t.state);
            }
        }
    }
}
