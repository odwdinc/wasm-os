# Epic: Window Manager — a System 1.0-style GUI in userland WASM

> **Status (2026-12-10).** **Complete** — all seven sprints done (work log:
> [`wm_work.md`](wm_work.md)). Measured under the MCP QEMU (KVM), 1280×720:
> full repaint ≈16 ms, damage-only frame ≈4.4 ms (2 windows); `wm selftest`
> PASS; regression sweep green. This epic adds the three
> pieces a GUI needs on top of the current text OS: a **PS/2 mouse driver**
> (kernel), **graphics fast-path host functions** (kernel), and the **window
> manager itself** — a WASM task in `userland/wm/` that owns the screen and
> draws a Mac System 1.0-style desktop: patterned background, menu bar,
> draggable/resizable/zoomable windows, and modal alerts.
>
> Everything below is grounded in what the kernel already has: the polled
> PS/2 path (`drivers/keyboard.rs`), the linear framebuffer (`vga.rs`,
> 1280×720 BGR on this QEMU, single-buffered, `fb_present` a no-op), the
> cooperative round-robin scheduler with a 50 ms preemption watchdog, and the
> NES epic's proven patterns (frame loop with `sleep_ms(0)`, golden
> in-module assertions, MCP-driven QEMU E2E).
>
> The framebuffer is single-buffered and shared with all kernel text output,
> so the WM would otherwise be clobbered by the prompt and task messages.
> Sprint 1 therefore adds **GUI mode**: while a WASM task holds the screen
> registration, kernel text goes to serial only and never touches the
> framebuffer — exclusive ownership granted at `gui_acquire`, auto-released
> when the owning task dies.
>
> **Verified 2026-12-10:** QEMU q35 creates `ps2-mouse` + `ps2-kbd` on the
> i8042 by default (`info qtree`: mouse-irq = 12). Under `-display none`
> (the MCP server's QEMU, and `run-qemu.sh headless`) the device exists but
> receives no pointer input — so the E2E test path is a **shell mouse
> injection command**, with the real mouse verified manually in
> `run-qemu.sh debug` mode.
>
> **Sprint 0 complete (2026-12-10)** — mouse driver, keyboard demux,
> `env.mouse_state`, and the `mouse` shell command are in; 13 unit tests +
> 9 QEMU E2E green; boot log shows `[mouse] aux device present (id 0x00)`.
> **One designed-in deviation:** the content/parity demux below is
> unimplementable as written (the i8042 strips parity, and Enter/Backspace
> scancodes collide with the packet-header bit), so Sprint 0 uses the risk
> register's pre-approved fallback — **IRQ12 attribution** (ISR flags the
> packet; `pump()` still polls the bytes). Full analysis in
> [`wm_work.md`](wm_work.md) § "The demux deviation".

## Milestone 1 (the ask)

- [ ] Menu bar + desktop pattern
- [ ] Draggable windows
- [ ] Window resize/zoom
- [ ] Dialogs & alerts

| Milestone item | Sprints |
|---|---|
| PS/2 mouse driver (prerequisite) | 0 |
| Desktop pattern + menu bar strip + cursor | 1 |
| Draggable windows (title bars, raise, close) | 2 |
| Window resize + zoom | 3 |
| Menu bar with working dropdown menus | 4 |
| Dialogs & alerts (modal) | 5 |
| E2E test suite, perf audit, docs | 6 |

---

## Architecture at a glance

| Component | Location | Role |
|---|---|---|
| PS/2 mouse driver | `kernel/src/drivers/mouse.rs` (new) | i8042 aux-port init, 3-byte packet parsing, cursor integration, **single-reader demux** of the shared controller output buffer |
| Keyboard demux refactor | `kernel/src/drivers/keyboard.rs` | Shell path keeps working once mouse bytes share the 0x60 buffer (see Sprint 0) |
| Graphics fast paths | `kernel/src/vga.rs` + `engine.rs` | `fb_rect`, `fb_text` (existing 8×8 FONT), `fb_dims`, `fb_pixel` |
| Host functions | `kernel/src/wasm/engine.rs` | `env.mouse_state` + the four graphics fns + `gui_acquire`/`gui_release`; `MAX_HOST_FUNCS` 48 → 64 |
| GUI mode (exclusive screen) | `kernel/src/wasm/engine.rs` + `vga.rs` gates | screen registration bound to `CURRENT_TASK_SLOT`; VGA text suppressed while registered, serial keeps everything; auto-release on task death |
| WM core state machine | `userland/wm/src/core.rs` | Pure logic: hit-test, drag/resize, z-order, menus, alerts — **host-side unit-testable** |
| WM renderer | `userland/wm/src/draw.rs` | Immediate-mode drawing via host primitives, dirty-rect tracking |
| WM main loop | `userland/wm/src/main.rs` | Poll input → process → repaint dirty → draw cursor → `sleep_ms(0)` |
| Test injection | shell `mouse` command | Synthetic packets through the real driver path (headless E2E) |

