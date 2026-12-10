# Window Manager work log

Running log of the WM epic (System 1.0-style GUI in userland WASM — plan in
[`WM_Agile_plan.md`](WM_Agile_plan.md)).  Kept here so a future session can
pick up without re-deriving.

---

## 2026-12-10 — Sprint 0: PS/2 mouse driver + input API (kernel)

**Delivered:** mouse goes from hardware to `env.mouse_state` end-to-end,
testable without a physical mouse, keyboard untouched.

| Piece | Where |
|---|---|
| Polled mouse driver (i8042 aux init, packet parse, cursor, injection FIFO) | `kernel/src/drivers/mouse.rs` (new) |
| Keyboard demux refactor: `feed(sc)` + decode queues; `try_next_key`/`try_sc` drain queues, no longer touch 0x60 | `kernel/src/drivers/keyboard.rs` |
| IRQ12 attribution ISR stub + IDT gate 0x2C + PIC unmask (IRQ12 = slave bit 4, `0xFF` → `0xEF`) | `interrupts/handlers.rs`, `interrupts/mod.rs`, `drivers/pit.rs` |
| `mouse::pump()` every scheduler iteration, before the shell's turn | `scheduler.rs` |
| Boot init after `vga::init` (cursor centred from fb dims); `vga::dims()` getter | `main.rs`, `vga.rs` |
| `env.mouse_state` host fn (packed i64: x \| y<<16 \| buttons<<32) | `wasm/engine.rs` — registry now 27 env + 14 net = 41/48 |
| Shell `mouse` / `mouse <dx> <dy> <buttons>` + help line | `shell/commands/mouse.rs` |
| Unit tests (pure logic, `#[path]`-include host trick) | `wasm-test/tests/mouse.rs` (6), `wasm-test/tests/keyboard.rs` (7) |
| E2E test: inject → cursor math → button mask → clamping sanity | `wasm-test/tests/qemu.rs::qemu_test_mouse_inject` |

Boot log confirms the device: `[mouse] aux device present (id 0x00)` — the
full init sequence (0xA8 → 0xD4 → 0xF4 → ACK → 0xD4 → 0xF2 → ACK → ID) works
against QEMU's `ps2-mouse`, ID `0x00` as the plan predicted.

### The demux deviation: IRQ12 attribution, not content classification

The plan specified a **content-based** demux: `pump()` classifies each byte
read from 0x60 ("mid-packet or parity-valid 3-byte sequence → mouse; anything
else → keyboard").  Implemented as specified, that design **deterministically
eats Enter and Backspace** and fails the plan's own success criterion
("typing in the shell still works exactly as before").  Two independent
reasons:

1. **Parity is not observable from 0x60.**  The i8042 strips the frame parity
   bit; the 8-bit data byte has odd popcount only ~50% of the time (whenever
   the transmitted parity bit was 0).  A popcount check would reject ~87% of
   well-formed 3-byte packets (any packet containing one even-popcount byte).
   Parity errors are the *controller's* to report (status-register parity
   error bit), not something a software reader can recompute.

2. **Set-1 scancodes collide with the packet-header signature.**  Standard
   mouse packets always set header bit 3 (the sync bit).  These scancodes set
   it too:

   | scancode | key | bit 3 |
   |---|---|---|
   | `0x0B` | `0` | ✓ |
   | `0x0E` | **Backspace** | ✓ |
   | `0x1C` | **Enter** | ✓ |
   | `0x2A` | Left Shift | ✓ |
   | `0x2C` | `z` | ✓ |

   A content demux consumes `0x0E`/`0x1C` as a packet start: **every Enter
   and Backspace keystroke is eaten** — commands stop executing and the shell
   editor stops editing.  No combination of "always-1" bit requirements
   separates the sets (`0x1E` = `a` also collides on bits 3+4).

The plan's risk register pre-approves the fallback — *"IRQ12 (vector 0x2C)
ISR for the mouse, which makes attribution unambiguous"* — and it bites on
the first Backspace, so Sprint 0 implements it:

- **ISR** (`mouse_isr_stub` → `mouse::mouse_irq`): acks the cascaded PIC
  (slave `0xA0` first, then master `0x20`) and sets an atomic flag + counter.
  It never reads 0x60 — the byte payload stays buffered for polling.
- **`pump()`** (sole reader of 0x60, every scheduler iteration):
  1. drains the synthetic-injection FIFO (same `process_packet` path as
     hardware — injected and hardware input indistinguishable downstream);
  2. `drain_mouse`: if the IRQ flag is set or a packet is mid-assembly,
     drains the buffer into a 3-byte assembler (resumable across pumps,
     32-reads/pump cap that re-flags for the next pump, 16 ms stale-partial
     discard); each completed packet is validated (header bit 3) and applied;
  3. `drain_keyboard`: feeds everything left to `keyboard::feed`, bailing
     out if a mouse IRQ lands mid-drain or a packet is mid-assembly.

