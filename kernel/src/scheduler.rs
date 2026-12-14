//! Round-robin cooperative scheduler.
//!
//! [`run`] is the kernel's main loop, entered once at boot and never returning.
//! Each iteration:
//!
//! 1. Pumps the network stack (one poll pass over the netdev).
//! 2. Calls [`shell::input::poll_once`](crate::shell::input::poll_once) to
//!    handle shell input.
//! 3. Services a pending Ctrl+C kill request against the foreground task.
//! 4. Steps the next runnable WASM task via
//!    [`task::task_step`](crate::wasm::task::task_step) (round-robin).
//!
//! An idle `hlt` branch (sleep until the next PIT interrupt, ~1 ms at
//! 1000 Hz) is commented out at the bottom of the loop: `poll_once` returns
//! `true` unconditionally, so it could never be reached.
//!
//! The shell and all WASM tasks cooperate: the shell gets a turn every
//! loop iteration; tasks each get one step before the cursor advances to the
//! next slot.

use crate::wasm::task::{self, MAX_TASKS};
use crate::wasm::engine::TaskResult;

static mut CURSOR: usize = 0;
/// Slot of the task most recently stepped by [`run_next_task`] — the target
/// of a Ctrl+C kill request.  `usize::MAX` when no task has run yet.
static mut LAST_RAN: usize = usize::MAX;

/// Start the cooperative scheduler loop.  Never returns (`-> !`).
///
/// Creates a [`ShellState`](crate::shell::input::ShellState) and then loops
/// forever, alternating between the shell and runnable WASM tasks.
pub fn run() -> ! {
    let mut shell = crate::shell::input::ShellState::new();

    loop {
        // ── Network receive pump ──────────────────────────────────────────────
        crate::drivers::netstack::with_network(|s| { s.poll(); });

        // ── PS/2 input pump ───────────────────────────────────────────────────
        // Sole reader of the i8042 output buffer (0x60): IRQ12-attributed
        // mouse bytes go to the mouse driver, everything else to the keyboard
        // decode queues.  Runs before the shell's turn so keys typed since the
        // last iteration are already queued (see drivers::mouse).
        crate::drivers::mouse::pump();

        // ── Mouse fallback router (no-WM producer) ───────────────────────────
        // Feed the cursor state to the input router: with no GUI task owning the
        // screen the *focused* task still gets mouse moves/buttons (the same
        // queue the WM pushes into when it runs).  Inert while `gui_active` —
        // the WM pushes window-local coordinates itself, and double-routing
        // would mix two coordinate frames in one task's queue.
        {
            let (mx, my, mb, _) = crate::drivers::mouse::state();
            crate::wasm::input::route_mouse(
                mx as u16, my as u16, mb, crate::vga::gui_active(),
            );
        }

        // ── IPC deadline pump ─────────────────────────────────────────────────
        // Unblock tasks whose `ipc.call` deadline has passed (IPC epic;
        // docs/IPC_Agile_plan.md).  Runs every iteration so a timed-out
        // caller resumes without waiting for a full round-robin pass.
        crate::wasm::ipc::pump(crate::drivers::pit::ticks());

        // ── Audio mixer pump (E3 epic, Sprint 1) ──────────────────────────────
        // Drain the PCM ring and auto-stop an elapsed tone.  Runs every
        // iteration so a tone's `ms` deadline and the ring stay responsive
        // without waiting for a full round-robin pass.
        crate::drivers::audio::pump();

        // ── Shell turn ────────────────────────────────────────────────────────
        let _had_input = crate::shell::input::poll_once(&mut shell);

        // ── Ctrl+C: kill the foreground task ─────────────────────────────────
        // The request is raised by the serial ISR (raw 0x03) or by the shell
        // editor (PS/2 Ctrl+C).  Thanks to the preemption watchdog the shell
        // always gets a turn here, even if the task never yields.
        if task::take_kill_request() {
            let target = unsafe {
                let last = LAST_RAN;
                if last != usize::MAX && task::task_state(last).is_some() {
                    Some(last)
                } else {
                    (0..MAX_TASKS).find(|i| task::task_state(*i).is_some())
                }
            };
            match target {
                Some(id) => {
                    crate::println!("[task {}] killed (Ctrl-C)", id);
                    task::task_kill(id);
                    unsafe { LAST_RAN = usize::MAX; }
                    shell.request_render();
                }
                None => { /* no live task — swallow the request */ }
            }
        }

        // ── WASM task turn (round-robin) ──────────────────────────────────────
        let _ran_task = run_next_task(&mut shell);

        // ── Idle: sleep until the next timer interrupt ────────────────────────
        // Commented out: unreachable — poll_once returns true unconditionally.
        // if !_had_input && !_ran_task {
        //     unsafe { core::arch::asm!("hlt", options(nomem, nostack)); }
        // }
    }
}

/// Find and step the next runnable task.  Returns true if a task was stepped.
/// Requests a shell prompt redraw after a task finishes so the prompt
/// appears below any task output rather than staying buried above it.
fn run_next_task(shell: &mut crate::shell::input::ShellState) -> bool {
    let start = unsafe { (CURSOR + 1) % MAX_TASKS };

    for i in 0..MAX_TASKS {
        let id = (start + i) % MAX_TASKS;
        if task::is_task_runnable(id) {
            unsafe { CURSOR = id; LAST_RAN = id; }
            match task::task_step(id) {
                Some(Ok(TaskResult::Completed(_))) => {
                    crate::println!("[task {}] done", id);
                    shell.request_render();
                }
                Some(Err(e)) => {
                    crate::println!("[task {}] error: {}", id, e.as_str());
                    shell.request_render();
                }
                _ => {}
            }
            return true;
        }
    }
    false
}
