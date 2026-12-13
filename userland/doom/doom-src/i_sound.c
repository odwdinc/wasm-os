// i_sound.c - WASM software mixer for DOOM sfx (E3 epic, Sprint 4).
//
// Adapted from the classic DOOM Linux 16-bit mixer (kept as i_sound.c.bak):
// 8-bit unsigned source samples, precomputed per-channel volume LUTs, 8
// internal channels, 11025 Hz.  Two changes make it fit this OS:
//
//   * Output goes to the kernel PCM ring via the `audio` host module
//     (`audio.play(ptr, len_i16, rate)`) instead of a /dev/dsp write, and is
//     mixed straight to **mono** i16 — the kernel sink is mono.
//   * The mix length follows **elapsed real time**, not a fixed 512 samples
//     per call.  DOOM calls I_UpdateSound/I_SubmitSound once per rendered
//     frame, whose rate is not the audio rate; mixing a fixed count would
//     over- or under-feed the ring (drops or gaps).  Deriving the count from
//     uptime keeps the pitch exact regardless of frame rate.
//
// Sample data is loaded lazily from the WAD (`ds<name>` lumps) on first
// I_StartSound, so a title screen that never fires an sfx loads nothing.

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>

#include "z_zone.h"
#include "i_system.h"
#include "i_sound.h"
#include "m_argv.h"
#include "m_misc.h"
#include "w_wad.h"
#include "doomdef.h"

// ── kernel host fns ───────────────────────────────────────────────────────────
__attribute__((import_module("audio"), import_name("play")))
extern int wasm_audio_play(void* ptr, int len, int rate);

__attribute__((import_module("env"), import_name("uptime_ms")))
extern int wasm_uptime_ms(void);

__attribute__((import_module("env"), import_name("print")))
extern void wasm_print(const char* ptr, int len);

__attribute__((import_module("env"), import_name("print_int")))
extern void wasm_print_int(int val);

__attribute__((import_module("env"), import_name("print_hex")))
extern void wasm_print_hex(int val);

// ── mixer geometry ────────────────────────────────────────────────────────────
#define SAMPLECOUNT   512     // hard cap on samples mixed per submit
#define NUM_CHANNELS  8
#define SAMPLERATE    11025   // Hz — DOOM's native sfx rate

// Volume LUT: vol_lookup[vol*256 + sample] -> signed 16-bit contribution.
// DOOM sfx are 8-bit unsigned (silence = 128); vol is 0..15 (snd_SfxVolume).
// 17 ~= 32767/(128*15), so a full-scale loudest sample lands near i16 max and
// |contribution| can never overflow i16 on its own (only the 8-channel sum can).
static int vol_lookup[16*256];

static unsigned char*  channels[NUM_CHANNELS];
static unsigned char*  channelsend[NUM_CHANNELS];
static int*            channelvol[NUM_CHANNELS];
static unsigned int    channelstep[NUM_CHANNELS];        // 16.16 samples/output
static unsigned int    channelstepremainder[NUM_CHANNELS];
static int             lengths[NUMSFX];
static int             steptable[256];                  // 16.16, pitch -> step
static int             mix_count;                       // samples in mixbuffer
static unsigned        alloc_tick;                     // for stealing oldest

static short mixbuffer[SAMPLECOUNT];

// 16.16 playback step for a pitch byte (NORM_PITCH 128 == 1.0x).
// Iterative rather than pow(): the port links with -nostdlib, so there is no
// libm.  r = 2^(1/64); start at p=0 by dividing 65536 down 128 times, then
// multiply up so steptable[128] lands exactly on 65536.
static void build_steptable(void)
{
    const double r = 1.01090715;   // 2^(1/64)
    double v = 65536.0;
    int p, i;
    for (i = 0; i < 128; i++)
        v /= r;
    for (p = 0; p < 256; p++) {
        steptable[p] = (int)v;
        v *= r;
    }
}

static void build_vollookup(void)
{
    int v, s;
    for (v = 0; v < 16; v++)
        for (s = 0; s < 256; s++)
            vol_lookup[v*256 + s] = (s - 128) * v * 17;
}