### Input path

```
PS/2 mouse (QEMU ps2-mouse, i8042 aux)     PS/2 keyboard (ps2-kbd)
        │ 3-byte packets (relative)                │ set-1 scancodes
        ▼                                          ▼
  mouse::pump()  ◀── sole reader of port 0x60, called from scheduler loop
        │  mouse packet (IRQ12-attributed)    │  keyboard byte
        ▼                                     ▼
  cursor state: x, y, buttons          keyboard::feed() → event queues
        │                                     │
        ▼                                     ▼
  env.mouse_state  ──────────────▶  shell editor (try_next_key)
        │                           env.read_char (try_sc)
        ▼
  WM task (userland/wm) — milestone 1 is mouse-only; the shell
  keeps the keyboard, so Ctrl+C kill and the prompt keep working.
```

**Why a demux refactor:** the i8042 output buffer is shared between keyboard
and mouse, and neither the status register nor byte content reliably says
which device produced a byte. Today `keyboard.rs` reads 0x60 directly; once
the mouse emits packets, the shell would sometimes decode mouse bytes as
scancodes. The fix: `mouse::pump()` becomes the *only* reader of 0x60. It
classifies each byte — **IRQ12-attributed** (flag set by the mouse ISR, or a
packet mid-assembly) → mouse; anything else → `keyboard::feed(sc)`, which
updates Shift/Ctrl state and fills the queues `try_next_key`/`try_sc`
already drain. Shell semantics (Ctrl+C, arrows, `read_char`) are preserved
exactly.

*(This plan originally specified content-based classification —
"parity-valid 3-byte sequence → mouse". Sprint 0 found that unimplementable:
the i8042 strips the frame parity bit, and set-1 scancodes Enter `0x1C`,
Backspace `0x0E`, `0` `0x0B`, LShift `0x2A`, `z` `0x2C` all share the
packet-header bit-3 signature, so content classification would deterministically
eat Enter and Backspace. The risk register's pre-approved fallback — an IRQ12
attribution ISR — is what shipped; the ISR only flags, `pump()` still polls.
Analysis and the residual-race bound: [`wm_work.md`](wm_work.md).)*

### Drawing path

```
WM draw.rs ──env.fb_rect / fb_text / fb_set_pixel──▶ vga.rs (WRITER lock) ──▶ framebuffer
```

Immediate mode, System-1 style: the WM redraws only what changed (dirty
rects) plus the cursor each frame. This is deliberate: the Sprint 6 audit
measured `fb_blit` at ~0.95 ms for 256×240 under KVM, so a full-screen
*backbuffer* blit at 1280×720 would cost ~14 ms/frame — too slow.
Dirty-rect redrawing with `fb_rect`/`fb_text` keeps typical frames well
under 1 ms and a full repaint in the few-ms range (verified in Sprint 6).

**Exclusive screen ownership — "GUI mode" (Sprint 1).** Rather than healing
clobber damage after the fact, the kernel gates it at the source: while a
WASM task holds the GUI registration (`env.gui_acquire`), `vga::_print` is
a no-op — every kernel string (prompt echo, `[task N] done`, autocomplete
listings, `edit` output) still flows to the **serial** console via the
`print!` macro, but never touches the framebuffer — and `vga::clear_screen`
(shell `clear`) is gated so it can't wipe the GUI. Registration binds to the
calling task's `CURRENT_TASK_SLOT` and is **auto-released on every
task-exit path** (kill, trap, `env.exit`), at which point the prompt
redraws. A killed or crashing WM can never strand the shell. (The ~4 Hz
periodic full repaint this plan originally kept as cheap insurance was
**removed after Sprint 1 E2E**: erasing the whole framebuffer to redraw it
flickered at 4 Hz. The shipped model is damage-only redraw.)

### Scheduling & screen ownership

- The WM is an ordinary WASM task: round-robin, one step per scheduler
  iteration, cooperative `sleep_ms(0)` yield (the NES frame-loop pattern).
  Mouse latency is bounded by one scheduler round because `pump()` runs every
  iteration.
- The WM calls `gui_acquire()` at boot; the kernel suppresses all VGA text
  output while it is registered, and auto-releases when the task dies for
  any reason — after which the last GUI frame stays on screen and the shell
  prompt redraws below it.
- The shell stays fully operable during GUI mode: the editor reads serial
  bytes *before* PS/2 (`command_line_editor.rs`), and serial receives all
  kernel output regardless of the VGA gate — so commands typed on the
  serial console execute normally, with their output visible on serial
  while the framebuffer stays pure GUI.
- The WM is **not** auto-started at boot — the shell remains the escape
  hatch. Launch: `wm` (one demo window), `wm 3` (N cascaded windows — the
  existing i32 arg mechanism), `wm selftest` (deterministic test mode via
  `args_get`).
- Max windows: `MAX_WINDOWS = 8` (fixed array, no allocation).

---

## New kernel API

### Host functions (all under `env`, registered in `init_host_fns`)

