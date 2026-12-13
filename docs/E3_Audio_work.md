# E3 — Audio: work log

> Work log for the Audio epic (plan: [`E3_Audio_Agile_plan.md`](E3_Audio_Agile_plan.md)).
> Started 2026-12-12.

## Decisions recorded up front

### Sprint 1 — target: PC-speaker / PIT tone (option 1), plus a PCM ring

The plan recommends starting with the PC-speaker/PIT route (option 1) to get
*any* sound out.  That is what this epic does, with one addition the plan did
not anticipate:

**The Game Boy needs real PCM, not beeps.**  `rgy`'s `sound_play` hands the
emulator a pull-based `Stream` (`SoundStream::next_dual(rate)`) that the APU
feeds per *emulated cycle*.  It must be drained at a fixed 44.1 kHz to keep the
pitch correct — a one-shot tone host fn cannot express that.  So the kernel gets
**two sinks behind one driver**:

1. **Tone sink** — PC-speaker via PIT channel 2 gated to port `0x61`.  Beeps,
   UI clicks, test tones.  No device needed; works under any QEMU config.
2. **PCM sink** — a ring buffer drained by a mixer, for sampled audio (the GB
   APU, later NES APU / DOOM mixer).

Both are exposed through the same `audio.*` host-fn ABI (Sprint 2).

### Verification: QEMU `wav` audio backend (the user's choice)

The MCP QEMU rig boots `-display none`, `stdio: 'ignore'`, and **no audio
device**, so sound is not observable through it as-is.  The user chose to add a
sound device + capture so "audible" becomes literally true.

Plan: give QEMU a sound device (`sb16`) backed by the **`wav`** audio driver,
which writes captured PCM to a file — **no audio socket needed**, so it stays
inside the sandbox (PipeWire/pulse sockets are blocked, but a file is not).  The
kernel drives the device; the test asserts the captured WAV's frequency/pitch.
This is the "recorded capture" the plan's success criterion 1 asks for.

Two facts confirmed before committing:

- QEMU here has `sb16`, `AC97`, `hda`, `es1370`, `usb-audio` devices, and the
  audio backends `none / alsa / dbus / jack / oss / pa / pipewire / sdl / spice /
  wav`.  The `wav` backend writes a RIFF/WAV file.
- The `wav` backend only writes frames once the device is actively playing —
  the capture is proven by the guest driving the device, not by an idle QEMU.

### Purity

The audio driver is pure (host-side unit-testable via `#[path]` include), the
same discipline as `gamepad.rs` / `input.rs` / `console.rs`.  The `static mut`
wrappers are the kernel coupling.

## Sprint 1 + 2 landed (2026-12-12)

**Kernel driver** (`kernel/src/drivers/audio.rs`, new):
- `ToneState` — PC-speaker tone state machine: `divisor(freq)` = round(1193182/freq)
  clamped to `[60, 0xFFFF]` (~20 Hz–20 kHz); `set_freq`/`stop`/`set_stop_at`/
  `deadline_passed`.  Pure, host-tested.
- `PcmRing` — lock-free SPSC ring of `i16` mono samples, `PCM_CAPACITY = 8192`
  (power of two, mask wrap), `push`/`pop`/`drain`/`clear`.  Drop-newest on
  overflow.  Pure, host-tested.
- `pump_core(now_ms)` — the pure mixer pump: auto-stop an elapsed tone + drain
  the ring.  Takes the clock as a param so it stays decoupled from the PIT.
- Kernel-only wrappers gated `#[cfg(not(feature = "std"))]` (the `std` feature is
  how `interp.rs` splits kernel-vs-host code; wasm-test defines `std`): `outb`,
  `tone_set_freq` (programs PIT ch2 mode 3 + gates port 0x61 bits 0+1),
  `tone_stop`, `pump` (supplies `pit::uptime_ms()`), `mute`.
- Mixer state: `PCM_RATE` (default 44100), `VOLUME` (default 80), `MUTED`.

**Scheduler hook** (`kernel/src/scheduler.rs`): `audio::pump()` runs every
iteration next to the net/mouse/IPC pumps, so a tone's `ms` deadline and the PCM
ring stay responsive without waiting for a round-robin pass.