// Load (once) the raw 8-bit sample for sfx `id` from the WAD.
static void load_sfx(int id)
{
    sfxinfo_t* sfx = &S_sfx[id];
    char name[16];
    int lump;

    if (sfx->data)
        return;

    sprintf(name, "ds%s", sfx->name);
    wasm_print("[i_sound] load_sfx: id=", 8);
    wasm_print_int(id);
    wasm_print(" name=", 6);
    wasm_print(name, 8);
    wasm_print("\n", 1);

    lump = W_CheckNumForName(name);
    wasm_print("[i_sound] W_CheckNumForName returned ", 33);
    wasm_print_int(lump);
    wasm_print("\n", 1);

    if (lump < 0) {
        wasm_print("[i_sound] lump not found, trying dspistol\n", 39);
        lump = W_GetNumForName("dspistol");   // shareware/DOOM-II mismatch fallback
        wasm_print("[i_sound] dspistol lump=", 23);
        wasm_print_int(lump);
        wasm_print("\n", 1);
    }

    sfx->data = (void*)W_CacheLumpNum(lump, PU_STATIC);
    lengths[id] = W_LumpLength(lump);
    wasm_print("[i_sound] loaded data=", 19);
    wasm_print_hex((int)sfx->data);
    wasm_print(" length=", 8);
    wasm_print_int(lengths[id]);
    wasm_print("\n", 1);
}

void I_InitSound(void)
{
    wasm_print("[i_sound] I_InitSound called\n", 25);
    build_steptable();
    build_vollookup();
    memset(channels, 0, sizeof(channels));
    mix_count = 0;
    wasm_print("[i_sound] initialization complete\n", 31);
}

void I_ShutdownSound(void)
{
    memset(channels, 0, sizeof(channels));
}

void I_SetChannels(void) { }

int I_GetSfxLumpNum(sfxinfo_t* sfx)
{
    char name[16];
    sprintf(name, "ds%s", sfx->name);
    return W_CheckNumForName(name);
}

// handle == channel slot + 1 (opaque to s_sound.c, which only passes it back).
int I_StartSound(int id, int vol, int sep, int pitch, int priority)
{
    int slot = -1;
    int i;

    (void)sep; (void)priority;
    load_sfx(id);

    wasm_print("[i_sound] I_StartSound id=", 26);
    wasm_print_int(id);
    wasm_print(" data=", 6);
    wasm_print_hex((int)S_sfx[id].data);
    wasm_print(" length=", 8);
    wasm_print_int(lengths[id]);
    wasm_print("\n", 1);

    if (!S_sfx[id].data || lengths[id] <= 0)
        return 0;

    for (i = 0; i < NUM_CHANNELS; i++)
        if (!channels[i]) { slot = i; break; }
    if (slot < 0) {                       // steal the oldest channel
        slot = 0;
        for (i = 1; i < NUM_CHANNELS; i++)
            if (channelstep[i] && channelstepremainder[i] > channelstepremainder[slot])
                slot = i;
    }

    channels[slot]            = (unsigned char*)S_sfx[id].data;
    channelsend[slot]         = channels[slot] + lengths[id];
    channelvol[slot]          = &vol_lookup[(vol & 15) * 256];
    channelstep[slot]         = (unsigned int)steptable[pitch & 255];
    channelstepremainder[slot]= 0;
    alloc_tick++;
    return slot + 1;
}

void I_StopSound(int handle)
{
    if (handle >= 1 && handle <= NUM_CHANNELS)
        channels[handle - 1] = 0;
}

int I_SoundIsPlaying(int handle)
{
    return (handle >= 1 && handle <= NUM_CHANNELS) && channels[handle - 1] != 0;
}

void I_UpdateSoundParams(int handle, int vol, int sep, int pitch)
{
    // Volume/pitch are re-applied by s_sound.c on the next I_StartSound for a
    // new sound; mid-sound updates are not needed for this port.
    (void)handle; (void)vol; (void)sep; (void)pitch;
}

// Mix `n` output samples (elapsed real time) from the active channels.
void I_UpdateSound(void)
{
    static unsigned last_ms = 0;
    unsigned now = (unsigned)wasm_uptime_ms();
    unsigned dt = now - last_ms;
    int n, i, chan;

    last_ms = now;
    n = (int)(((unsigned long)dt * SAMPLERATE) / 1000);
    if (n < 1)  n = 1;
    if (n > SAMPLECOUNT) n = SAMPLECOUNT;
    mix_count = n;

    for (i = 0; i < n; i++) {
        int dl = 0;
        for (chan = 0; chan < NUM_CHANNELS; chan++) {
            if (channels[chan]) {
                unsigned char sample = *channels[chan];
                dl += channelvol[chan][sample];
                channelstepremainder[chan] += channelstep[chan];
                channels[chan] += channelstepremainder[chan] >> 16;
                channelstepremainder[chan] &= 65535;
                if (channels[chan] >= channelsend[chan])
                    channels[chan] = 0;
            }
        }
        if (dl > 32767)       dl = 32767;
        else if (dl < -32768) dl = -32768;
        mixbuffer[i] = (short)dl;
    }
}

void I_SubmitSound(void)
{
    if (mix_count > 0)
        wasm_audio_play(mixbuffer, mix_count, SAMPLERATE);
    mix_count = 0;
}