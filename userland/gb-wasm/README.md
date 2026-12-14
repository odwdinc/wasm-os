# gb-wasm — Game Boy emulator

The Game Boy emulator (built on the `rgy` crate) as a userland WASM task:
video on the VGA framebuffer, audio through the E3 host API, joypad from the
**gamepad host API** (E2 epic).

## Run

```
task-run gb.wasm    # scheduler task; ~24 ms/frame with audio,
                    # ~11 ms video-only under the synchronous `run`
```

ROM: `data/game.gb` (Pokémon Red) on the FAT disk.

## Layout

| File | Role |
|---|---|
| `src/lib.rs` | The `rgy` driver: display, APU drain, main loop, frame pacing |
| `src/padmap.rs` | The pure stdctl→gb joypad-bit mapping, host-tested (`wasm-test/tests/gb_padmap.rs`) |

## Notes

- **Joypad discipline**: `poll_input` samples `gamepad_state()` **once per
  presented frame** — `rgy` calls `joypad_pressed` several times per frame, so
  sampling inside it would burn a host call per D-pad direction.  A bit present
  in the sample latches `HOLD_FRAMES` (6) frames so an in-frame press survives
  `joypad_pressed`'s multiple reads; a release clears immediately (no release
  lag).
- **Audio**: `rgy`'s pull-based APU stream drains at 44.1 kHz into the kernel
  PCM ring (`audio.play`) → SB16, behind a one-pole **DC blocker** that strips
  `rgy`'s DAC-offset hum (its DAC maps digital 0 to analog −8, so a stopped
  channel latches a constant offset).  Verified pitch-clean (no DC, tonal
  146.5 Hz music) in a QEMU WAV capture — see
  [`docs/E3_Audio_work.md`](../../docs/E3_Audio_work.md) § Sprint 3.
- All functions JIT-compiled (zero rejects); renders the animated title screen.
- **It declares its own window** (E4 Sprint 4): `declare_window()` calls
  `win_present()` and then `win_open(160, 144)` (the DMG's native resolution),
  so the WM composites gb inside a window with no `GUI_APPS` entry on the WM's
  side.  With no desktop running `win_present()` returns 0 and gb keeps the
  global framebuffer path.
- Frame pacing only takes effect for tasks the *scheduler* runs — under the
  synchronous `run` the emulator runs at its natural speed.