**Host fns** (`kernel/src/wasm/engine.rs`, registry 70 → 76 of 96):
- `audio.tone(freq_hz, ms) → i32` — PC-speaker tone; `ms > 0` auto-stops.
  -1 for freq 0 or > 20 kHz.
- `audio.play(ptr, len, sample_rate) → i32` — copy i16 mono samples from wasm
  memory into the ring; -1 on OOB.
- `audio.volume(level) → i32` — 0–100, clamped.
- `audio.mute() → i32`, `audio.active() → i32`, `audio.pcm_len() → i32`.

**Tests** (`wasm-test/tests/audio.rs`, 10/10): divisor math + clamping, tone
state/deadline, ring FIFO/full/drain/clear/wrap.

**Live probe** (`userland/test/audio_probe.wat` → `audio_probe.wasm`,
`task-run audio_probe.wasm`): 11 self-checks, **`AUDIO_PROBE PASS`** under KVM
with the JIT (6/6 functions compiled).  The intentional OOB `play` prints
`[audio.play] src OOB: …` then returns -1 (check 10) — expected.

## Next: Sprint 3 — a real PCM device

The plan's Sprint 3 is the Game Boy audio: wire `rgy`'s `sound_play` `Stream`
(a pull-based `SoundStream::next_dual(rate)`, drained at 44.1 kHz) to a real
PCM device.  The `wav` QEMU backend captures PCM to a file for the test, so
"audible" becomes verifiable.  See the decisions above.

### SB16 protocol reference (researched 2026-12-12, QEMU `hw/audio/sb16.c` v10.0.13 + Creative devkit + Intel 8237A)

QEMU defaults: `iobase=0x220`, `irq=5`, `dma=1` (8-bit), `version=0x0405` (DSP 4.05).

**I/O ports (base 0x220)** — the "wide/narrow 0x300" premise is wrong; 0x300-0x301
is MPU-401 MIDI, not a DSP mirror.  Code against this set only:

| Port | Function |
|------|----------|
| 0x224 | mixer register **address** (write only) |
| 0x225 | mixer **data** (read/write) |
| 0x226 | **DSP reset** (write; reads always 0xFF) |
| 0x22A | **DSP read data** (read only) |
| 0x22C | **DSP write cmd/data** (write) / write-buffer status bit7 (read) |
| 0x22E | **read-buffer status** bit7 (read) + 8-bit IRQ ack |

**Reset handshake:** `out 0x226,0x01` → delay → `out 0x226,0x00` → poll `in 0x22E`
until **bit 7 SET** → `in 0x22A` == **0xAA**.  (Bit 7 *set* = data ready; the
earlier "wait for bit 7 to clear" was backwards.)  Version: `out 0x22C,0xE1`,
read 0x22A twice → 0x04 then 0x05 (QEMU 4.05).

**8-bit mono playback commands** (8-bit PCM is **unsigned**, midpoint 128;
convert i16 → u8 with `(i16 >> 8) + 128`):
- `0x1C` = 8-bit PCM output **AUTO-INIT** (continuous, ring buffer) — *not* single.
- `0x14` = 8-bit PCM output **single-cycle**.
- `0x40` + 1 byte = time constant (`TC = 256 − ceil(1000000/rate)`; send high byte).
- `0x41` + 2 bytes **hi-lo (big-endian)** = exact sample rate (DSP4).  44100 = 0xAC44.
- `0x48` + 2 bytes **lo-hi (little-endian)** = block size for auto-init.
- `0xD1` = speaker ON, `0xD3` = speaker OFF.  `0xDA` = exit auto-init.
- `0x1C`/`0x14` need the block size set first via `0x48` or the DMA stalls.
- Byte-order trap: `0x41` rate is **big-endian**; `0x14`/`0x48` lengths are
  **little-endian**.

**ISA DMA channel 1 (QEMU i8257)** — channel 1 is ports **0x02/0x03** (not
0x04/0x05, which are channel 2):