The IRQ is used **only for attribution** — data delivery stays polled, per
the plan's consistency goal.  IRQ1 is still masked (keyboard stays polled);
IRQ12 is unmasked on the slave PIC.

**Residual race (accepted, bounded, self-healing):** a keyboard byte left in
the 8042 buffer when a mouse IRQ lands is read as the first byte of a mouse
packet.  Header validation rejects most such mis-assemblies (counted in the
`bad` debug counter); the stream resyncs on the next packet.  The window is
one pump cycle wide because `pump` runs every scheduler iteration.  A mouse
byte arriving *during* `drain_keyboard` with its IRQ still in flight can be
eaten as a scancode (lost packet, not lost keystrokes) — same bound.

**Deliberately not done:** the plan's parity validation (unimplementable,
above); header-bit 6/7 overflow interpretation (meaning varies across mouse
variants — deltas are unconditionally clamped to ±127 per the plan's
milestone-1 rule instead, which only affects saturated −128 values).

### Keyboard refactor notes

- `feed(sc)` runs the old decode logic once per byte: Shift/Ctrl state,
  release/modifier dropping, and **two** queues — raw scancodes for
  `try_sc` (`env.read_char`) and decoded `Key`s for `try_next_key` (shell
  editor, `read_line`).  Cap 16 each; overflow drops the incoming byte
  (comparable to the old hardware-buffer behaviour).
- `Key` gained `Clone, Copy, PartialEq, Debug` (queue storage + test asserts).
- **Semantics nuance:** the old `try_sc` returned Ctrl-press (`0x1D`) as a raw
  byte while the old `try_next_key` treated it as state-only — the two
  consumers disagreed.  `feed` unifies on the `try_next_key` semantics
  (state-only, never enqueued).  Shell behaviour is byte-identical; only
  `read_char`'s view of modifier *presses* changes.
- **Blocking spin loops pump themselves.**  `input::read_line` (the `edit`
  command), `host_read_line`, and `host_read_char` run outside the scheduler's
  pump cadence (the first two spin inside a blocking loop; the third inside a
  task fiber), so each calls `mouse::pump()` at the top of its loop — without
  this, PS/2 keys would never reach the queues during a spin.  Idle pump cost
  is one status-port read, the same as the old direct-0x60-read paths.

### Tests

- **Unit (host, `#[path]`-include of the real driver files):** 6 mouse
  (header sync — including the documented scancode collision, decode,
  two's-complement, ±127 clamp, `clamp_pos` edges) + 7 keyboard (chars/shift,
  **Enter+Backspace never eaten**, Ctrl+C, arrows/Tab/Delete/Home/End, raw
  queue, unknown scancode, overflow drop).  Both files compile the kernel
  source unchanged; hardware paths are cfg'd out of the `std` context.
- **E2E (QEMU, `run-qemu.sh headless`):** `qemu_test_mouse_inject` —
  `mouse 10 -7 0` moves the cursor exactly +10/−7 from the centred start,
  packet counter advances, button mask reads back, large deltas never wrap or
  go backwards, `bad` stays 0.  Full suite green: hello, arith, collatz,
  counter, fib ×2, primes, httpd (TCP), mouse — 9/9 (the typed commands also
  exercise the serial path; PS/2 keyboard-through-demux is pinned by the
  unit tests + the manual check below).
- **Regression surface:** scheduler pump insertion, keyboard refactor, PIC
  unmask, IDT gate, host registry +1 — all covered by the suite above.
  NES golden checksum is a Sprint 6 sweep item (not run here).

### Hardware path debugging: three bugs between "mouse" and a moving cursor

The first real-hardware run (`run-qemu.sh debug`, physical PS/2 mouse) showed
`packets=0 irqs=0 bad=0` — no IRQ12 at all — and moving the mouse "typed
garbage" (mouse bytes leaked into the keyboard path).  Root-caused as **three
independent bugs**, all in the bring-up path, none visible to the injection
E2E test (which feeds `process_packet` directly and never touches the
controller, PIC, or wire conventions):

1. **IRQ2 cascade masked** (`drivers/pit.rs`).  `pic_remap` wrote the master
   IMR as `0xEE`, masking bit 2 — the slave-PIC cascade line.  Every slave IRQ
   (8–15, including IRQ12) was unreachable regardless of the slave's own mask.
   Fixed to `0xEA` (unmask IRQ0 timer, IRQ2 cascade, IRQ4 COM1).  The slave
   IMR `0xEF` (unmask IRQ12) was already correct but inert without the cascade.

