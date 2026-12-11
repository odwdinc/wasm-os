# Epic E3 — Audio

> **Status:** Proposed (derived from a deferred-work audit, 2026-12-11).
> **Priority:** **P1 — a missing sensory dimension.**
> **Consolidates deferred work from:** the Game Boy bring-up and the WM/DE
> "out of scope" lists. Source index:
> [Deferred_Work_Index.md](Deferred_Work_Index.md).

---

## Summary

**There is no audio anywhere in this OS.** Not in the kernel, not in any app. A
grep for speaker / audio / beep / sound across `kernel/src/` finds only a single
commented line — `// Optional: beep or ignore` in `shell/input.rs:101`. There is
no driver, no host function, and no app that makes a sound.

This is the most conspicuous *absence* in the project: the emulators render video
beautifully (NES at 17–18 ms/frame, GB animated title, DOOM attract mode) but are
completely silent. The Game Boy port is the most explicit about it — `rgy` calls
`sound_play` exactly once from `Apu::new`, and the implementation is a no-op stub
commented *"No audio device"* (`userland/gb-wasm/src/lib.rs:329`,
`AGENTS.md:5`).

Audio is a genuine epic because it needs a **kernel driver from scratch** (there
is nothing to build on), a host-function ABI, and per-app wiring. It is P1 because
sound is half of what makes an emulator feel alive, and it is **independent of E2
(input)** — the two can run in parallel and together "make the games real."

---

## Why P1

- It is a **whole missing dimension** of the user experience, not a refinement.
- The emulators are the project's flagship demos; silent NES/GB/DOOM undersells
  them.
- It is **self-contained** — a driver + a few host fns — and orthogonal to E2, so
  it can proceed in parallel.

---

## Deferred items (the backlog)

| # | Item | Source | What's missing | Why it was deferred |
|---|------|--------|----------------|---------------------|
| 3.1 | Kernel audio driver | (absence — `kernel/src/drivers/` has no audio module) | No speaker / PCM / tone driver exists at all | Never scoped; the kernel has only keyboard, mouse, serial, PIT, virtio-blk/net |
| 3.2 | Audio host functions | (absence) | No `env` host fn to play a tone / sample | Never scoped |
| 3.3 | Game Boy audio | `AGENTS.md:5`, `userland/gb-wasm/src/lib.rs:329` | `sound_play` is a no-op ("No audio device. `rgy` calls this exactly once, from `Apu::new`") | Bring-up targeted video only |
| 3.4 | NES APU audio | (absence) | The NES port has no audio (2A03 APU) | Bring-up targeted video |
| 3.5 | DOOM sound | (absence) | No SFX / music | Port targeted video/JIT bring-up |
| 3.6 | WM/DE "sound" | `WM_Agile_plan.md:598`, `DE_Agile_plan.md:572` | UI sounds (clicks, alerts) explicitly out of scope | Listed for later epics |

---

## Proposed scope

### Sprint 1 — Kernel audio driver (the foundation)
Pick a target and build the driver. Options, in rough order of effort:

1. **PC-speaker / PIT tone (simplest).** The PIT already exists
   (`drivers/pit.rs`); gate channel 2 to the speaker via port `0x61`. Good for
   beeps, UI sounds, and simple square-channel audio. Lowest effort, lowest
   fidelity.
2. **PCM via a simple sound device.** If QEMU exposes a simple audio device (or
   via a ISA/AC'97 stub), a ring-buffered PCM driver gives real sampled audio —
   what the GB APU and NES APU ultimately want.
3. **A dedicated sound chip model** (e.g. a minimal GB APU exposed to userland) —
   the most faithful but the most work.

Recommendation: **start with (1)** to get *any* sound out (beeps, a UI click, a
test tone), then add **(2)** for sampled audio. Record the decision in the work
log.

### Sprint 2 — Audio host-function ABI
- Register host fns under `env` (or a new `audio` module namespace), e.g.:
  - `audio.tone(freq_hz, ms)` — a square-wave tone (PIT-backed).
  - `audio.play(ptr, len, sample_rate)` — play a PCM buffer from wasm memory.
  - `audio.volume(level)` / `audio.mute()` — mixer control.
- Follow the existing host-fn conventions (`MAX_HOST_FUNCS` headroom: 67/96 used,
  so there is room). Keep the pure core host-side unit-testable where possible
  (the `#[path]`-include pattern).

### Sprint 3 — Game Boy audio
- Implement `sound_play` / the `rgy` audio stream against the new host fn
  (replacing the no-op at `lib.rs:329`).
- Verify a known GB title produces audible output; add a test or a recorded
  capture.

### Sprint 4 — NES + DOOM audio
- **NES:** wire the 2A03 APU (if the `runes`/nes-wasm stack exposes it) to the
  PCM host fn.
- **DOOM:** wire its SFX/music output (DOOM's mixer) to the PCM host fn.
- Verify each produces sound in its window.

### Sprint 5 — Desktop sound (optional)
- UI sounds for the WM/DE: menu click, window close, alert chime — using
  `audio.tone` or short PCM. Closes item 3.6.

---

## Success criteria

1. A kernel audio driver exists and a host fn can produce audible sound under
   QEMU (verified via a capture or a recorded test).
2. The Game Boy produces audio (the `sound_play` stub is gone).
3. NES and/or DOOM produce sound.
4. The WM can play a UI sound (optional).
5. Regression sweep green; no impact on the framebuffer/JIT paths.

---

## Dependencies & risks

- **Depends on:** nothing blocking. Can run in parallel with E1/E2. (E1's
  correctness work is irrelevant to audio; audio does not touch the JIT.)
- **Risk — QEMU audio device availability.** The headless/MCP QEMU setup may not
  expose an audio device, or `-display none` may mute it. Verify early whether
  sound is even observable in the test harness; if not, the PC-speaker/PIT route
  (option 1) is the only reliably observable one, and "audible" becomes
  "the driver runs and the guest sees the device respond."
- **Risk — fidelity expectations.** A research OS does not need CD-quality audio;
  square-wave beeps and low-fi PCM are on-brand. Set the bar at "clearly audible
  and in time," not "faithful."
- **Risk — scheduling.** Audio playback should not block the task or the
  scheduler; use a ring buffer + the existing yield/pump model.

---

## Out of scope (for this epic)

- Input / playability (that is E2).
- A full mixer, multi-channel audio, or audio codecs beyond what the emulators
  need.
- High-fidelity sound-chip emulation (only if the emulators demand it).