| Port | Function |
|------|----------|
| 0x02 | ch1 address (low when flip-flop=0, high when 1) |
| 0x03 | ch1 count (write N−1) |
| 0x08 | command (write) / **status (read)** — bit 0 = ch1 TC; reading clears TC |
| 0x0A | single mask: 0x05 = mask ch1, 0x01 = unmask ch1 |
| 0x0B | mode |
| 0x0C | clear flip-flop |
| 0x83 | ch1 **page register** = phys_addr >> 16 |

Mode byte: `0x45` = single-mode playback (ch1, write, increment); `0x55` =
auto-init.  **QEMU's i8257 raises no PIC interrupt** — completion is polled
(read 0x08 bit 0) or via the sb16 DSP IRQ (ack by reading 0x22E).

**QEMU sb16 behaviour:** real DMA from guest memory (`cpu_physical_memory_read`
at `page<<16 | addr`); auto-init loops and re-reads the same buffer, so the
guest must keep refilling.  Mixer volume registers do **not** attenuate QEMU
output (the wav capture reflects samples directly — convenient for testing).
Playback runs poll-only fine (masking the IRQ does not stop audio).

**Physical addresses:** the kernel translates a BSS buffer's virtual address to
physical with `memory::virt_to_phys` (page-table walk; BSS pages are not at a
fixed offset from the kernel base).  The DMA buffer must be page-aligned or the
driver must handle a buffer spanning pages — QEMU's DMA reads `page<<16 | addr`
contiguously, so a single 64 KiB-page-aligned buffer is simplest.
---

## Sprint 3+ findings (2026-12-12): byte-order fix + the ring-dry bug

**The "QEMU voice never plays" thesis was wrong — both bugs were guest-side.**
Verified with the developer's three-test plan (see
`docs/E3_sb16_voice_bug_handoff.md`, status header):

1. **Test 1** — `xp /64xb 0x100000` while playing: QEMU sees exactly what the
   kernel wrote at the DMA address. Guest memory path fine.
2. **Test 2** — constant `0xC0` fill for 8 s, then `0x40`: the captured WAV
   constant tracked it (+16640 → −16128, flipping at the scheduled time). The
   voice/DMA/output path **works**. (The ±256 vs the textbook `(V−128)×256`
   is mixeng's conversion — measured `(V−127)×256`, harmless.)
3. The original "constant 256 / 99.8 % placeholder" capture was our **own
   silence pad** (U8 128 → +256) through a working voice, because the ring was
   dry.

**Bug 1 — DSP command byte order (fixed).** `dsp_get_data` pops
**last-written-first** (`in2_data[--in_index]`, QEMU `sb16.c:407`), so the first
byte written lands in the *second* pop. Working wire order: rate `0x41` =
**hi then lo**; block `0x48` = **lo then hi** (wire value `n−1`). The old
lo-first rate / hi-first block produced ~10 ms block cadence (≈9× too fast)
and wrong pitch. Corrected cadence: ~91 ms per 4096-byte block = 44100 Hz.

**Bug 2 — the ring-dry bug (fixed).** `audio::pump()` (called every scheduler
iteration from `scheduler.rs`) ran `pump_core` **before** `pump_pcm`. `pump_core`
still carried Sprint 1's "drain and discard" (`drain` ≤512 samples, thrown
away). The scheduler iterates far faster than any producer pushes (4096 samples
/ 20 ms for `audio_tone.wasm`), so the ring was emptied and discarded within a
handful of iterations — by the time the block IRQ fired and `pump_pcm` drained,
`n=0` on every refill. The producer (`host_audio_play` → `pcm_push`) was never
at fault. Fix: `pump_core` no longer drains PCM; `pump_pcm` is the ring's only
consumer.

**Verification (KVM, MCP QEMU, wav backend).** Boot → `task-run audio_tone.wasm`
→ DMA-buffer dump shows the square wave (`hi9f=2050 lo60=2046 other=0`);
captured WAV: silence (constant 256) until the task starts, then a **440 Hz
square wave at 441.5 Hz**, amplitudes exactly `(V−127)×256` (0x9f→+8192,
0x60→−7936). Host tests: `wasm-test --test audio` 10/10.