2. **Controller mode register never written** (`drivers/mouse.rs::init`).  This
   was the real "irqs stay 0" cause even after the cascade fix.  The i8042
   asserts IRQ12 only when *all three* hold: output buffer full, mouse-data
   pending, **and mode-register bit 1 (`KBD_MODE_MOUSE_INT`) set**.  The init
   sequence sent `0xF4` (enable *device* packet generation) but never wrote the
   controller mode byte, so packets streamed into the buffer and the controller
   never raised the line.  Confirmed against QEMU `hw/input/pckbd.c`
   (`irq_mouse_level` is gated on `s->mode & KBD_MODE_MOUSE_INT`; only a `0x60`
   WRITE_MODE sets `s->mode` — `0xF4` routes to the device via `0xD4`).  Real
   8042s behave identically.  Fix: after the `0xF4` ACK, send `0x60` (write
   mode) then `0x42` (`MOUSE_INT | translate`) and await the ACK.  Translate
   (bit 6) stays on so the keyboard keeps emitting set-1 scancodes for
   `keyboard::feed`.  Result: `irqs 0 → 24` for 8 packets (QEMU asserts IRQ12
   once per byte, 3 bytes/packet).

3. **Wire-vs-screen Y sign flip** (`drivers/mouse.rs`).  After IRQs flowed, the
   cursor moved *up* when the mouse moved *down*.  The PS/2 protocol predates
   screen-oriented UIs: QEMU's `ps2_mouse_event` (`hw/input/ps2.c`) negates the
   screen-space Y delta when building packets (`s->mouse_dy -= evt->rel.value`),
   so a packet's `+dy` means **UP**; Linux's psmouse negates it back on the way
   out.  The kernel applied `CURSOR_Y + p.dy` (treating `+dy` as down).  Fixed
   in two places: `process_packet` applies `CURSOR_Y - p.dy` (wire→screen), and
   `inject()` encodes screen→wire with `(-(dy as i16)).clamp(-127, 127)` so the
   synthetic path stays consistent with the hardware path.  Verified exact:
   y 360 → 285 for 3×(0,−25).

All three were found by driving a real QEMU session and reading the kernel
source + QEMU device source, not by guessing: the `-d int` QEMU log showed only
vector 0x20 (timer) ever serviced; binary disassembly confirmed the cascade fix
was present; a gdb gate dump + the pckbd.c source pinned the mode-register bug;
the ps2.c source pinned the Y convention.

### QMP input injection — headless verification of the hardware path

The plan's two manual checks (real mouse, real keyboard) need a display and a
human.  They were verified **headlessly** instead by injecting events through
QEMU's QMP `input-send-event` (QEMU 10.0 reshaped the event union —
`{type:rel|abs|btn|key|mtt, data:{...}}`), which feeds the *same* i8042/PS-2
device model a physical mouse/keyboard would.  A throwaway harness
(`/tmp/qmp_e2e.py`, not committed) drove a TCG QEMU with `-qmp unix:...,server`
and asserted the full path: 8 packets → `irqs=24 bad=0`, x +200 exact, y −75
exact, button press=1/release=0, and `echo kbd123` typed through QMP key events
executed by the shell (set-1 decode → demux → run).  This exercises bugs #1–#3
end-to-end without a pointer or a typist.

The injection capability was productised into the MCP server (below), so the
hardware path is now re-testable on demand.

### MCP server: PS/2 mouse + keyboard injection (QMP channel)

`tools/mcp-qemu/server.js` gained a QMP channel (connected at `qemu_start`
alongside serial/monitor/gdb) and four tools, all routed through
`input-send-event` so the guest sees real device events:

| Tool | Args | Behaviour |
|---|---|---|
| `mouse_move` | `dx, dy, repeat` | Relative pointer move; `repeat` sends N events 60 ms apart (each becomes its own guest packet).  Screen-space deltas (server does not flip Y — that is the guest driver's job, matching `inject`). |
| `mouse_button` | `button, down` | `left\|middle\|right\|side\|extra\|wheel-up\|wheel-down`, press or release. |
| `key_send` | `key\|keycode, down?, repeat?` | PS/2 key event.  **Default is a tap** (press+release) so a key is never left latched in the guest buffer; pass an explicit boolean `down` for a single hold/release edge (modifier keys).  `key` = QEMU qcode name, `keycode` = raw evdev number. |
| `qmp_cmd` | `command, arguments?` | Escape hatch to any QMP command (`quit` blocked → use `qemu_stop`). |

The `key_send` tap-by-default behaviour was caught by the stdio validation
test: an earlier press-only default latched `a` in the shell's line buffer and
corrupted the next command (`amouse`).  With the tap default, typing
`echo okbd` entirely through `key_send` echoes each character and executes
cleanly.

Stdio-validated end-to-end (spawn `server.js`, speak JSON-RPC): all four tools
present; `qemu_start` → mouse move x 640→840 / y 360→240, packets 0→4,
irqs 0→12; button down→1, up→0; `echo okbd` typed via keyboard ran;
`query-mice` returns the PS/2 device; `qemu_stop` tears everything down.

### Pending manual checks (need a display + a human)

- [x] Real PS/2 mouse moves the cursor in `run-qemu.sh debug` mode
      (`mouse` shows x/y tracking; `bad` stays 0 → IRQ attribution clean).
- [x] Real PS/2 keyboard types normally in `run-qemu.sh debug` mode
      (Enter/Backspace intact through the demux; Ctrl+C still kills).

**PASSED on real hardware** (user retest after the Sprint 0 session): both
confirmed end-to-end through the physical i8042.  Sprint 0 is signed off.

They were first headlessly verified via QMP injection (above) against the same
device model, so the kernel-side path was confirmed before the hardware retest.
Headless QEMU (`-display none`) has the `ps2-mouse`/`ps2-kbd` devices but no
human input, which is why injection was added.

---

## 2026-12-10 — Sprint 1: first pixels (WM epic)

Desktop + menu bar + a cursor arrow that tracks the PS/2 mouse, with the WM as
the exclusive owner of the screen ("GUI mode").

### Kernel: graphics fast paths + GUI mode

Six new host functions (registry `MAX_HOST_FUNCS` 48 → 64; now 33 `env` +
14 `net` = 47 registered):

| Name | Behaviour |
|---|---|
| `fb_rect(x, y, w, h, rgb)` | Clipped solid fill — the workhorse draw call (one `Mutex` + one clipped loop per call, far cheaper than per-pixel host transitions). |
| `fb_text(x, y, ptr, len, fg, bg, scale)` | ASCII string straight from wasm linear memory, 8×8 font at scale 1–2. |
| `fb_dims()` | `(w as u32) \| (h as u32) << 32`. |
| `fb_pixel(x, y)` | Readback as `0x00RRGGBB` (0 when OOB) — used by the WM debug probe and, later, selftests. |
| `gui_acquire()` | Bind the screen to the calling task (`GUI_TASK_SLOT`); 0 = acquired, −1 = already owned. |
| `gui_release()` | Owner-only release. |

While GUI mode is on, `vga::_print` and `vga::clear_screen` early-return — the
kernel's text path cannot clobber the WM's framebuffer; **serial keeps
everything**, so the shell stays fully observable and interactive.

Auto-release hooks into `engine::destroy(handle)` — the single chokepoint every
task-exit path funnels through (task_step Completed/Err, `task_kill`,
`env.exit`).  A killed or crashing WM can therefore never strand the shell.
Both release sites now also `clear_screen()`: without it the prompt redrew
*over* the frozen WM frame at the stale text-cursor row (see bugs below).

### Userland: `userland/wm`

`#![no_std]`, no deps, no allocator, fixed arrays only.  `src/core.rs` is the
pure state machine (rects, clipping, cursor, dirty-rect set, button edges)
included host-side by `wasm-test/tests/wm_core.rs` (9 tests); `src/lib.rs` is
the renderer + main loop.  Sprint 1 draws a solid-gray desktop, a dark menu bar
(placeholder apple glyph + File/Edit), and a wedge cursor arrow at `CURSOR_SCALE`
2, redrawn **damage-only**: `update_cursor` damages the old + new cursor rect
only when the position actually moved, so idle frames issue zero host calls.

### E2E (headless, MCP QEMU + screenshots)

- First pixels: gray desktop, menu bar, centered arrow (screenshot).
- Cursor tracking: QMP `mouse_move` and shell `mouse <dx> <dy> <btn>` injection
  both move the arrow exactly; old rect restored → no ghost trail.
- GUI isolation: `echo` during WM ownership prints to **serial only**; VGA
  stays pristine; the shell still executes commands.
- Ctrl+C (serial 0x03 and the PS/2 path share the kill route): `[task 0]
  killed (Ctrl-C)` → GUI auto-released → screen cleared → prompt redraws top-left
  → subsequent `echo` lands on VGA again.
- Regression sweep: 41 host tests (i32_ops 9, keyboard 7, mouse 6, wm_core 9,
  userland 10) + the 9-test QEMU suite, all green.

### Bugs found and fixed while verifying

1. **4 Hz full-repaint flicker.**  The loop started with a "cheap insurance"
   periodic full repaint (redraw desktop + bar + cursor every 250 ms).  It
   *erases the whole framebuffer first*, so every cycle had a blank window —
   and a 50 ms PIT preemption landing mid-fill (while holding the `WRITER`
   lock) stretched that window to tens of ms.  Screenshots oscillated between
   the full UI and bare gray.  Instrumentation (serial markers per branch +
   `fb_pixel` readback proving the buffer was always correct) pinned it to the
   repaint window.  Fix: **delete the periodic repaint** — the damage model is
   the plan's design and idle frames are free.
2. **Ghost pixels after GUI release.**  The prompt redrew over the frozen WM
   frame at the stale text-cursor row.  Fix: `clear_screen()` in both release
   sites (host fn + `destroy`).
3. **Menu overlap.**  `draw_text` advances a tight 16 px cell (8 px glyph ×
   scale 2, no spacing), so "File" (x=32) ended at 96 and "Edit" at x=88
   collided.  Edit moved to x=112.

### Open observation

Every MCP-QEMU boot logs `[mouse] not detected (no aux device / no ack)`, yet
the device works: QMP moves count as IRQs (`irqs=3` in one probe) and shell
injection moves the cursor.  So detection's enable/ID step is timing out
(likely under fast KVM boots) while the driver keeps functioning.  Not a
Sprint 1 blocker (the damage path is injection- and IRQ-driven), but the
detection timeout deserves a look before Sprint 2 relies on buttons.

---

## 2026-12-10 — Sprint 2: window model + dragging

Overlapping System-1 windows: chrome, title-bar drag, raise-on-press,
close box, z-order, deterministic launch layouts, and the golden-pixel
selftest.

### `core.rs` — window model (pure, host-tested)

`Window { id, x, y, w, h, z, title }` with a fixed `[u8; 16]` title (no
allocator); `z` is the stacking order, `z_top` the counter.  Pure input API:
`hit(x, y)` → frontmost `(index, HitRegion)` (CloseBox / ZoomBox / TitleBar /
Content), `press` (close · raise+grab · raise), `move_to` (grab offset,
clamped to `[0, W-w] × [MENUBAR_H, H-h]`), `release`.  `paint_order()`
returns indices back-to-front by z (insertion sort over ≤8 windows).
`layout()` builds Demo (centred), Cascade(n) (24 px steps), Selftest (fixed)
arrangements.  Damage: raise/close damage the window rect; a drag step
damages old + new rects.  The renderer restores damaged rects (desktop /
menu bar) and then repaints the whole window layer back-to-front — idempotent
outside the damage region, so a damage frame is always consistent without
needing per-window damage bookkeeping.

### `draw.rs` — chrome

1 px black border, 24 px title bar (close box left, zoom box right — inert
until Sprint 3), centred title, separator line, white content area with the
window name.  Immediate mode via `fb_rect`/`fb_text` only.  The optional 2 px
drop shadow is a stretch item — skipped.

### Launch + selftest

`wm` / `wm N` / `wm selftest` via `env.args_get` (NUL-separated argv).
`wm selftest` feeds a scripted event sequence through the core (raise → slide
aside → close → drag-clamp), asserts state, then repaints and checks golden
pixels with `fb_pixel` (menubar, desktop, window border, title bar, content,
closed-window area) — prints `SELFTEST PASS/FAIL: <why>` on serial, then
returns so GUI mode auto-releases.  Verified on the live kernel: `SELFTEST
PASS` + `[task 0] done` + prompt redraw.

One ordering bug caught while tracing the script before shipping: after a
raise, the raised window's rect can cover *another* window's close box at a
higher z, so a close press there raises instead of closing.  The script now
slides the raised window aside first; the frontmost-hit rule itself is
covered by a unit test.

### E2E (headless, MCP QEMU + screenshots)

- Demo window centred with full chrome; injected drag (press title → move →
  release) moved it exactly, old position restored cleanly.
- Close-box press removed the window with no residue.
- `wm 3`: three cascaded windows, correct initial z-order; content-press
  raise re-stacked them visibly (Window 1 front, Window 2 reduced to its zoom
  box + a tab).
- `wm selftest` → `SELFTEST PASS`, auto-release, clean terminal.
- Host sweep: 47 tests (i32_ops 9, keyboard 7, mouse 6, userland 10,
  wm_core 15).  The QEMU suite was not re-run this sprint — the kernel is
  unchanged; its Sprint-1 green run still stands.

### Observation

One QMP `mouse_move` with `repeat=5` landed as clamped/extra packets (cursor
ended at (0,50) instead of (60,100), packet count +5 over expected); single-
packet moves and shell `mouse` injection are exact (verified repeatedly).
Not chased — the injection path is the E2E source of record; if the repeat
path matters later, re-test against the QMP `input-send-event` semantics.

---

## Sprint 3 — Resize + Zoom (2026-12-10, complete)

### Model (core.rs)

- **8 px resize hot zones** on all four edges and four corners:
  `Window::resize_mask(x, y)` returns an `EDGE_LEFT|RIGHT|TOP|BOTTOM` bit
  mask.  Hit priority inside a window: title-bar boxes → resize zones → title
  bar → content (the boxes win where they overlap the top strip).  A press on
  a zone raises and arms `resize_id`/`resize_edges`; `move_to` then dispatches
  to `resize_to` (grabbed edges follow the cursor, the opposite edge stays
  fixed), clamped to the 96×64 minimum, the screen, and the menu bar; every
  step damages old + new rect.  `release` ends drags *and* resizes; `close`
  clears both grabs.
- **Zoom**: `Window.zoomed` + `Window.saved`; `toggle_zoom` maximizes to
  (0, MENUBAR_H, screen_w, screen_h − MENUBAR_H) and restores the exact saved
  rect on the second press.  Deviation from the literal plan text: the zoom
  press also raises the window — without it a maximized window behind others
  is unreachable (its zoom box hidden), which broke manual E2E.
- `lib.rs` main loop: `else if drag_id != NO_DRAG || resize_id != NO_DRAG`
  feeds `move_to`; the damage-only repaint from Sprint 2 needed no changes —
  resize steps damage exactly like drag steps.

### Tests

10 new `wm_core` tests (25 total): zone masks + hit priority, grab + raise,
right/bottom follow, left/top move origin, corner combo, min-size clamp,
screen-edge clamps, zoom round-trip (exact geometry), zoom raise/damage/
close-clears-grab, per-step damage rects + clamped no-op steps.  Full host
sweep green, including the 9-test QEMU suite (re-run because the kernel
changed — see the driver fix below).

### E2E (headless, MCP QEMU + screenshots)

- Right-edge resize three times in a row (each press grabs `m2`, each drag
  widens the window), bottom-right corner resize (`m10`, both edges move),
  zoom maximize → restore round-trip back to the exact original rect.
- `wm selftest` extended: zoom round-trip, all four edge resizes, min-size
  clamp, then golden pixels on the final geometry — `SELFTEST PASS` on the
  shipping image.
- One live resize on the final (trace-free) image confirmed the shipped
  artifact: window widened to the dragged edge, cursor resting on it.

### Kernel bug found + fixed: mouse pump/inject reentrancy

Mid-sprint the live E2E started failing intermittently: an injected
press-drag-resize grabbed twice, then silently stopped grabbing (the press
edge was consumed at a stale cursor position, outside the window).  Traced to
`drivers/mouse.rs`: `pump()` — called from both the scheduler loop and the
`mouse_state` host fn — and `inject()` mutate the injection FIFO head/len and
the packet assembler with no serialization.  A PIT preemption between the two
contexts interleaved two drains over the same state, losing or reordering
packets (a button edge landing at the wrong position; a stale `buttons=0`
packet fabricating a release edge).  Fixed by wrapping pump's drain and
inject's check-and-enqueue in `cli`/`sti` (µs-long windows; the 8042 output
buffer holds bytes while IRQs are off; no-ops in host-test builds).  After
the fix: 3/3 consecutive edge grabs + corner grab, all traced via temporary
serial prints (removed before shipping).  The earlier "repeat=5 batch
mislanded" observation may share this root cause — unverified.