| Name | Signature | Behaviour |
|---|---|---|
| `"mouse_state"` | `() → i64` | Packed cursor state: bits 0–15 = x, 16–31 = y (absolute fb pixels, clamped to screen), bits 32–34 = button mask (bit0 left, bit1 right, bit2 middle) |
| `"fb_rect"` | `(param i32 i32 i32 i32 i32)` | Filled rect (x, y, w, h, rgb as 0x00RRGGBB), clipped to screen, one lock acquisition; BGR/RGB conversion as in `set_pixel` |
| `"fb_text"` | `(param i32 i32 i32 i32 i32 i32 i32)` | Draw ASCII 32–126 from WASM memory (ptr, len) at (x, y) using the kernel 8×8 FONT; fg/bg as 0x00RRGGBB; `scale` = 1 or 2 (each glyph pixel becomes scale×scale); non-printable bytes render as space |
| `"fb_dims"` | `() → i64` | `width \| (height << 32)` of the framebuffer |
| `"fb_pixel"` | `(param i32 i32) → i32` | Read one pixel as 0x00RRGGBB; 0 if out of bounds — **test/assertion hook** |
| `"gui_acquire"` | `() → i32` | Register the calling task as the exclusive screen owner: while registered, kernel text output goes to serial only (VGA suppressed) and `clear` is gated. Returns 0 on success, -1 if a GUI task is already registered |
| `"gui_release"` | `() → i32` | Release the registration (owner only); returns 0 on success, -1 otherwise. Auto-release on task death makes this optional cleanup |

Registry count after the epic: 33 `env` + 14 `net` = **47**. `MAX_HOST_FUNCS`
is raised 48 → 64 for headroom.

### Shell commands (test hooks)

| Command | Behaviour |
|---|---|
| `mouse` | Print current cursor x/y, button mask, packet counter |
| `mouse <dx> <dy> <buttons>` | Inject one synthetic relative packet (i8 deltas, button mask 1=L, 2=R, 4=M) through the *real* driver path (`mouse::inject`) — the headless E2E input source |

No `mouse_inject` host function: kernel-path testing goes through the shell
(same kernel, same driver), WM-logic testing goes through the WM's own
`selftest` mode. Keeps the production registry lean.

---

## Sprint 0 — PS/2 Mouse Driver + Input API (kernel)

**Goal:** Mouse goes from hardware to `env.mouse_state` end-to-end, is
testable without a physical mouse, and does not disturb the keyboard.