**Remaining:** diagnostics (block-cadence log, first-non-empty-buffer dump,
pre-0x1C status line) still in `audio.rs`/`sb16.rs` — remove once the epic is
closed. Volume/mixer path (test 3) never needed: QEMU's wav backend ignores
mixer attenuation.

---

## Sprint 3 — Game Boy APU → PCM ring (gb-wasm), and the DC blocker

Landed 2026-12-13.  The kernel side (SB16 + PCM ring) landed with `2fd02a0`;
this is the **guest side**: `userland/gb-wasm` now drains `rgy`'s APU stream
into that ring, and the first captures drove the DC-blocker fix below.

**Wiring.**  `rgy` calls `sound_play(stream)` exactly once (from `Apu::new`).
gb-wasm keeps the stream and pulls it **once per presented frame** —
`drain_audio()` from `present()`, the audio analogue of the gamepad's
drain-once-per-frame discipline (one host call per frame, like `fb_blit`).  A
frame advances `FRAME_CYCLES` (154×456 = 70 224) emulated CPU cycles; at
44 100 Hz that is `44100 × 70224 / 4194304 ≈ 738.35` samples — not whole, so a
fixed-point accumulator (`audio_acc`) carries the fraction (the same trick as
the frame pacer).  Each `next(44100)` resamples and consumes ≈
`CPU_FREQ / 44100` cycles, so the drain consumes exactly as many cycles as the
frame produced and `rgy`'s producer ring stays bounded.  `next()` returns the
stereo pair's mono average biased to centre **1920** (each side is
`(amp + max()/2) × 2`, `max() = 1920`): subtract the centre, scale by
`AUDIO_GAIN` 64 to reach i16 full scale (512 × 64 = 32 768), clip, and push the
whole frame with one `audio.play`.  The kernel's 8192-sample ring (≈186 ms)
absorbs the gap between the ~16.7 ms production cadence and the SB16's ~93 ms
block drain.

**The DC blocker — `rgy`'s DAC maps silence to −8.**  The first captures hummed:
a large music-dependent DC offset (measured `amp_l + amp_r ≈ −128`, i16 −8192,
while a channel sat stopped).  Root cause is in `rgy`: its DAC is offset-binary —
`dac.rs`'s `write(amp)` maps `[0,15] → [−8,+7]`, so digital **0 → analog −8** —
and every channel writes `dac.write(0)` during a square wave's low phase *and*
whenever it is powered-but-inactive (length expired), so a stopped channel
latches a constant −8 that the mixer then scales by master volume (up to ×8) +
pan.  **Real DMG hardware has no such offset** (its DAC volume 0 is silence),
and `rgy`'s own PC example (`core/examples/pc/hardware.rs`) never subtracts the
centre either — there is no upstream contract to match.  `rgy` is a git
dependency (a fragile, uncommitted checkout), so the fix is guest-side: a
one-pole **DC blocker** (high-pass) on the converted stream,

`y[n] = (x[n] − x[n−1]) + (R · y[n−1])`,  R = 32 582 / 32 768 ≈ 0.99432
→ fc = −ln(R)·rate/2π ≈ **40 Hz**.

GB music is ≥ ~50 Hz and the offset only moves at note boundaries (tens of ms
apart), so a 40 Hz high-pass strips it without touching the audio — strictly
*more* correct than passing `rgy`'s raw output.  Verified host-side by a Python
simulation mirroring the integer arithmetic before spending a reboot cycle:
fc 39.95 Hz, a 440 Hz tone passes at gain 0.995, a DC step settles in ~23 ms
(~1000 samples), overflow impossible (|y| ≤ 2× i16 full scale, so
`y × 32582` ≪ i64 max), and the residual (~−88) is capture-invisible through
the kernel's i16→U8 conversion.

**Verification (KVM, MCP QEMU, wav backend; POKEMON RED).**  `task-run gb.wasm`:
**255/255** functions JIT-compiled, zero rejects, no traps, `ops/frame=0` (the
audio path lifted the count from the documented 249/249).  Captured WAV, before
vs after:

- **Before** (`qemu-audio-before-dcfix.wav`, 996 s): 974/996 s carried
  |mean| > 1000.  The hum was near-constant — sections with only **2–11 distinct
  values** at mean ≈ −4900 to −6000 — and even the music sections sat on −4000
  to −15000 of DC.
- **After** (`qemu-audio.wav`): **no DC hum anywhere.**  Music at mean ≈ **91**
  (the offset gone), rms 7147, **237 distinct amplitudes**, tonal pitch
  **146.5 Hz (D3)** with its 292 Hz second harmonic, mono (L/R corr 1.000).  The
  blocker removed the offset and left the music intact.

**Frame timing.**  21–34 ms/frame under `task-run` + audio (median ~24), in line
with the pre-DC-blocker build (22–30) — the filter is not a regression (~5 ops
per sample against 70 224 emulated cycles per frame).  The ~11 ms/frame figure
quoted for gb is video-only under the synchronous `run` context; audio needs the
scheduler (the PCM pump lives in `scheduler.rs`), so the honest number with
audio is the ~24 ms task-run one.

**Deferred.**  The startup click — the first SB16 DMA block reads BSS zeros
before the first refill (u8 0 → −32512) — is unchanged and still deferred: a
kernel-side fix (pre-fill the DMA buffer with the silence pad) would need a
rebuild + full re-verification for a cosmetic one-block artefact.

---

## Sprint 4 — NES APU → PCM ring (nes-wasm); the silent-APU question

In progress 2026-12-13.  The **wiring and the whole audio pipeline are done and
verified**; what is *not* working is that the ROM never drives the APU, so the
output is silence.  Diagnosis below; the open question is emulator-side, not
audio-plumbing.

**Wiring.**  `userland/nes-wasm` replaces the `NoAudio` speaker stub with
`PcmSpeaker` — a runes `Speaker` whose `queue()` appends to a fixed 2048-sample
`static mut` ring — and the frame loop drains it **once per presented frame**
with a single `audio.play` host call at runes' own `AUDIO_SAMPLE_FREQ`
(44 100), the drain-once-per-frame discipline gb-wasm uses for its APU stream.
The import lives under its own wasm module (`#[link(wasm_import_module =
"audio")]`, symbol `play`), matching the kernel's `register_host("audio", …)`;
a plain `extern "C"` block would import under `env`.

**The pipeline is lossless and correctly paced.**  Under KVM / MCP QEMU the
30-frame report shows `aud_q` (APU `queue()` calls) growing ~734/frame,
`aud_d` = frame − 1 (one drain per frame), and `aud_p` (samples the kernel
accepted) **equal to `aud_q` exactly** — `drain#1..3` report `n=733 ret=733`,
`n=734 ret=734`, i.e. one NTSC frame's 29 780 cycles ÷ (1 789 773 / 44 100 ≈
40.6 cycles/sample).  Golden frame-12 checksum exact (`nz=32272
cks=17e70da5`), 157/157 functions compiled, `ops/frame=0`.

**The kernel path is proven end-to-end.**  A leftover diagnostic that forced
pulse1 produced a tone that appeared in the QEMU `wav` capture at the frequency
it asked for — so APU → static ring → `audio.play` → kernel PCM ring → SB16 DMA
→ QEMU is correct, and the guest→kernel handoff loses nothing.

**A false lead, corrected.**  That diagnostic's comment claimed 880 Hz, but
`write_reg4(0x0F)` puts `0x0F & 7 = 7` in the period's *high* bits, giving
period 0x7F2 = 2034 → 1 789 773/(16·2035) = **55 Hz**.  Re-poked every 30
frames with a 254-quarter-frame length it was a near-continuous 55 Hz drone
that masked the game's (absent) output — the "55 Hz sawtooth" first seen in the
capture was the poke, not the ROM.  Removed.

