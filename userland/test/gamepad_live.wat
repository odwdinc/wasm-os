(module
  ;; ── E2-epic live gamepad monitor (debug aid) ───────────────────────────────
  ;; The gamepad analog of `kbdtest`: runs as a task
  ;; (task-run gamepad_live.wasm), focuses its own window, and prints the
  ;; global gamepad bitmask whenever it *changes* — drive it with real PS/2
  ;; keys (or MCP `key_send`) to watch the keyboard→gamepad routing path
  ;; live.  This is the "verify live" tool the epic's sprints use (Sprint 1
  ;; drives the NES with the WM-routed keyboard; this monitor shows the same
  ;; bits the NES poller will read).
  ;;
  ;; Canonical mapping (kernel/src/wasm/gamepad.rs):
  ;;   arrows → D-pad   (UP 0x10, DOWN 0x20, LEFT 0x40, RIGHT 0x80)
  ;;   a → A (1)   s → B (2)   Enter → START (8)   Tab → SELECT (4)
  ;;
  ;; Ctrl-C kills the task even while focused (the router never routes it);
  ;; focus auto-clears on death.  The monitor's own input queue is not
  ;; drained — overflow drops are benign; the gamepad state is independent
  ;; of queue capacity.

  (import "env" "print"         (func $print         (param i32 i32)))
  (import "env" "print_int"     (func $print_int     (param i32)))
  (import "env" "sleep_ms"      (func $sleep_ms      (param i32)))
  (import "env" "task_self"     (func $task_self     (result i32)))
  (import "env" "input_focus"   (func $input_focus   (param i32) (result i32)))
  (import "env" "gamepad_state" (func $gamepad_state (result i32)))

  (memory 1)
  (data (i32.const 0) "live: \00")

  (func (export "main")
    (local $cur i32)
    (local $last i32)
    ;; Focus self: the keyboard router feeds this task's queue *and* the
    ;; global gamepad state (the focused path).
    (drop (call $input_focus (call $task_self)))
    ;; Startup line: confirm the monitor is alive (bitmask 0 = no input).
    (call $print (i32.const 0) (i32.const 6))
    (call $print_int (i32.const 0))
    (loop $l
      (local.set $cur (call $gamepad_state))
      (if (i32.ne (local.get $cur) (local.get $last))
        (then
          (call $print (i32.const 0) (i32.const 6))
          (call $print_int (local.get $cur))
          (local.set $last (local.get $cur))))
      (call $sleep_ms (i32.const 20))
      (br $l)))
)