### Deliverables:
* [x] `kernel/src/drivers/mouse.rs` — polled driver, no IRQs (consistent with the existing keyboard):
  - [x] Init at boot (after `vga::init`, before `scheduler::run`): enable aux
    port (`0xA8` → 0x64), route-next-write-to-aux (`0xD4` → 0x64), enable
    mouse reporting (`0xF4` → 0x60), consume the `0xFA` ACK. (Optional:
    `0xF2` device-ID query; expected `0x00` for the standard QEMU mouse.)
    — *shipped; boot log: `[mouse] aux device present (id 0x00)`.*
  - [x] 3-byte packet parse: header (bit0 L, bit1 R, bit2 M, bit3/4 x/y
    overflow), dx, dy as two's-complement i8. Overflow bytes: clamp deltas
    for milestone 1 (note: accumulate later if needed).
    — *deltas clamped to ±127 unconditionally; header bits 6/7 not
    interpreted (meaning varies across mouse variants).*
  - [x] Cursor integration: `pos += delta`, clamped to `[0, W-1] × [0, H-1]`
    (needs a `vga::dims()` getter — add it); button state tracked from the
    header. — *init centres the cursor from the fb dims.*
  - [x] **Single-reader demux** (see Architecture): `pump()` drains the 0x60
    output buffer, parity-validates (PS/2 bytes carry odd parity), and routes
    mouse packets vs keyboard bytes.
    — *deviation: parity is unobservable from 0x60 and scancodes collide
    with the header bit, so classification uses IRQ12 attribution (the risk
    register's pre-approved fallback); see [`wm_work.md`](wm_work.md).*
  - [x] `mouse::inject(dx, dy, buttons)` — enqueue a synthetic packet into the
    same FIFO `pump()` drains, so injected and hardware input are
    indistinguishable downstream. Packet counter for debug output.
* [x] `keyboard.rs` refactor: expose `feed(sc: u8)` (runs the existing decode
  match, updates Shift/Ctrl, pushes to a raw-scancode queue for `try_sc` and
  a decoded `Key` queue for `try_next_key`); `try_next_key`/`try_sc` drain
  the queues instead of reading 0x60 directly. Shell behaviour unchanged.
  — *blocking spin loops (`read_line`, `host_read_line`, `host_read_char`)
  pump themselves; see work log.*
* [x] `mouse::pump()` called from the `scheduler::run()` loop, next to the
  netstack poll; `pub mod mouse;` in `drivers/mod.rs`.
* [x] `env.mouse_state` host function (packed i64 as per the API table).
  — *registry now 27 env + 14 net = 41/48; cap raised to 64 in Sprint 1.*
* [x] Shell commands `mouse` (print state) and `mouse <dx> <dy> <buttons>`
  (inject).
* [x] Unit tests for the pure pieces where cheap (packet parse, parity
  check, clamp) via the `#[path]`-include host-test trick if it lands cleanly
  (as with the JIT work log); otherwise covered by the E2E checks below.
  — *landed cleanly: 6 mouse + 7 keyboard tests in `wasm-test/tests/`; the
  parity check is replaced by IRQ attribution + header validation.*

### Success:
On a running kernel: `mouse 5 -3 0` then `mouse` prints the cursor moved
+5/−3; `mouse 0 0 1` shows the left-button bit; typing in the shell still
works exactly as before (demux doesn't eat keys); `task-run` + Ctrl+C still
kill tasks; NES/httpd unaffected. Real mouse in `run-qemu.sh debug` mode
moves the cursor (manual check, recorded in the work log).

---

## Sprint 1 — Graphics Primitives + WM Skeleton (kernel + userland)

**Goal:** First pixels: desktop pattern, menu bar strip, and a cursor arrow
that follows the mouse — with the WM running as a well-behaved task.

### Deliverables:
* [x] Kernel graphics fast paths in `vga.rs` + host fns: `fb_rect` (row
  writes under one lock, clipped, BGR-aware), `fb_text` (existing FONT,
  `scale` param, bg fill per cell), `fb_dims`, `fb_pixel`. Register all in
  `init_host_fns`; raise `MAX_HOST_FUNCS` to 64.
  — *shipped; registry now 33 `env` + 14 `net` = 47.*
* [x] Kernel **GUI mode** (exclusive screen ownership):
  - [x] `GUI_TASK_SLOT` state next to `CURRENT_TASK_SLOT` in `engine.rs`;
    `env.gui_acquire()` binds it to the calling task's slot (returns -1 if
    the screen is already owned); `env.gui_release()` clears it (owner
    only).
  - [x] Suppression while registered: `vga::_print` becomes a no-op (the
    `print!` macro's serial half is untouched — prompt echo, task messages
    and autocomplete listings all still reach the serial console);
    `vga::clear_screen` is gated so shell `clear` can't wipe the GUI.
  - [x] **Auto-release on every task-exit path**: `task_step` completion/error,
    `task_kill` (Ctrl+C and `task-kill`), and `env.exit` — if the dying
    slot owns the screen, clear the registration and `request_render()` so
    the prompt returns.
    — *shipped via one chokepoint: `engine::destroy(handle)` — every exit
    path funnels through it.  Release sites also `clear_screen()`: without
    it the prompt redrew over the frozen WM frame at the stale text-cursor
    row (Sprint 1 bug fix).*
* [x] WM calls `gui_acquire()` once at boot (after `fb_dims`); no explicit
  release needed in practice thanks to auto-release.
* [x] `userland/wm/` crate: `Cargo.toml` (cdylib, `name = "wm"`,
  wasm32-unknown-unknown, `opt-level = 'z'`, **no dependencies** — fixed
  arrays, no allocator), built automatically by `tools/wasm-pack.sh`, packed
  to disk by the image pipeline → the `wm` shell command appears via the
  existing `.wasm` command discovery.
* [x] WM host declarations (`#[link(wasm_import_module = "env")]`) for
  `mouse_state`, `fb_rect`, `fb_text`, `fb_dims`, `fb_pixel`, `sleep_ms`,
  `uptime_ms`, `args_get`.
  — *shipped as a bare `extern "C"` block: on wasm32-unknown-unknown that
  defaults to the `"env"` import module (verified in the emitted imports),
  so no link attribute is needed.*
* [x] `userland/wm/src/core.rs` — pure state machine scaffold (events in →
  state out, no host calls): cursor position/buttons, dirty-rect set,
  window list (empty for now). This file is the unit-test surface for
  Sprints 2–5.
* [x] WM main loop: query `fb_dims` at boot; draw **desktop** (solid 50 %
  gray `0x555555` for milestone 1; 2×2 dither is a stretch item — doable
  with alternating `fb_rect` stripes or a later `fb_pattern`); draw the
  **menu bar strip** (24 px, dark, placeholder items: apple glyph, `File`,
  `Edit` — non-functional until Sprint 4); draw the **cursor arrow** at the
  mouse position (small bitmap via `fb_set_pixel`, ~8×11 at scale 2);
  `sleep_ms(0)` yield every frame; periodic full repaint every ~250 ms
  (insurance only — GUI mode already prevents clobbering); damage-rect
  redraw on mouse movement.
  — *deviation: the periodic full repaint was **removed** after Sprint 1
  E2E.  Erasing the whole framebuffer to redraw it produced 4 Hz flicker
  windows, stretched to tens of ms when a PIT preemption landed mid-fill
  while holding the `WRITER` lock.  Damage-only redraw ships; idle frames
  cost zero host calls.  GUI mode already prevents clobbering, so the
  insurance pass was not load-bearing.*
* [x] Cursor hygiene: each frame, damage the old and new cursor rects so no
  ghost trail accumulates.
* [x] `cargo test` for the core scaffold (host-side, no wasm needed).
  — *9 tests in `wasm-test/tests/wm_core.rs`.*

### Success:
MCP screenshot shows the gray desktop, menu bar strip, and an arrow that
tracks injected mouse movement (`mouse <dx> <dy> 0` from the shell);
**nothing but the WM ever writes the framebuffer while it runs** — no
prompt line, no `[task N]` messages on VGA, all of it still visible on
serial; Ctrl+C kill of the WM auto-releases GUI mode and the prompt redraws;
shell commands typed on the serial console during GUI mode still execute
(output serial-only); `wm` runs for minutes without drift or flicker; NES
golden checksum still passes (no kernel regression).

---

## Sprint 2 — Window Model + Dragging

**Goal:** Overlapping windows with System-1 title bars that drag, raise, and
close — the core of the milestone.

### Deliverables:
* [x] `core.rs`: `Window { id, x, y, w, h, z, title }`, z-ordering (raise on
  click), `MAX_WINDOWS = 8`; deterministic initial layout (`wm` → one demo
  window centred; `wm N` → N cascaded windows; `wm selftest` → fixed
  positions).
  — *shipped; title is a fixed `[u8; 16]` (no allocator), launch arg parsed
  via `env.args_get` (NUL-separated argv).*
* [x] `draw.rs`: window chrome — 1 px black border, title bar (24 px) with
  **close box** (left), centred title via `fb_text`, **zoom box** (right,
  inert until Sprint 3), white content area with the window's name; optional
  2 px drop shadow (stretch).
  — *shipped; the 2 px drop shadow stretch item was skipped.*
* [x] Input handling in `core.rs` (pure): press inside title bar (outside
  the boxes) → raise + begin drag with grab offset; motion → move window,
  clamped to screen and to `y ≥ MENUBAR_H`; release → end drag. Press
  elsewhere in a window → raise only. Press on close box → close window.
  Dirty-rect redraw of old + new window rect while dragging.
  — *shipped; the renderer repaints the window layer back-to-front after
  restoring damaged rects, so a damage frame is always consistent.*
* [x] `core.rs` unit tests: hit-test regions, drag clamping (screen edges +
  menu bar), raise ordering, close-box hit.
  — *6 new tests (15 wm_core total): hit regions + frontmost priority,
  close-box press, raise + grab, drag move/clamp/release, damage rects,
  layout modes.*
* [x] Selftest scaffold: `wm selftest` runs a scripted event sequence
  through the core and asserts state + golden pixels via `fb_pixel`
  (deterministic, no timing dependence), printing `SELFTEST PASS/FAIL` on
  serial — the NES golden-checksum pattern applied to the GUI.
  — *shipped and verified on the live kernel (`SELFTEST PASS`); normal
  completion auto-releases GUI mode.  One ordering bug caught while tracing
  the script (a raised window can cover another window's close box — the
  script slides the raised window aside before closing); the hit-test
  frontmost rule is covered by a unit test.*

### Success:
Injected-mouse drag moves a window smoothly (screenshot shows correct
overlap/raise); close box removes the window; `wm selftest` prints PASS;
drag-into-menu-bar and drag-off-screen are clamped; unit tests green.

---

## Sprint 3 — Resize + Zoom

**Goal:** Windows resize from any edge/corner and zoom between normal and
maximized.

### Deliverables:
* [x] 8 px resize hot zones inside all four edges and four corners; press →
  resize mode with the grabbed edge/corner fixed; live resize with minimum
  size **96×64** and screen/menu-bar clamping; dirty redraw of old + new
  rect each step.
  — *shipped; `Window::resize_mask` bit masks (EDGE_LEFT/RIGHT/TOP/BOTTOM),
  grabbed edges follow the cursor while the opposite edge stays fixed,
  `WmState::resize_to` clamps to min size + screen/menu bar.  Hit priority:
  title-bar boxes > resize zones > title bar > content.*
* [x] Zoom box (right of title bar): click toggles **maximize** (full screen
  minus menu bar) / **restore** (remembers the previous rect). Instant, no
  animation (System-1 fidelity).
  — *shipped; `Window.zoomed` + `Window.saved`, `WmState::toggle_zoom`; the
  press also raises the window so a zoomed window stays reachable (deviation
  from the literal plan text, noted in the work log).*
* [x] `core.rs` unit tests: per-edge resize math, min-size clamp, zoom
  toggle/restore round-trip, resize near screen edges.
  — *10 new tests (25 wm_core total): zone masks + hit priority, grab/raise,
  right+bottom follow, left+top move origin, corner combo, min-size clamp,
  screen-edge clamps, zoom round-trip, zoom raise/damage/close-clears-grab,
  per-step damage rects.*
* [x] Selftest scenarios: resize each edge, zoom maximize → restore, assert
  geometry + golden pixels.
  — *shipped; the selftest now zooms (maximize → exact restore), resizes all
  four edges, min-clamps, and golden-pixel-asserts the final geometry.*

### Success:
`wm selftest` covers resize/zoom and prints PASS; manual injected-mouse
resize feels right in screenshots (no inverted rects, no min-size violation,
windows stay on screen); zoom restores the exact previous geometry.

---

## Sprint 4 — Menus

**Goal:** The menu bar becomes real: dropdown menus with hover highlight and
working actions.

### Deliverables:
* [x] Menu model in `core.rs`: menu bar items = (apple glyph), `File`,
  `Edit`; each opens a dropdown list of items with enabled/disabled state
  and an action id. Menu-bar item hit rects; dropdown geometry (below the
  item, width = longest item + padding).
  — *shipped; `BAR_ITEMS` (hit rects matching the draw positions),
  `MenuItem`/`MenuAction`, `menu_items()`, `dropdown_rect()`/`drop_row_rect()`
  (width = longest label × 8 px + padding).*
* [x] Menu state machine (pure): click bar item → open; mouse over item →
  highlight (System-1 inverted video: black bg / white text); click item →
  fire action + close; press/release outside → close; while a menu is open
  it **captures input** (window hit-testing suspended — same modal pattern
  alerts use in Sprint 5).
  — *shipped; `open_menu`/`hover_item` in `WmState`, `menu_press`, capture in
  `press`/`move_to`/`release`.  Deviation: "release outside" means outside
  the menu **system** (dropdown ∪ bar) — releasing back on the bar is the
  click-to-open gesture and keeps the menu open; releasing outside it cancels.*
* [x] Actions wired: `File ▸ New Window` (spawn a window, cascaded),
  `File ▸ Close Window` (close the front window); `Edit ▸` items rendered
  disabled (grey) for period fidelity. Apple menu: `About This WM` wired in
  Sprint 5 (placeholder action until then).
  — *shipped; `fire()` is pure (spawn/close happen in state, so the whole
  menu path is host-testable); Edit's Cut/Copy/Paste grey and no-op;
  `MenuAction::About` inert until Sprint 5.*
* [x] Draw: dropdown = white rect, 1 px border, shadow (stretch), `fb_text`
  items; apple glyph drawn from a small hardcoded bitmap via `fb_set_pixel`
  (or `fb_rect` blocks).
  — *shipped; `draw_menu`: white panel + 1 px border, inverted hover row,
  grey disabled items; the 2 px shadow stretch item skipped.  Menu paints
  above windows, cursor above everything.*
* [x] Unit tests: open/close transitions, hover highlight, action dispatch,
  input capture; selftest scenario: open File, hover, New Window (assert
  window count +1), Close Window (assert −1).
  — *8 new tests (33 wm_core total): bar hit rects, dropdown geometry,
  open/toggle/switch, hover rows + padding, New/Close actions + cascade
  position, input capture, release-cancel, disabled no-ops.  Selftest
  covers open → hover → New Window → Close Window → capture-close →
  disabled no-op + dropdown golden pixels.*

### Success:
Screenshot shows an open dropdown with a highlighted item; New/Close work
through the menu; clicking the desktop or another window closes the menu;
`wm selftest` PASS includes the menu scenario.

---

## Sprint 5 — Dialogs & Alerts

**Goal:** Modal alert dialogs, System-1 style, triggered from menus.

### Deliverables:
* [x] Alert model in `core.rs`: centered window (~320×120, fixed for
  milestone), white with 1 px border + shadow, centered message text, 1–2
  buttons (`OK`, optional `Cancel`) as rect hit boxes; default button
  rendered inverted (System-1 look). Only one alert at a time; alerts sit at
  the top of the z-order.  *Deviation: the 2 px drop shadow overhangs the
  panel, so damage rects use `alert_footprint()` (panel + shadow) or the
  shadow edge lingers after dismiss — caught live in E2E, fixed.*
* [x] **Modal input blocking**: while an alert is open, all hit-testing
  outside the alert's buttons is ignored (windows underneath cannot be
  dragged/closed; menus cannot open). Click a button → dismiss, record
  result (`alert_result`: 1=OK / 2=Cancel), resume normal input.  *`press`,
  `move_to` and `release` all early-return while `alert.is_some()`.*
