# E6 work log — system settings, themes, power

Scope (user request, 2026-12-14): remove the bare-`wm` "Demo window"; move Task Manager
under the Apple menu (with "About This WM"); add Shut Down + Restart there; add a
System Settings window covering desktop pattern, mouse speed, keyboard repeat rate,
speaker volume, date & time, appearance (themes), and network/TCP-IP (display only).

## What landed

**Kernel** (no ABI beyond the six new host fns):
- `drivers/rtc.rs` (new) — CMOS RTC read with reg-B DM/HR24 handling; `shell/commands/date.rs` (new) — `date` shell command over it.
- `drivers/power.rs` (new) — `reboot()` = `0x64 ← 0xFE` keyboard-controller pulse; `shutdown()` = ACPI `PM1a_CNT ← SLP_EN` (`0x404 ← 1<<6`, q35 ICH9 PM block at 0x400); both end in an `cli; hlt` loop fallback.
- `drivers/mouse.rs` — packet deltas scaled by `MOUSE_SPEED/100` (25..400 %).
- `drivers/keyboard.rs` — auto-repeat at `KEY_REPEAT_MS` (0 = off).
- `vga.rs` — `fill_pattern` (2×2 checkerboard) made **bpp-aware**; see Bugs.
- `wasm/engine.rs` — host fns `sys.reboot/shutdown/mouse_speed/key_repeat/now` + `env.fb_pattern`; registry 81 → **87**/96. `sys.now` packs `sec|min<<8|hour<<16|mday<<24|mon<<32|year2k<<40|dow<<48|valid<<56`.
- `wasm/interp.rs` — `MAX_FN_BYTES` 512 KiB → 1 MiB; see Bugs.

**WM** (`userland/wm`):
- `core.rs` — pure model: `Theme`/`Palette` (Classic byte-identical to the old constants, so the golden selftests still pass), `SettingsView` + clamped `step()`, settings geometry helpers, `PowerAction` + `pending_power`/`take_power`, `WindowKind::Settings`, Apple menu = About / Task Manager / System Settings / Shut Down / Restart (the DE-epic `View` menu is gone), `fmt_clock`/`fmt_net` renderers for the RTC packing and the IP.
- `draw.rs` — `static mut PAL` published per frame from `settings.theme().palette()`; every chrome draw fn reads it (one source of truth for the three themes); `draw_settings` (7 rows: pattern toggle, mouse %, repeat ms, volume, clock, theme name, IP).
- `lib.rs` — externs for the new host fns; `fill_desktop` uses `fb_pattern` when the pattern is on; `sync_settings` pushes the three live knobs and refreshes the clock/IP rows with change-damage; power intents execute after the frame (`wm: shutting down` / `wm: restarting` on serial, then the host call).
- The Demo window is gone: bare `wm` defaults to `Layout::Desktop`.

## Plan Sprint 1 — launcher correctness (6.13 + 6.14, same day)

The epic plan (`docs/E6_Desktop_Completeness_Agile_plan.md`) Sprint 1 is the two
smallest highest-value items:

- **6.13 launch args.**  Desktop-launched apps got `argc=0`, and the kernel
  zero-pads entry params, so `fib`/`arith` computed on `n = 0`.  The plan proposed a
  WM-side sentinel arg; the codebase already had a better convention — `collatz.wat`
  treats entry param 0 as "no arg" and defaults to 27.  `fib` (→ 10) and `arith`
  (→ 5) now do the same, so no WM or kernel change was needed and explicit args still
  win (`run fib.wasm 20` → 6765).  Trade-off, accepted with collatz: `run fib.wasm 0`
  means "default", not `fib(0)`.
- **6.14 Refresh Icons.**  `File ▸ Refresh Icons` (row 2; Test Alert moved to row 3)
  records an `icon_refresh` intent in the pure model; `lib.rs` clears the grid and
  re-runs `discover_icons` (same intent pattern as `pending_power`).  Live-verified:
  click → menu closes → grid re-renders, WM alive.

The menu change broke two things the sweep caught, both now fixed: the WM selftest
opens Test Alert by **row index** (row 2) and panicked on `s.alert.unwrap()` when the
row became Refresh Icons — the silent panic handler makes that trap look like a WM
crash, not a stale test; and its dropdown-width golden check.  Both updated, plus the
host tests (`wm_core` 101/101: File geometry 4 rows, hover rows, one-shot intent test).

