# E3 / SB16 — voice/DMA path VERIFIED; the ring-dry bug was guest-side (handoff, CLOSED)

**Status (2026-12-12):** SB16 voice/DMA path verified end to end (byte-order bug fixed;
output tracks the DMA fill — test 2: constant 0xC0 fill → WAV +16640, 0x40 fill → −16128,
flip at the scheduled time).  No QEMU-side probe was needed.  The remaining "audio never
plays" symptom was **guest-side**: the Sprint-1 `pump_core` discard-drain (≤512 samples,
thrown away, every scheduler iteration) emptied the PCM ring before `pump_pcm`'s block-IRQ
drain ever saw it — `n=0` on every refill.  Fixed 2026-12-12 by removing the discard drain
(`pump_pcm` is now the ring's only consumer); live result: `audio_tone.wasm`'s 440 Hz
square wave in the captured WAV at 441.5 Hz, amplitudes exactly the mixeng U8→S16
conversion ((V−127)×256: 0x9f→+8192, 0x60→−7936).  The old "constant 256 / 99.8 %"
capture was our own silence pad (U8 128 → +256) through a working voice.

Everything below this line is the **original, now-superseded** handoff, kept for the
QEMU-side reference it contains.

## 1. Symptom

The guest programs an SB16 (CT1747) and fills its 8-bit DMA ring with a clean 440 Hz
square wave, but QEMU's captured audio is ~99.8 % placeholder — the tone never plays.

Rig: MCP QEMU, `QEMU 10.0.13`, args include
`-audiodev id=snd0,driver=wav,path=target/qemu-audio.wav -device sb16,audiodev=snd0`.
**The binding is confirmed active** — the wav file is created and grows while the guest runs.

## 2. Evidence

| Observation | Value | Meaning |
|---|---|---|
| WAV header | 44100 Hz / 16-bit / stereo | DSP sample rate is correct (rules out the old "voice at 11025" pitch theory) |
| DMA buffer readback (guest) | 1788×`0x9f` + 1796×`0x60` + 512×`0x80` | clean 440 Hz square wave **is** in the buffer at phys `0x100000` |
| DMA status | `0x20` | DREQ ch1 asserted |
| Captured WAV | ~99.8 % value `255`, ~0.15 % tone values | tone never reaches the voice/output |
| Block-completion IRQ cadence | **~10 ms** (measured `uptime_ms` between refills) | should be ~93 ms for a 4096-byte block at 44100 Hz — i.e. ~9× too fast |

## 3. What is proven correct (guest side)

1. DSP reset handshake → reads back version 4.5.
2. **Rate** `0x41` + **hi** + **lo** = 44100.  ~~QEMU `dsp_get_hilo` takes the *first* byte
   as low, so lo-first is right.~~  **Correction (2026-12-12):** `dsp_get_data` pops
   **last-written-first** (`in2_data[--in_index]`, `sb16.c:407`), so the *first* byte written
   lands in the *second* pop — the LOW byte must be written **last**, i.e. hi-first on the
   wire.  The original lo-first wire order was the ~9× block-cadence bug (10 ms blocks);
   hi-first gives the correct ~91 ms cadence and the 44100 Hz WAV header.
3. **Block size** `0x48` + **lo** + **hi** = 4095 (wire value `n−1`; QEMU adds 1).  Same
   LIFO rule as the rate: `dsp_get_lohi` assigns first pop to `hi`, so the low byte is
   written first.  ~~hi + lo~~ — corrected 2026-12-12; cadence confirms (4096-byte blocks
   every ~91 ms = 44100 Hz).
4. **DMA ch1**: single-mask port `0x0A` (bit2 = mask/unmask enable, bits1-0 = channel; so
   `0x05` masks ch1, `0x01` unmasks), flip-flop reset, page=`0x10`, addr=`0x0000`,
   count=`4095`, mode=`0x55` (auto-init), unmask. Base = `0x100000`.
5. `0x1C` (8-bit auto-init) → QEMU `dma_cmd8` → `continue_dma8` → `control(s,1)` →
   `hold_DREQ` + `AUD_set_active_out(voice,1)`.
6. Refill loop: poll mixer reg `0x82` bit 0, ack by reading DSP status `0x22E` (QEMU's `0x0e`
   read handler clears mixer bit 0 — verified), drain the PCM ring, convert i16→u8, write
   4096 bytes.

## 4. The anomaly + the code path that matters

`SB_read_DMA` (`hw/audio/sb16.c:1214`) is the i8257 transfer handler:

```c
static int SB_read_DMA (void *opaque, int nchan, int dma_pos, int dma_len)
{
    SB16State *s = opaque;
    ...
    if (s->voice) {
        free = s->audio_free & ~s->align;
        if ((free <= 0) || !dma_len) {
            return dma_pos;              // no write, no IRQ
        }
    }
    else {
        free = dma_len;                  // <-- free-runs a FULL block
    }
    copy = free;
    till = s->left_till_irq;
    if (till <= copy) { if (s->dma_auto == 0) copy = till; }   // dma_auto==1 -> copy stays = free
    written = write_audio (s, nchan, dma_pos, dma_len, copy);
    dma_pos = (dma_pos + written) % dma_len;
    s->left_till_irq -= written;
    if (s->left_till_irq <= 0) {
        s->mixer_regs[0x82] |= (nchan & 4) ? 2 : 1;   // the IRQ the guest polls
        qemu_irq_raise (s->pic);
        ...
    }
    ...
}
```

`write_audio` (`sb16.c:1178`) reads guest memory and pushes to the voice:

```c
copied = k->read_memory (isa_dma, nchan, tmpbuf, dma_pos, to_copy);  // i8257 reads phys 0x100000+pos
copied = AUD_write (s->voice, tmpbuf, copied);
```

A **10 ms** block cadence means every service writes a full block and fires the IRQ — i.e.
`free` is never the limiter. Two ways that happens:

- **(A) `s->voice == NULL`** → `free = dma_len` → free-runs; `AUD_write(NULL, …)` is a no-op →
  no audio → wav backend writes placeholder. Fits *all* symptoms.
- **(B) voice exists but `audio_free` is always large** (voice never drained) → same free-run.
  (Note: `audio_free` stuck at **0** is ruled out — that would make `SB_read_DMA` return early
  and the IRQ would *never* fire, contradicting the observed 10 ms IRQ.)

Either way the voice/audio-core path is not consuming the DMA, so the placeholder is all the
wav backend ever sees.

## 5. Questions for the QEMU side

1. Does `AUD_open_out` succeed for `sb16` with the `wav` driver in this build — is `s->voice`
   non-NULL after `continue_dma8`?
2. Is the audio core actually processing the SB16 voice (`audio_run_out` → voice run callback)?
   Is `SB_audio_callback` (`sb16.c:1287`, sets `s->audio_free`) ever invoked with `free > 0`?
3. Does a **known-good SB16 guest** (real OS/driver) make any sound under this same
   QEMU + `wav`-backend rig? That isolates rig/QEMU vs. this driver.
4. Any QEMU-version regression in the SB16 voice/DMA path (10.0.x)?

## 6. Relevant code

### Guest — `kernel/src/drivers/sb16.rs`

```rust
// rate: 0x41, HIGH byte first (dsp_get_data pops last-written-first; see §3
// correction).  The original handoff showed lo-first — that was the cadence bug.
pub fn set_rate(rate: u32) {
    let (hi, lo) = rate_words(rate);          // (0xAC, 0x44) for 44100
    outb(DSP_WRITE, CMD_SET_RATE);            // 0x41
    outb(DSP_WRITE, hi);                      // 0xAC  <- first
    outb(DSP_WRITE, lo);                      // 0x44
}

unsafe fn dma_program_autoinit(phys: u64, n: u32) {
    outb(DMA_MASK, 0x05);                     // mask ch1 (bit2=mask, bits1-0=chan)
    outb(DMA_FLIPFLOP, 0x00);
    outb(DMA_PAGE1, dma_page(phys));          // 0x10
    outb(DMA_PAGEH1, dma_pageh(phys));        // 0 (QEMU has no page-high ports)
    outb(DMA_ADDR, (phys & 0xFF) as u8);
    outb(DMA_ADDR, ((phys >> 8) & 0xFF) as u8);
    let (lo, hi) = dma_count_bytes(n);        // n-1
    outb(DMA_COUNT, lo);
    outb(DMA_COUNT, hi);
    outb(DMA_MODE, DMA_MODE_AUTOINIT);        // 0x55
    outb(DMA_MASK, 0x01);                     // unmask ch1
}

pub fn start_autoinit(n: usize) -> bool {
    // ... checks ...
    outb(DSP_WRITE, CMD_SET_BLOCK);           // 0x48
    let (lo, hi) = len_bytes((n as u32) - 1); // wire value n-1 (QEMU adds 1)
    outb(DSP_WRITE, lo);                      // LOW first (LIFO dsp_get_data, §3)
    outb(DSP_WRITE, hi);
    dma_program_autoinit(DMA_LOW_PHYS, n as u32);
    outb(DSP_WRITE, CMD_8BIT_AUTOINIT);       // 0x1C
    true
}
```

### Guest — `kernel/src/drivers/audio.rs` (refill loop)

```rust
if sb16::poll_irq() {                 // mixer 0x82 bit 0
    sb16::ack_irq();                  // read 0x22E -> clears the flag
    let n = PCM.drain(&mut i16buf);   // PCM ring -> i16
    for i in 0..n { samples[i] = i16_to_u8(i16buf[i]); }
    for i in n.. { samples[i] = 128; } // silence pad
    sb16::dma_write(0, &samples);      // 4096 bytes -> phys 0x100000
}
```

`poll_irq` / `ack_irq`:
```rust
pub fn poll_irq() -> bool { outb(MIXER_ADDR, 0x82); inb(MIXER_DATA) & 1 != 0 }
pub fn ack_irq()          { let _ = inb(DSP_STATUS); }   // 0x22E read acks
```

### QEMU — `hw/audio/sb16.c` (key handlers)

- `SB_read_DMA` :1214 — quoted in §4.
- `write_audio` :1178 — `read_memory` + `AUD_write`.
- `continue_dma8` :207 — `AUD_open_out` then `control(s,1)`.
- `control` :178 — `hold_DREQ` + `AUD_set_active_out`.
- `dma_cmd8` :249 — rate: `if (-1==time_const){ if(freq<=0) freq=11025 } else {...}`.
- `SB_audio_callback` :1287 — `s->audio_free = free`.
- `0x0e` read handler :1037 — clears mixer `0x82` bit 0 (the ack).

### QEMU — `hw/dma/i8257.c`

- `i8257_dma_run` :348 — services a channel only when unmasked **and** DREQ set
  (`status & (mask<<4)`), re-armed via `dma_bh`.
- `i8257_dma_read_memory` :401 — `cpu_physical_memory_read((pageh<<24)|(page<<16)|now[ADDR] + pos, …)`.
- single-mask :210 — `data&4 ? mask|=1<<(data&3) : mask&=~(1<<(data&3))`.

## 7. Suggested first probe

Add a one-line `qemu_log`/`fprintf(stderr, …)` in `SB_read_DMA` printing `s->voice != NULL`,
`audio_free`, and `written` per call. If `voice == NULL` or `written` is always a full block
with `audio_free` pinned high, it's the voice/audiodev path (§5 Q1/Q2), not the guest.