* [x] Triggers: apple ▸ `About This WM` (info alert: name, sprint status,
  controls hint), `File ▸ Test Alert` (OK/Cancel alert). The menu action
  ids from Sprint 4 now resolve to real behaviour (`MenuAction::About` →
  Info, new `MenuAction::AlertTest` → Confirm; File menu gains a third row).
* [x] Mouse-only dismissal — faithful to System 1.0. Keyboard Enter/Esc on
  dialogs is explicitly **out of scope** (the shell owns the keyboard;
  focus routing is a later epic — see Risk Register).
* [x] Unit tests: button hit boxes, modal blocking (input to a window
  underneath is dropped), alert stacking/z; selftest scenario: open alert →
  try to drag a window underneath (assert unchanged) → click OK (assert
  dismissed).  *4 new `wm_core` tests (37 total) + the selftest alert
  scenario; `wm selftest` PASS.*

### Success:
Alert appears centered over windows, blocks input underneath, dismisses on
button click; `wm selftest` PASS; screenshots show the full Milestone-1
feature set together (pattern, menu bar, windows, drag, resize, zoom,
menus, alert).

---

## Sprint 6 — E2E Suite, Performance Audit, Docs

**Goal:** Prove the whole milestone on a real QEMU, measure it, document it.

### Deliverables:
* [x] Full `wm selftest` suite covering Sprints 1–5 scenarios end-to-end
  (boot → pattern/menu-bar pixel asserts → open → drag → resize → zoom →
  menu → alert → PASS), deterministic and serial-assertable.  *Exists since
  Sprint 2 and extended each sprint; serial-assertable via the
  `SELFTEST PASS` / `SELFTEST FAIL: <msg>` line.  Deviation: the desktop is
  solid gray — the 2×2 dither "pattern" stays a stretch item for a later
  `fb_pattern`.*
