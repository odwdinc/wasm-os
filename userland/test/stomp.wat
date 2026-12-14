(module
  ;; ── E4-epic regression fixture: the GUI-stomp guard's subject ────────────────
  ;; A framebuffer app that deliberately does NOT declare a window (no
  ;; `win_present` / `win_open` / `win_attach`), so its `env.fb_blit` takes the
  ;; global path.  With the WM owning GUI mode the kernel must reject that blit
  ;; (`[vga] fb_blit from task N rejected`) rather than paint over the desktop.
  ;;
  ;; `nes.wasm` used to fill this role.  It stopped qualifying the day it
  ;; migrated to self-declaration (E4 Sprint 4) — every app on disk now declares
  ;; its own window, which is exactly E4 success criterion 4 — so the guard needs
  ;; a subject that is unwindowed *by construction* instead of by some app's
  ;; current policy.  Keep this module out of any declaration work.
  ;;
  ;;   task-run stomp.wasm     (with the WM running → exactly one rejection line,
  ;;                            since the kernel's `STOMP_NOTED` is one-shot)

  (import "env" "print"   (func $print  (param i32 i32)))
  (import "env" "fb_blit" (func $fb_blit (param i32 i32 i32)))
  (import "env" "yield"   (func $yield))

  (memory 1)

  ;; A 4×4 magenta frame at 6000 (u32 LE 0x00RRGGBB = the fb_blit layout).
  (data (i32.const 6000) "\ff\00\ff\00\ff\00\ff\00\ff\00\ff\00\ff\00\ff\00")
  (data (i32.const 6016) "\ff\00\ff\00\ff\00\ff\00\ff\00\ff\00\ff\00\ff\00")
  (data (i32.const 6032) "\ff\00\ff\00\ff\00\ff\00\ff\00\ff\00\ff\00\ff\00")
  (data (i32.const 6048) "\ff\00\ff\00\ff\00\ff\00\ff\00\ff\00\ff\00\ff\00")

  (data (i32.const 6400) "STOMP blitted (unwindowed on purpose)\00")

  (func (export "main")
    (call $print (i32.const 6400) (i32.const 37))
    ;; Loop like a real app so the task stays alive for `task-kill`, and yield
    ;; each pass so the preemption watchdog never has to force-suspend it.
    (loop $again
      (call $fb_blit (i32.const 6000) (i32.const 4) (i32.const 4))
      (call $yield)
      (br $again)))
)