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

## Verification (MCP QEMU, KVM)

- Host suite: `wm_core` 100/100, `sys` 10/10, `keyboard_routing` 8/8; the `qemu_test_*`
  failures are the pre-existing sandbox Eof artifact (shell-launched QEMU, no SDL display).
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