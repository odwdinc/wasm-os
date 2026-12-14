# nes-wasm — NES emulator

The NES emulator (built on the `runes` crate) running as a userland WASM task:
it renders 256×240 video to the VGA framebuffer via `env.fb_blit`, and reads
the controller from the **gamepad host API** (E2 epic) instead of raw keys —
the epic's design principle.

## Run

```
task-run nes.wasm            # scheduler task; golden frame-12 asserted in-module
task-run nes.wasm keyboard   # focused-keyboard mode: the task input_focus()es
                             # itself so the kernel's keyboard router drives the
                             # gamepad API even without the WM
```

ROM: `data/game.nes` (Super Mario Bros. 3) on the FAT disk.

## Notes

- **Golden frame-12 checksum**: the module asserts its own regression value at
  frame 12 (non-black pixel count + FNV-1a checksum — `nz=32272
  cks=17e70da5`), the one-line proof the emulator is bit-exact under the JIT.
- **`runes` is a locally modified checkout** (early-read debug counters): if
  the build fails, check that checkout's git status before suspecting this
  crate.
- 156/156 functions JIT-compiled, zero interpreter ops/frame, ~17–18 ms/frame
  under KVM (1200 ms/frame interpreted, ~65×).
- `runes`' `InputPoller` is `GamepadPoller`: one `gamepad_state()` call whose
  bit layout is `stdctl`'s `1<<n` — identical to the host API's, so `poll()`
  is the bitmask itself.  START advances the SMB3 title→player-select menu.
- **It declares its own window** (E4 Sprint 4): `declare_window()` calls
  `win_present()` and then `win_open(256, 240)`, so the WM composites nes inside
  a window with no `GUI_APPS` entry on the WM's side.  With no desktop running
  `win_present()` returns 0 and nes keeps the global framebuffer path — hence
  the `task-run nes.wasm` behaviour above is unchanged.

Plan: [`docs/E2_Input_Playability_Agile_plan.md`](../../docs/E2_Input_Playability_Agile_plan.md)
Sprint 1.