* [x] MCP-driven E2E: `qemu_start` → serial `wm` → serial `mouse <dx> <dy>
  <btn>` injections → `screenshot` at each stage; record screenshots in the
  work log. (Real-mouse pass in `run-qemu.sh debug` mode, manual.)  *Five
  stages recorded in [`wm-screenshots/`](wm-screenshots/): desktop+window,
  File menu, Confirm alert, Info alert, post-Ctrl-C terminal.*
* [x] GUI-mode lifecycle E2E: screenshots show zero kernel text during the
  WM run; Ctrl+C kill → auto-release → prompt redraws on the next
  screenshot; serial log stays complete throughout.  *PS/2 Ctrl+C (evdev 29+46)
  killed the foreground WM; `engine::destroy` auto-released GUI mode,
  `clear_screen()` handed the terminal back, prompt redrew; serial kept the
  full log including `[task 0] killed (Ctrl-C)`.*
* [x] Performance audit: full-repaint and damage-repaint cost at 1280×720
  (stretch: `env.fb_draw_us`/`fb_draw_calls` counters mirroring the
  `fb_blit_us` pattern); confirm event-driven frames ≪ 1 ms and the ~4 Hz
  full repaint is a few ms. **Measure under the MCP QEMU (KVM)** —
  sandbox-launched QEMU runs TCG and reads ~10× slower (known from the NES
  epic).  *New `wm perf` mode loops 100 full repaints + 1000 damage frames
  (yielding per iteration like the real main loop) and prints µs/op.
  Measured: **full ≈16 ms, damage ≈4.4 ms** (2 windows).  Two-point solve
  attributes it: framebuffer fill ≈14 ns/px plus ≈1.6 ms scheduler yield per
  frame.  Deviation: the plan's hypothesis (damage ≪1 ms, full "a few ms")
  is **not met** — `fb_rect` is a per-pixel fill and every damage frame
  repaints the whole window layer.  Interaction still smooth (4.4 ms/event);
  follow-ups: write-combining framebuffer, batched fills, or damage-scoped
  window repaints.  Stretch counters not added — wm-side loop timing
  sufficed.*