## Plan Sprint 2 — minimize / restore (6.4, same day)

The plan's Sprint-2 "feel finished" trio starts with the smallest item: a minimize
box in the title bar (2 px left of the zoom box, with a dash glyph — without it the
two right-hand boxes are indistinguishable).  Model: `Window::minimized`; while
minimized the window is skipped by `WmState::hit` and `WmState::paint_order`, so it
is neither hittable nor painted, but its task keeps running.  Focus drops with it,
like task death.  Restore paths, exactly where they exist: a task-manager row click
(the existing window join) and the Apple-menu open paths for system windows
(`open_task_manager` / `open_settings` now `restore` before raise).

- **The stranding gate.**  An unbound window (`File ▸ New Window`, cascade demos)
  has no restore path — tm rows join on task *handles* — so minimizing one would
  strand it off-screen for the boot.  `Window::can_minimize()` (task-bound, or
  System/Settings kind) gates both the hit region and the draw; unbound title bars
  keep two boxes and the min-box region falls through to the title-bar drag.  The
  live cycle that proved the restore path is what surfaced this: the first draft
  minimized every window.
- **The GUI-surface guards.**  `in_gui_content` no longer protects a minimized
  window's content — its old area *is* the desktop's to restore, and stale app
  pixels must not survive — and `sync_gui_frames` skips the version poll for
  minimized windows (their damage would only re-gray the desktop under a hidden
  window; `last_version` goes stale and the first frame after restore re-damages
  via the diff).
- The WM selftest minimizes/restores win1 through the model op and asserts the
  golden pixels (minimized area = desktop, restored content = WIN_BG); the press
  path on a bound window is covered by the host tests, since win1 there is unbound.

Verification: `wm_core` 104/104; `SELFTEST PASS` and `DE_SELFTEST PASS` at 101/101
functions; live under injected PS/2 (KVM): icon-click → `arith` window → minimize-box
click → clean desktop → Apple ▸ Task Manager → row click → window restored and
focused (the full cycle on the pre-gate build; the gate only removes the box from
unbound windows, and the bound minimize was re-verified on the final image).

**Follow-up (same day, user request): the dock.**  "Collapse down to just its title
bar at the bottom of the screen" replaced the fully-off-screen minimize: a
minimized window's title bar docks at the bottom (`WmState::dock_rect` — rows stack
in slot order, row 0 at the very bottom), painted after the window layer so the dock
sits above any window reaching the bottom edge, and `WmState::hit` gives the docked
bar the same precedence (`HitRegion::DockBar` — the whole bar is the restore button:
click → restore + raise + focus).  Minimize/restore damage the dock strip
(`dock_strip`) as well as the window rect.  The stranding gate and the tm-row /
Apple-menu restore paths are unchanged; `wm_core` 105/105 (new: bottom-stacking
order), SELFTEST/DE_SELFTEST PASS at 103/103, and the live cycle (icon → minimize →
docked bar → click → restored) was verified under KVM.

## Plan Sprint 2 — file-manager window (6.3, same day)

`File ▸ Files` (row 4, appended after Test Alert so no existing row index moves)
opens a WM-owned system window (`WindowKind::Files`, no task) listing the FAT
root: `NAME` / right-aligned `SIZE` header over up to [`FL_MAX_ROWS`] = 24 rows
of `fs_list` records, filled by `lib.rs::sync_files` on open through the
`files_refresh` intent (same pattern as `icon_refresh`).  A row click launches
the row's app **through the existing icon-spawn intent channel** — every `.wasm`
app has an icon, so the row sets `pending_spawn` to the matching icon index and
`lib.rs`'s `task_spawn` + `complete_spawn` path is reused whole (cascade window,
task bind, focus); dirs and data files are inert.  No selection state: rows never
invert, because a click either launches or does nothing.

- The list geometry (`fl_list_rect` / `fl_row_rect` / `fl_row_index`) mirrors the
  task manager's exactly, and `Window::hit` gives the window one `FileRow` region
  whose index is recovered from `y` at press time — the drawn rect and the hit
  rect are the same function.