### Observation (tooling)

The temporary M-trace printed every loop iteration while a resize grab was
armed (~thousands of lines/s) and killed the MCP QEMU server's serial reader
("Connection closed"); the server needed a session restart.  Damped traces
(gated on cursor movement) before re-running; shipping build has no traces.

**Regression caught on real hardware (same sprint, before commit):** the
first version of that fix held IRQs off across the *whole* pump, including
`drain_keyboard`.  A mouse IRQ arriving during the window was deferred, so at
drain time `MOUSE_MODE` was still false while the packet bytes already sat in
the 8042 buffer — `drain_mouse` skipped (flag false, no partial) and
`drain_keyboard` decoded the mouse bytes as scancodes: garble on the console
with the real mouse.  Refined fix: the IRQ-off window now covers only the
racing sections (FIFO drain + mouse assembler + stale-partial guard);
`drain_keyboard` runs after `irq_on()`, so its per-byte `MOUSE_MODE` check
regains the ability to see a mouse ISR land mid-loop and stop keyboard
attribution — the pre-Sprint-3 property.  Verified headless: 7 injected
packets / 14 IRQ12s interleaved with keyboard input → exact cursor tracking
(`bad=0`), clean console screenshots, `echo ok` intact.  Real-mouse retest:
**PASSED** on the user's machine (2026-12-10) — clean tracking, no console
garble; Sprint 3 signed off end-to-end.


