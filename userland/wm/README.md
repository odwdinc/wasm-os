# wm — the window manager

A System 1.0-style desktop window manager, written as a userland WASM task
that exclusively owns the screen ("GUI mode").  The WM epic built it; the DE
epic built the desktop environment (icons, console/GUI windows, task manager)
on top of it.

**Run it with `task-run wm.wasm`, not `run wm.wasm`** — under the synchronous
`run` context the WM is a foreground instance, so `env.task_spawn` returns
**-10** and icon clicks can never launch anything.

## Layout

| File | Role |
|---|---|
| `src/core.rs` | The pure state machine: windows, hit-testing, dragging, edge/corner resize, zoom, menus, alerts, cursor shapes, task-manager view.  No host calls, no allocation — the unit-test surface (`wasm-test/tests/wm_core.rs` `#[path]`-includes it; it also mirrors the kernel's `EV_*` constants and key codes so the two can't drift) |
| `src/draw.rs` | Chrome rendering, immediate mode via `fb_rect`/`fb_text` only: System-1 title bars, console terminals, the task-manager table |
| `src/lib.rs` | Host I/O, the main loop, GUI-mode acquisition, and the `wm selftest` golden-pixel run |

## Host functions used

`gui_acquire`/`gui_release` (exclusive screen), `mouse_state`, `fb_dims`,
`fb_rect`/`fb_text`/`fb_pixel`/`fb_present`/`fb_present_area` (draw + damage),
`task_spawn`/`task_kill`/`task_list`/`task_self`/`task_exit_code` (desktop +
task manager), `fs_list` (desktop icons), `console_read` (console windows),
`input_focus`/`input_push`/`input_next` (input routing), `win_attach`/
`win_blit`/`win_version` (GUI-window surfaces), `win_list` (window discovery).

## Notes

- **GUI-ness is declared by the app, not looked up by the WM.**  There is no
  `GUI_APPS` table any more (E4 Sprint 4 deleted it along with
  `gui_native_size`).  A framebuffer app calls `win_present()` then `win_open(w,
  h)` to attach its own surface, and `discover_gui()` polls `win_list` each frame
  and *promotes* that task's window once a surface appears — a frame or two
  after launch, invisible next to the app's own JIT compile.  A console app never
  declares and keeps its terminal window for good.  So adding a framebuffer app
  needs **no WM source edit**.
- **The WM only windows tasks it spawns.**  `scan_tasks` detects task death and
  feeds the task manager; it never opens a window for a task that appeared on its
  own.  `task-run nes.wasm` while the WM runs therefore shows no window — the app
  attaches a surface nobody composites, so it is invisible (desktop intact).

- **Damage-only redraw**: a *full* desktop repaint does not fit the 16 ms frame
  budget (measured 16210 µs for icons + 2 windows under KVM); the WM redraws
  only damaged rects.
- Cursor shapes are derived from the *same* `hit()` the press path uses, so a
  shape can never disagree with what pressing there would do; each shape is
  drawn with a one-pixel black outline (`dilate8_grow`) so it stays visible
  over white window content.
- Mouse events are **content-local** pixels: `(0, 0)` is the top-left of the
  window's content area; events on chrome or another window are suppressed,
  not clamped.
- Plan: [`docs/WM_Agile_plan.md`](../../docs/WM_Agile_plan.md), work log:
  [`docs/wm_work.md`](../../docs/wm_work.md).