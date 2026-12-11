// i_sound.c - Stub sound implementation for WASM
#include "doomdef.h"
#include "i_sound.h"
#include "doomtype.h"

// Sound stubs - no audio support initially
void I_InitSound(void)
{
    // No sound in this port
}

void I_ShutdownSound(void)
{
    // No-op
}

void I_SetChannels(void)
{
    // No-op
}

void I_UpdateSound(void)
{
    // No-op
}

void I_SubmitSound(void)
{
    // No-op
}

int I_GetSfxLumpNum(sfxinfo_t* sfx)
{
    // Return dummy lump number
    return 0;
}

void I_StartSound(int id, int vol, int sep, int pitch, int priority)
{
    // No sound
}

void I_StopSound(int id)
{
    // No-op
}

void I_SoundSetTimer(int duration)
{
    // No-op
}

// Music stubs
void I_InitMusic(void)
{
    // No music
}

void I_ShutdownMusic(void)
{
    // No-op
}

void I_PlaySong(int handle, int looping)
{
    // No-op
}

void I_PauseSong(int handle)
{
    // No-op
}

void I_ResumeSong(int handle)
{
    // No-op
}

void I_StopSong(int handle)
{
    // No-op
}

void I_UnRegisterSong(int handle)
{
    // No-op
}

int I_RegisterSong(void* data, int len)
{
    // Return dummy handle
    return 1;
}