---

## Sprint 4 — Menus (2026-12-10, complete)

### Model (core.rs)

- **Menu model**: `BAR_ITEMS` (apple / File / Edit hit rects matching the
  draw positions), `MenuItem { action, label, enabled }`, `menu_items()`,
  and `dropdown_rect()` / `drop_row_rect()` (width = longest label × 8 px +
  padding; rows 16 px + 8 px top/bottom padding).
- **State machine** (pure): `open_menu` / `hover_item` in `WmState`.  Click
  bar item opens (or toggles / switches menus); `move_to` updates the hover
  row; clicking an enabled item fires `MenuAction` and closes; disabled
  items are no-ops that stay open.  While open, the menu **captures input**:
  `press`/`move_to`/`release` never touch windows.  `release` outside the
  menu *system* (dropdown ∪ bar) cancels; releasing back on the bar keeps it
  open — that is the click-to-open gesture.  Deviation from the literal plan
  text, noted above.
- **Actions** (`fire`, pure): `NewWindow` cascades a window at the standard
  cascade step; `CloseWindow` closes the highest-z window; `About` inert
  until Sprint 5.  Edit's Cut/Copy/Paste render grey and no-op.
- **Draw** (lib.rs): `draw_menu` — white panel, 1 px black border, inverted
  hover row (black bg / white text), grey disabled items; painted above the
  window layer, cursor above everything.  The 2 px shadow stretch item was
  skipped.