**The open question: the ROM never drives the APU.**  With the poke gone the
capture is silence (constant u8 128), and `apu.read_status()` (the 0x4015
length flags) reads **0 on every single report** across ~150 s of runtime —
title screen, player-select menu, *and* gameplay (Mario on the level with
enemies; START registered, so input and video are both fine).  The APU ticks at
the right rate and makes sound when poked directly, and runes' CPU →
`write_without_tick` dispatch demonstrably reaches 0x40xx — the 0x4016
controller strobe lives in the *same* `match addr >> 12` arm as the APU
registers, and input works — yet no channel is ever enabled.

  Candidates, **untested**: (a) the music driver's PRG bank is not mapped
  (MMC3 bank switching), so the music code never executes; (b) runes' APU
  frame-counter IRQ never fires and the game's music driver stalls waiting on
  it.  Settling it needs either an APU-write counter in the local runes checkout
  (there is precedent — it already carries debug counters) or a bank-map trace.

**DOOM audio: not started.**  No `audio` / `sfx` / `mixer` references anywhere
in `userland/doom`.

**Diagnostics left in place (marked TEMP DIAG):** the `AUDIO_Q/D/P` counters,
the `last16` sample window, and the `apu_status` line in the 30-frame report.
They are what localised all of the above; remove once the APU question is
answered.

## DOOM sound — Sprint 4 status (2026-12-13)

### Implementation complete, runtime unverified

The DOOM audio mixer (`userland/doom/doom-src/i_sound.c`) is implemented and compiles cleanly:
- 8-channel software mixer adapted from the classic DOOM Linux mixer
- Lazy sfx loading from WAD (`ds<name>` lumps) via `W_CacheLumpNum`
- Volume LUT (16×256), pitch step table (256 entries, iterative 2^(1/64))
- Real-time mix length derived from `uptime_ms` (not fixed 512 samples/frame)
- Output via `audio.play(ptr, len_i16, 11025)` host function to kernel PCM ring
- Debug output confirms `I_InitSound` runs (serial shows `[i_sound] I_InitSound called` + `initialization complete`)

### What works
- DOOM renders video (attract mode cycles TITLEPIC → CREDIT → DOOM title)
- Keyboard input via gamepad API is wired (`task-run doom.wasm keyboard` auto-focuses)
- Sound system initializes without errors
- All 563/563 functions JIT-compiled (zero rejects)

### What doesn't work (yet)
- **No sfx audible** in QEMU WAV capture despite menu navigation
- Menu sounds (`sfx_swtchx`, `sfx_pstop`, `sfx_stnmov`) are not producing output
- Root cause unclear: either sfx lumps fail to load, or channels don't activate, or mixer doesn't submit

### Debugging state
- Added debug output to `load_sfx` and `I_StartSound` (prints id, name, lump number, data pointer, length)
- Debug output confirmed `I_InitSound` runs, but no `load_sfx` or `I_StartSound` output appears
- This suggests either:
  1. Menu sounds are not being triggered (input routing issue?)
  2. `S_StartSound` is not reaching `I_StartSound` (s_sound.c issue?)
  3. Sound IDs are invalid (sfx_id < 1 or > NUMSFX)
  4. `snd_SfxVolume` is 0 (unlikely, initialized to 15)

### Next steps
1. Verify menu sounds are actually being triggered (add debug to `S_StartSound` in s_sound.c)
2. Check if sfx lumps exist in the WAD (`dsPSTOP`, `dsSWTCHN`, `dsSTNMov`)
3. Trace the call path: keyboard event → `M_Responder` → `S_StartSound` → `I_StartSound` → `load_sfx`
4. Verify `audio.play` host function is being called from `I_SubmitSound`

### Known issues
- Attract mode does not advance to main menu automatically (requires manual key press)
- Once in demo playback, any key pops up the control panel (expected DOOM behavior)
- The control panel menu (MainDef) should play `sfx_swtchn` on open, `sfx_pstop` on arrow navigation

---


## Session summary (continued)

**DOOM audio implementation:** The mixer is complete and initializes, but sfx are not audible. Debug output confirms `I_InitSound` runs, but no `load_sfx` or `I_StartSound` calls appear when navigating menus. The issue is likely in the call path from keyboard events to `S_StartSound`, or the sfx lumps are not being found in the WAD.

**Next debugging step:** Add debug output to `S_StartSound` in `s_sound.c` to verify it's being called, then trace why `I_StartSound` is not reached.