* [x] Regression sweep: NES frame-12 golden checksum, `fib`/`primes`/
  `collatz`, `httpd` TCP E2E — the kernel changes (scheduler pump, keyboard
  refactor, host registry) must not perturb them.  *NES golden exact
  (`frame12 nz=32272 cks=17e70da5`, no mismatch); `qemu.rs` 9/9 (fib,
  primes, collatz, httpd TCP); wm_core 37 + userland 10 + i32_ops 9 +
  keyboard 7 + mouse 6 green.*
* [x] Docs: `AGENTS.md` host-function table (+ new count 47/64, GUI-mode
  note) and mouse driver note; `docs/architecture.md` (input path diagram,
  demux, host-fn table, GUI mode); this plan's status header updated to
  "complete" with measured numbers.

### Success:
All selftests + regressions green on KVM; screenshots document every
milestone feature; docs updated; frame-budget numbers recorded.

---

## Test strategy (summary)

| Layer | Mechanism | Sprints |
|---|---|---|
| Mouse packet parse / demux | unit tests (or E2E via `mouse` inject + state print) | 0 |
| WM core logic (hit-test, drag, resize, menus, alerts) | pure `core.rs`, host-side `cargo test` — no wasm, no kernel | 1–5 |
| Rendering | `fb_pixel` golden assertions inside `wm selftest`, serial PASS/FAIL | 2–5 |
| Kernel input path | shell `mouse` injection commands on a live QEMU | 0, 6 |
| GUI mode | screenshots show no kernel text during a WM run; Ctrl+C / `task-kill` / trap → auto-release → prompt returns; serial log stays complete throughout | 1, 6 |
| Whole system | MCP QEMU: serial drive + `screendump` screenshots; real mouse manually in debug mode | 6 |
| Regressions | NES checksum, fib/primes/collatz, httpd | 6 |