### Bugs caught during the sprint

- **Click-to-open died on release**: the first `release` rule closed the menu
  whenever the cursor was outside the dropdown — including the bar item just
  clicked, so a plain click opened then instantly closed.  Fixed by treating
  the bar as part of the menu system for release purposes.
- **Hover never updated live**: the main loop only called `move_to` when a
  drag/resize was armed, so with a menu open and no button held the hover
  row never changed (the selftest calls `move_to` directly, which is why it
  passed).  Fixed by adding `open_menu != MENU_NONE` to the loop's dispatch
  condition.
- **E2E move arithmetic, not a driver bug**: two live sequences landed the
  cursor off-target because packet deltas accumulate per packet and the
  driver clamps mid-sequence (y went negative → clamped to 0), plus my own
  mis-tracked positions.  A controlled probe (3 moves → +30 px / +3 packets;
  4 button packets → +4 packets, position exact) shows the injection path is
  exact; no packet duplication.  Verified step-by-step from then on.

### Tests + E2E

8 new `wm_core` tests (33 total): bar hit rects, dropdown geometry, open /
toggle / switch, hover rows + padding, New/Close actions + cascade position,
input capture, release-cancel (outside / inside / on-bar), disabled no-ops.
Selftest extended: File open → geometry check → hover row 0 → golden pixels
(border / panel / inverted row) → capture (motion + press skip windows) →
New Window (+1) → Close Window (−1) → Edit disabled no-op → bar toggle.
Live: click-open File with inverted hover highlight (screenshot), New Window
cascades "Window 2" in front, Edit shows grey Cut/Copy/Paste over a window,
desktop press closes the menu with windows untouched, Close Window removes
the front window.  `wm selftest` PASS; full host sweep green.

## Sprint 5 — Dialogs & Alerts (2026-12-10, complete)

### Model (core.rs)

- **Alert geometry**: `ALERT_W/H = 320×120` centered via `alert_rect()`;
  `ALERT_BTN_W/H = 80×20`, gap 8, 12 px above the panel bottom.  `Info` has
  one button (OK); `Confirm` has OK + Cancel, centered as a group.  Buttons
  are stored as rect hit boxes computed once on open (`Alert.buttons`) so
  draw and hit-test agree.  `ALERT_NONE/OK/CANCEL = 0/1/2` double as the
  recorded result.
- **State**: `WmState.alert: Option<Alert>` (one at a time — opening a second
  replaces the first) + `alert_result`.  `open_alert(kind)` closes any open
  menu, stores the alert, damages `alert_footprint(rect)`.  `alert_button_at`
  maps a point to a button index.
- **Modal blocking**: `press` intercepts *before* menu/window hit-testing —
  a button hit records `i + 1` and dismisses (damaging the footprint),
  anything else returns; `move_to` and `release` early-return while an alert
  is open.  Windows underneath can't be dragged/raised/closed and menus can't
  open while the alert is up.
- **Triggers**: `MenuAction::About` (was inert) → `Info`; new
  `MenuAction::AlertTest` → `Confirm`; File menu gains a third row "Test
  Alert".  `fire()` resolves both.
- **Shadow footprint (bug found live)**: the 2 px drop shadow overhangs the
  panel, but the damage rect was only the panel — so after a dismiss a dark
  2 px band lingered at the panel's right/bottom edge.  Fixed with
  `alert_footprint()` (panel + `ALERT_SHADOW_PX`) used at both open and
  dismiss; `draw_alert` uses the same constant for its offset.

### Drawing (lib.rs)