- Host tests: `files_window_lists_rows_and_launches_apps_via_the_icon_channel`
  (idempotent open, geometry fits the screen and the last row slot ends at the
  content's bottom edge, app row records the spawn intent, non-app row inert).
  The two menu tests moved with the new row (File dropdown 5 rows).
- The WM selftest opens Files against the real disk (`sync_files` in-guest),
  checks the border pixel and that row 0 hits as `FileRow`; the row→launch
  assertion stays host-side because the selftest's icon set is only hello/fib/nes.

Verification: `wm_core` 106/106; `SELFTEST PASS` and `DE_SELFTEST PASS` at
109/109 functions; live under injected PS/2 (KVM): `File ▸ Files` → the FAT
listing with sizes → row click on `arith.wasm` → the app launches and its window
cascades over the still-open Files window.

## Verification (MCP QEMU, KVM)

- Host suite: `wm_core` 100/100, `sys` 10/10, `keyboard_routing` 8/8; the `qemu_test_*`
  failures are the pre-existing sandbox Eof artifact (shell-launched QEMU, no SDL display).
- Sprint 1: `run fib.wasm` → **55** and `run arith.wasm` → 15/22/336/42 (defaults, was
  1 / zeros), `run fib.wasm 20` → **6765** (explicit arg wins); `wm selftest` and `wm de`
  re-pass at 99/99 after the Test Alert row moved; File ▸ Refresh Icons clicked live.
- `run pattern.wasm` → **PATTERN PASS**; `wm selftest` → **SELFTEST PASS**; `wm de` → **DE_SELFTEST PASS**; WM 98/98 fns JIT-compiled, zero rejects.
- Live under injected PS/2 packets (`mouse <dx> <dy> <btn>`): bare desktop (no Demo window);
  Apple menu with the 5 items; System Settings window with all 7 rows, live RTC clock
  (`2026-12-14 23:07:32`) and DHCP IP (`10.0.2.15`); mouse-speed step; Midnight theme
  full-screen repaint; pattern toggle label flip; Apple ▸ Restart ▸ OK → `wm: restarting`;
  Apple ▸ Shut Down ▸ OK → `wm: shutting down`.  Both power actions stop guest execution
  (frozen frame, serial silence) — the MCP rig passes `-no-reboot -no-shutdown`
  (`tools/mcp-qemu/server.js`), so a reset/power-off request becomes a VM stop there; on a
  plain QEMU or hardware the same port writes reset / power off.  `spin_halt` is the
  documented fallback if a target ignores the pulse.
- `date` shell command agrees with the settings clock.

## Bugs found on the way

1. **`vga::fill_pattern` assumed 4 bpp** and early-returned to a solid `bg` fill otherwise —
   but this rig's framebuffer is **Bgr24** (`bytes_per_pixel: 3`), so the desktop pattern
   drew nothing and `pattern.wasm` printed PATTERN FAIL.  Fixed with the same u32/byte-path
   split `fill_rect_at` uses; the doc comment's "the kernel's framebuffer is always 32 bpp"
   was wrong and is gone.  `userland/test/pattern.wasm` is the regression fixture.
2. **`sys.now` packed `year % 256`** while the WM adds 2000 back → the settings clock
   rendered "2234-12-14".  Now the 2000-based CMOS byte (`year % 100`).
3. **JIT `MAX_FN_BYTES` 512 KiB** — the E6 WM's `main` (98 fns, biggest body 16,023 B)
   crossed the per-function scratch cap: 97/98 with `[jit] fn abs=84 TRUNCATED`, entry
   interpreted.  Raised to 1 MiB (a CodeBuf overflow valve; `jit_alloc` spills past the
   per-slot region gracefully) → 98/98.

## One-offs / not reproduced

- One boot, a press on the Apple menu's **Shut Down** row opened System Settings instead
  (row 2); hover-then-press on the same coordinates fires the correct alert, and the
  sequence was not reproducible across two further boots.  Same class as the DOOM
  intermittent freeze: observed once, root cause unknown.
- MCP-rig mouse injection starts the cursor at screen **center**, not (0,0) — navigate by
  deltas from a `mouse` readout, and remember deltas scale with the mouse-speed setting.

## Deliberately skipped

- Settings do **not** persist across reboots (no writable config store in the FAT path yet);
  defaults re-initialize each boot.
- Themes repaint chrome only; no per-app theme API (apps own their pixels).
- Power actions and the settings window are not in `qemu_test_de` (they need GUI injection;
  the host-side model carries the assertions instead).
- Network row is display-only, per the request.