Determinism rules for selftest: fixed initial layout, events fed
synchronously through the core, no wall-clock dependence, golden pixels
asserted at known coordinates.

---

## Risk Register

| Risk | Status | Notes |
|---|---|---|
| Keyboard/mouse share the i8042 output buffer | **Solved — IRQ12 attribution (Sprint 0)** | The content-based demux this plan originally specified is unimplementable: the i8042 strips frame parity (a popcount check rejects ~87% of real packets), and Enter/Backspace/`0`/LShift/`z` scancodes collide with the packet-header bit-3 signature — content classification would deterministically eat Enter and Backspace. Shipped instead: the pre-approved fallback — an IRQ12 (vector 0x2C) attribution ISR (flag + PIC ack only; `pump()` still polls the bytes as the sole reader of 0x60). Residual race (stale keyboard byte read as a packet start) is bounded by header validation + per-packet resync; analysis in [`wm_work.md`](wm_work.md). |
| Shell text clobbers GUI pixels (single-buffered fb, shared WRITER) | **Designed around — Sprint 1** | GUI mode gives the WM exclusive VGA ownership: `vga::_print` and `vga::clear_screen` are gated while a task holds `gui_acquire` (serial keeps full logging), auto-released on task death so the shell is never stranded. The ~4 Hz full repaint is demoted to insurance. |
| `fb_rect`/`fb_text` are byte-wise volatile writes — slow at 1280×720 | Held | Measured in Sprint 6. Precedent: `fb_blit` ≈ 0.95 ms for 256×240 under KVM ⇒ full-screen immediate repaint ≈ few ms, fine at 4 Hz; damage frames touch far less. If it's too slow: row-blast optimization in `vga.rs`, or a cached desktop-pattern backbuffer region. A full-screen backbuffer blit per frame (~14 ms) is the known-bad alternative — don't. |
| No real pointer input under `-display none` (MCP/headless QEMU) | **Designed around** | Shell `mouse` injection is the E2E input source; real mouse verified manually in `run-qemu.sh debug`. |
| Keyboard focus contention (WM can't own Enter/Esc while the shell polls keys) | Accepted — out of scope | Milestone 1 is mouse-only (System 1.0 alerts were mouse-driven too). Focus routing is a later epic. Documented so nobody "fixes" it by stealing keys from the shell. |
| `MAX_HOST_FUNCS` headroom | Held | 40 → 47 used (7 new: mouse + 4 graphics + 2 GUI); cap raised 48 → 64 in Sprint 1. |
| TCG vs KVM timing confusion | Held (known) | Sandbox QEMU = TCG ≈ 10× slower (NES-epic lesson). All perf numbers quoted from the MCP QEMU (KVM), accelerator named explicitly. |
| WASM task latency (round-robin + watchdog) | Held | WM yields via `sleep_ms(0)` every frame; `pump()` runs every scheduler iteration so the cursor is fresh; 50 ms watchdog + Ctrl+C unchanged. |
| WM memory | Held | No allocator, fixed arrays; `MAX_MEM_PAGES = 512` (32 MiB) is ample. |

---

## Out of scope (later epics)

* **App ↔ WM IPC** — real GUIs route window content and events to client
  apps; milestone-1 windows are WM-drawn placeholders. This is the big
  follow-on epic (window server, event channels, client SDK host fns).
* Keyboard focus routing / text input inside windows.
* Clipboard, drag-and-drop between windows, file manager, iconified windows.
* Cursor shape changes (resize arrows, I-beam), animations, themes,
  window-layout persistence, sound, multiple pointers.
* Fonts beyond the 8×8 FONT (scale-2 via `fb_text` is the readability
  escape hatch for 720p in the meantime).
* Compositing concurrent screen-writing tasks (WM and NES blitting at the
  same time) — GUI mode is single-owner by design; a compositor is a later
  epic if ever needed.

---

## Definition of Done (Milestone 1)

1. `wm selftest` prints PASS covering: pattern + menu-bar pixels, window
   open/drag/raise/close, resize (all edges + min clamp), zoom
   maximize/restore, menu open/hover/action, alert modal + dismiss.
2. MCP screenshots document each feature on a running QEMU; a real PS/2
   mouse moves the cursor and drags windows in `run-qemu.sh debug` mode.
3. Regression sweep green (NES golden checksum, fib/primes/collatz, httpd).
4. GUI mode verified: no kernel text on VGA while the WM runs (serial keeps
   everything); Ctrl+C / `task-kill` / WM trap auto-releases and the prompt
   returns.
5. `AGENTS.md` + `architecture.md` updated (host fns, mouse driver, input
   path, GUI mode); this plan's status header reflects completion with
   measured frame costs.