`draw_alert`: shadow (offset down-right, dark) → white panel + 1 px border →
centered message lines per kind (Info: "About This WM / Sprint 5 complete /
drag / resize / zoom"; Confirm: "Test Alert") → buttons with 1 px border,
default (OK) inverted black/white, Cancel plain.  Painted after windows and
menus, before the cursor (top of z-order below the cursor) in both
`paint_all` and the damage loop.

### Tests + E2E

4 new `wm_core` tests (37 total): button geometry + group centering, modal
blocking (drag/raise/menus dropped), dismiss + result + one-at-a-time, menu
triggers (About → Info, Test Alert → Confirm).  Updated the two Sprint-4
geometry/hover tests for the File menu's third row.  Selftest extended:
File ▸ Test Alert → Confirm open → golden pixels (border / panel / inverted
OK / plain Cancel) → modal drag + raise + menu-block asserts → OK dismiss +
result → Apple ▸ About → Info (1 button) → OK dismiss.  `wm selftest` PASS.
Live (MCP QEMU, mouse injection): File dropdown shows all three rows;
Test Alert opens the Confirm alert over the demo window; OK dismisses
cleanly (shadow fix verified); Apple ▸ About opens the Info alert.  Full
host sweep green (78 tests).

## Sprint 6 — E2E Suite, Performance Audit, Docs (2026-12-10, complete)

### Performance audit (`wm perf`)

New launch mode: 100 full repaints (`paint_all`) + 1000 damage-only frames
(one dirty window rect drained exactly like the main loop), each iteration
yielding via `sleep_ms(0)` so the 50 ms PIT watchdog can't suspend the loop
mid-measurement; timings are loop averages off `env.uptime_ms`, printed in µs/op.
Measured under the MCP QEMU (KVM), 1280×720, 2 windows:

- **full repaint ≈ 16 ms/op** (≈1.05 M px: desktop fill + window layer + cursor)
- **damage frame ≈ 4.4 ms/op** (≈0.2 M px: window-rect restore + whole window layer)

A two-point solve across the two loop sizes attributes the cost: framebuffer
fill ≈ **14 ns/px** (the `fb_rect` per-pixel loop is the bottleneck) plus a
**≈1.6 ms fixed cost per iteration** (the scheduler yield).  The plan's
hypothesis — damage frames ≪ 1 ms, full repaint "a few ms" — is **not met**;
the damage model repaints the entire window layer per event, and the fill is
per-pixel.  Interaction remains smooth (4.4 ms per input event).  Follow-ups
recorded in the plan: write-combining framebuffer, batched fills, or
damage-scoped window repaints.  The stretch `fb_draw_us`/`fb_draw_calls`
counters were skipped — wm-side loop timing answered the question.

### GUI-mode lifecycle E2E

- Zero kernel text during the WM run: mid-run screenshots show only WM pixels
  (kernel VGA `_print`/`clear_screen` muted in GUI mode).
- PS/2 Ctrl+C (evdev 29 held + 46 tapped) killed the foreground WM task;
  `engine::destroy` auto-released GUI mode and `clear_screen()` handed the
  terminal back — the next screenshot shows a clean terminal with the prompt
  redrawn, no ghost WM pixels.  Serial kept the complete log including
  `[task 0] killed (Ctrl-C)`.

### MCP-driven E2E + recorded screenshots

Five stages captured and recorded in [`wm-screenshots/`](wm-screenshots/):
`sprint6-desktop-window.png`, `sprint6-file-menu.png` (three-row dropdown),
`sprint6-confirm-alert.png` (OK inverted + Cancel over a window),
`sprint6-info-alert.png` (About This WM, single OK),
`sprint6-after-ctrlc-kill.png` (clean terminal post-release).

### Regression sweep

- NES frame-12 golden: `run nes.wasm` → `[nes] frame12 nz=32272 cks=17e70da5`,
  no `CHECKSUM MISMATCH` — exact golden values.
- `qemu.rs` 9/9 (hello, arith, collatz, counter, fib, primes, httpd TCP E2E).
- Host sweep: wm_core 37, userland 10, i32_ops 9, keyboard 7, mouse 6 — all
  green.  (`cargo test` at the workspace root does not work: kernel and
  `shared` are no_std with their own panic handlers and no host test
  harness — the QEMU-driven suite is the regression gate.)

### Docs

- `docs/architecture.md`: new § Mouse + Input Path (IRQ12/FIFO/pump diagram,
  demux, reentrancy fixes) and § GUI Mode; host-function table gained the
  seven WM fast paths (`mouse_state`, `fb_rect`, `fb_text`, `fb_dims`,
  `fb_pixel`, `gui_acquire`, `gui_release`); registry capacity corrected to
  64 (47 registered).
- `AGENTS.md`: mouse-driver note; epic line through Sprint 5 (Sprint 6 status
  in the plan header).
- Plan status header → **Complete** with the measured numbers; Sprint 6
  deliverables checked with deviation notes.
