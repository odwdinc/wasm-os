// i_wasm.c - Platform shim for WASM-First OS
#include "doomdef.h"
#include "doomtype.h"
#include "i_system.h"
#include "i_video.h"
#include "i_sound.h"

#include <stdlib.h>
#include <string.h>
#include <stdarg.h>

// Simple FILE typedef for stdio stubs
typedef struct FILE FILE;

// Seek constants (normally in unistd.h)
#define SEEK_SET 0
#define SEEK_CUR 1  
#define SEEK_END 2 

// ========== Host Function Imports ==========
__attribute__((import_module("env"), import_name("fb_blit")))
extern void wasm_fb_blit(void* ptr, int width, int height);

__attribute__((import_module("env"), import_name("fb_present")))
extern void wasm_fb_present(void);

__attribute__((import_module("env"), import_name("read_char")))
extern int wasm_read_char(void);

__attribute__((import_module("env"), import_name("uptime_ms")))
extern int wasm_uptime_ms(void);

__attribute__((import_module("env"), import_name("sleep_ms")))
extern void wasm_sleep_ms(int ms);

__attribute__((import_module("env"), import_name("yield")))
extern void wasm_yield(void);

__attribute__((import_module("env"), import_name("exit")))
extern void wasm_exit(int code);

__attribute__((import_module("env"), import_name("print")))
extern void wasm_print(const char* ptr, int len);

__attribute__((import_module("env"), import_name("fs_read")))
extern int wasm_fs_read(const char* name, int name_len, void* buf, int buf_cap);

__attribute__((import_module("env"), import_name("fs_size")))
extern int wasm_fs_size(const char* name, int name_len);

// E2 epic: the gamepad API + the DE focus input queue (see I_PollInput).
__attribute__((import_module("env"), import_name("gamepad_state")))
extern int wasm_gamepad_state(void);

__attribute__((import_module("env"), import_name("input_next")))
extern long long wasm_input_next(void);

// E4 epic (Sprint 4): the window protocol's declare plane.  `win_present` says
// whether a desktop exists; `win_open` self-attaches a surface at this app's
// native size so the WM discovers it (env.win_list) instead of matching names
// against a hardcoded table.
__attribute__((import_module("env"), import_name("win_present")))
extern int wasm_win_present(void);

__attribute__((import_module("env"), import_name("win_open")))
extern int wasm_win_open(int w, int h);

// ========== Global State ==========
static byte* screen_buffer = NULL;
static int screen_width = 640;
static int screen_height = 400;
static int doom_width = 320;
static int doom_height = 200;

// Set command-line arguments from WASM host
// Called by Rust before D_DoomMain
// myargc and myargv are defined in m_argv.c
__attribute__((export_name("wasm_set_args")))
void wasm_set_args(int argc, char** argv) {
    extern int myargc;
    extern char** myargv;
    myargc = argc;
    myargv = argv;
}

// Force inclusion of fs functions (prevent dead code elimination)
static void force_fs_functions(void) {
    // Cast to void to reference functions without calling them
    (void)(int (*)(const char*, int, void*, int))wasm_fs_read;
    (void)(int (*)(const char*, int))wasm_fs_size;
}

// DOOM's default palette (RGB 0x00RRGGBB format)
static unsigned int doom_palette[256] = {
    0x00000000, 0x001f170b, 0x00170f07, 0x004b4b4b, 0x00ffffff, 0x001b1b1b, 0x00131313, 0x000b0b0b, 
    0x00070707, 0x002f371f, 0x00232b0f, 0x00171f07, 0x000f1700, 0x004f3b2b, 0x00473323, 0x003f2b1b, 
    0x00ffb7b7, 0x00f7abab, 0x00f3a3a3, 0x00eb9797, 0x00e78f8f, 0x00df8787, 0x00db7b7b, 0x00d37373, 
    0x00cb6b6b, 0x00c76363, 0x00bf5b5b, 0x00bb5757, 0x00b34f4f, 0x00af4747, 0x00a73f3f, 0x00a33b3b, 
    0x009b3333, 0x00972f2f, 0x008f2b2b, 0x008b2323, 0x00831f1f, 0x007f1b1b, 0x00771717, 0x00731313, 
    0x006b0f0f, 0x00670b0b, 0x005f0707, 0x005b0707, 0x00530707, 0x004f0000, 0x00470000, 0x00430000, 
    0x00ffebdf, 0x00ffe3d3, 0x00ffdbc7, 0x00ffd3bb, 0x00ffcfb3, 0x00ffc7a7, 0x00ffbf9b, 0x00ffbb93, 
    0x00ffb383, 0x00f7ab7b, 0x00efa373, 0x00e79b6b, 0x00df9363, 0x00d78b5b, 0x00cf8353, 0x00cb7f4f, 
    0x00bf7b4b, 0x00b37347, 0x00ab6f43, 0x00a36b3f, 0x009b633b, 0x008f5f37, 0x00875733, 0x007f532f, 
    0x00774f2b, 0x006b4727, 0x005f4323, 0x00533f1f, 0x004b371b, 0x003f2f17, 0x00332b13, 0x002b230f, 
    0x00efefef, 0x00e7e7e7, 0x00dfdfdf, 0x00dbdbdb, 0x00d3d3d3, 0x00cbcbcb, 0x00c7c7c7, 0x00bfbfbf, 
    0x00b7b7b7, 0x00b3b3b3, 0x00ababab, 0x00a7a7a7, 0x009f9f9f, 0x00979797, 0x00939393, 0x008b8b8b, 
    0x00838383, 0x007f7f7f, 0x00777777, 0x006f6f6f, 0x006b6b6b, 0x00636363, 0x005b5b5b, 0x00575757, 
    0x004f4f4f, 0x00474747, 0x00434343, 0x003b3b3b, 0x00373737, 0x002f2f2f, 0x00272727, 0x00232323, 
    0x0077ff6f, 0x006fef67, 0x0067df5f, 0x005fcf57, 0x005bbf4f, 0x0053af47, 0x004b9f3f, 0x00439337, 
    0x003f832f, 0x0037732b, 0x002f6323, 0x0027531b, 0x001f4317, 0x0017330f, 0x0013230b, 0x000b1707, 
    0x00bfa78f, 0x00b79f87, 0x00af977f, 0x00a78f77, 0x009f876f, 0x009b7f6b, 0x00937b63, 0x008b735b, 
    0x00836b57, 0x007b634f, 0x00775f4b, 0x006f5743, 0x0067533f, 0x005f4b37, 0x00574333, 0x00533f2f, 
    0x009f8363, 0x008f7753, 0x00836b4b, 0x00775f3f, 0x00675333, 0x005b472b, 0x004f3b23, 0x0043331b, 
    0x007b7f63, 0x006f7357, 0x00676b4f, 0x005b6347, 0x0053573b, 0x00474f33, 0x003f472b, 0x00373f27, 
    0x00ffff73, 0x00ebdb57, 0x00d7bb43, 0x00c39b2f, 0x00af7b1f, 0x009b5b13, 0x00874307, 0x00732b00, 
    0x00ffdbdb, 0x00ffbbbb, 0x00ff9b9b, 0x00ff7b7b, 0x00ff5f5f, 0x00ff3f3f, 0x00ff1f1f, 0x00ff0000, 
    0x00ef0000, 0x00e30000, 0x00d70000, 0x00cb0000, 0x00bf0000, 0x00b30000, 0x00a70000, 0x009b0000, 
    0x008b0000, 0x007f0000, 0x00730000, 0x00670000, 0x005b0000, 0x00e7e7ff, 0x00c7c7ff, 0x00ababff, 
    0x008f8fff, 0x007373ff, 0x005353ff, 0x003737ff, 0x001b1bff, 0x000000ff, 0x000000e3, 0x000000cb, 
    0x000000b3, 0x0000009b, 0x00000083, 0x0000006b, 0x00000053, 0x00ffebdb, 0x00ffd7bb, 0x00ffc79b, 
    0x00ffb37b, 0x00ffa35b, 0x00ff8f3b, 0x00ff7f1b, 0x00f37317, 0x00eb6f0f, 0x00df670f, 0x00d75f0b, 
    0x00cb5707, 0x00c34f00, 0x00b74700, 0x00af4300, 0x00ffffd7, 0x00ffffb3, 0x00ffff8f, 0x00ffff6b, 
    0x00ffff47, 0x00ffff23, 0x00ffff00, 0x00a73f00, 0x009f3700, 0x00932f00, 0x00872300, 0x004f3b27, 
    0x00432f1b, 0x00372313, 0x002f1b0b, 0x00000047, 0x0000003b, 0x0000002f, 0x00000023, 0x00000017, 
    0x0000000b, 0x00ff9f43, 0x00ffe74b, 0x00ff7bff, 0x00ff00ff, 0x00cf00cf, 0x009f009b, 0x006f006b, 
    0x00a76b6b, 0x00ffffff, 0x00ffffff, 0x00ffffff, 0x00ffffff, 0x00ffffff, 0x00ffffff, 0x00ffffff
};

// ========== Video Implementation ==========
void I_InitGraphics(void) {
    screen_buffer = malloc(screen_width * screen_height * 4);
    if (!screen_buffer) {
        wasm_print("Failed to allocate framebuffer\n", 30);
        wasm_exit(1);
    }
    memset(screen_buffer, 0, screen_width * screen_height * 4);

    // E4 epic (Sprint 4): declare the window so the WM discovers it via
    // env.win_list — no WM source edit needed to window an app.  With no
    // desktop this is a no-op, so `task-run doom.wasm` keeps rendering to the
    // framebuffer byte-for-byte as before.
    if (wasm_win_present() != 0) {
        int surf = wasm_win_open(screen_width, screen_height);
        if (surf < 0) {
            // Pool full, or a context that cannot own a surface.  DOOM keeps
            // running; it just cannot render windowed.
            static const char msg[] = "doom: win_open failed, rendering globally\n";
            wasm_print(msg, (int)sizeof(msg) - 1);
        }
    }
}


void I_ShutdownGraphics(void) {
    if (screen_buffer) {
        free(screen_buffer);
        screen_buffer = NULL;
    }
}

void I_UpdateNoBlit(void) {
    // No-op - called before I_FinishUpdate
}

void I_FinishUpdate(void) {
    extern byte* screens[5];
    byte* doom_buffer = screens[0];
    
    if (!doom_buffer || !screen_buffer) return;
    
    // Use C89 style for loops
    int y, x;
    for (y = 0; y < doom_height; y++) {
        for (x = 0; x < doom_width; x++) {
            byte palette_idx = doom_buffer[y * doom_width + x];
            unsigned int rgb = doom_palette[palette_idx];
            
            int screen_x = x * 2;
            int screen_y = y * 2;
            unsigned int* fb = (unsigned int*)screen_buffer;
            
            fb[screen_y * screen_width + screen_x] = rgb;
            fb[screen_y * screen_width + screen_x + 1] = rgb;
            fb[(screen_y + 1) * screen_width + screen_x] = rgb;
            fb[(screen_y + 1) * screen_width + screen_x + 1] = rgb;
        }
    }
    
    wasm_fb_blit(screen_buffer, screen_width, screen_height);
    wasm_fb_present();
}

void I_SetPalette(byte* palette) {
    int i;
    for (i = 0; i < 256; i++) {
        int r = palette[i*3];
        int g = palette[i*3+1];
        int b = palette[i*3+2];
        doom_palette[i] = (r << 16) | (g << 8) | b;
    }
}

// ========== System Implementation ==========
int I_GetTime(void) {
    // DOOM's clock is 35 tics/second, so tics = ms * 35 / 1000.  (The old
    // `uptime_ms()/35` read as "one tic per 35 ms" and ran the game 19% slow:
    // TryRunTics divides this by `ticdup` to get its wall-clock reference.)
    return (int)((unsigned int)wasm_uptime_ms() * 35u / 1000u);
}

void I_Sleep(int ms) {
    if (ms > 0) {
        wasm_sleep_ms(ms);
    }
    wasm_yield();  // Always yield to cooperative scheduler
}

void I_PollInput(void);   // defined in the input section below

void I_StartTic(void) {
    // Called at start of each game tic (NetUpdate runs it once per tic on the
    // normal path).  Poll the gamepad API + the routed input queue (raw keys +
    // mouse) and post DOOM events — see the input section at the bottom of
    // this file.
    I_PollInput();
}

void I_Quit(void) {
    I_ShutdownGraphics();
    wasm_exit(0);
}

// Minimal vsnprintf: %d/%i (int), %u (uint), %x/%X (hex), %s (string; precision
// truncates), %c (char), %% (literal), with the flags/width/precision/length
// grammar around them.
//
// The flags and width/precision matter: DOOM builds lump names with them —
// st_stuff.c's `sprintf (name, "STCFN%.3d", i+33)` is how the status-bar
// collection glyphs are looked up.  The old version jumped straight from '%'
// to the conversion character, so anything in between fell into `default` and
// was echoed verbatim: the name came out as the literal "STCFN%.3d", W_Check-
// NumForName missed, and the game died with
// "W_GetNumForName: STCFN%.3d not found!".
//
// Length modifiers (h/l/L/z/j/t) are parsed and discarded — on wasm32 every
// integer type is 32 bits, so `va_arg(ap, int)` is right for all of them.
static int wasm_vsnprintf(char* buf, int size, const char* fmt, va_list ap) {
    int out = 0;
    for (const char* p = fmt; *p && out < size - 1; p++) {
        if (*p != '%') { buf[out++] = *p; continue; }
        p++;

        // ── flags ───────────────────────────────────────────────────────────
        int left = 0, zero = 0, plus = 0, space = 0;
        for (;;) {
            if      (*p == '-') { left = 1; p++; }
            else if (*p == '0') { zero = 1; p++; }
            else if (*p == '+') { plus = 1; p++; }
            else if (*p == ' ') { space = 1; p++; }
            else if (*p == '#') { p++; }        // alternate form: not needed
            else break;
        }

        // ── width ───────────────────────────────────────────────────────────
        int width = 0;
        if (*p == '*') { width = va_arg(ap, int); p++; }
        else { while (*p >= '0' && *p <= '9') { width = width * 10 + (*p - '0'); p++; } }
        if (width < 0) { left = 1; width = -width; }

        // ── precision ───────────────────────────────────────────────────────
        int prec = -1;
        if (*p == '.') {
            p++;
            prec = 0;
            if (*p == '*') { prec = va_arg(ap, int); p++; }
            else { while (*p >= '0' && *p <= '9') { prec = prec * 10 + (*p - '0'); p++; } }
        }

        // ── length modifiers: parsed, discarded ─────────────────────────────
        while (*p == 'h' || *p == 'l' || *p == 'L' || *p == 'z'
               || *p == 'j' || *p == 't') p++;

        // Convert into `tmp` (most-significant first), tracking the sign.
        char tmp[32];
        int  tlen = 0;
        char sign = 0;
        int  is_str = 0;
        const char* s = NULL;

        switch (*p) {
        case 'd': case 'i': {
            long long v = (long long)va_arg(ap, int);
            unsigned long long u;
            char d[24]; int n = 0;
            if (v < 0) { sign = '-'; u = (unsigned long long)(-(v + 1)) + 1; }
            else { if (plus) sign = '+'; else if (space) sign = ' ';
                   u = (unsigned long long)v; }
            if (u == 0) d[n++] = '0';
            else { while (u) { d[n++] = (char)('0' + (int)(u % 10)); u /= 10; } }
            while (n > 0 && tlen < (int)sizeof(tmp)) tmp[tlen++] = d[--n];
            break;
        }
        case 'u': {
            unsigned long long u = (unsigned long long)va_arg(ap, unsigned int);
            char d[24]; int n = 0;
            if (u == 0) d[n++] = '0';
            else { while (u) { d[n++] = (char)('0' + (int)(u % 10)); u /= 10; } }
            while (n > 0 && tlen < (int)sizeof(tmp)) tmp[tlen++] = d[--n];
            break;
        }
        case 'x': case 'X': {
            unsigned long long u = (unsigned long long)va_arg(ap, unsigned int);
            int up = (*p == 'X');
            char d[24]; int n = 0;
            if (u == 0) d[n++] = '0';
            else {
                while (u) {
                    int dg = (int)(u & 0xF);
                    d[n++] = (char)(dg < 10 ? '0' + dg : (up ? 'A' : 'a') + (dg - 10));
                    u >>= 4;
                }
            }
            while (n > 0 && tlen < (int)sizeof(tmp)) tmp[tlen++] = d[--n];
            break;
        }
        case 's':
            is_str = 1;
            s = va_arg(ap, const char*);
            if (!s) s = "(null)";
            {
                int n = 0;
                while (s[n] && (prec < 0 || n < prec) && tlen < (int)sizeof(tmp))
                    tmp[tlen++] = s[n++];
            }
            break;
        case 'c':
            is_str = 1;
            if (tlen < (int)sizeof(tmp)) tmp[tlen++] = (char)va_arg(ap, int);
            break;
        case '%':
            if (out < size - 1) buf[out++] = '%';
            continue;
        default:
            if (out < size - 1) buf[out++] = '%';
            if (*p && out < size - 1) buf[out++] = *p;
            continue;
        }

        // Assemble [sign][zero-pad to precision][value], then space-pad to
        // the width.  Precision zero-pads numbers but truncates strings.
        char full[80];
        int  flen = 0;
        if (sign && flen < (int)sizeof(full)) full[flen++] = sign;
        {
            int zp = (!is_str && prec > tlen) ? prec - tlen : 0;
            while (zp-- > 0 && flen < (int)sizeof(full)) full[flen++] = '0';
        }
        for (int i = 0; i < tlen && flen < (int)sizeof(full); i++) full[flen++] = tmp[i];

        int pad = width > flen ? width - flen : 0;
        if (!left && !(zero && !is_str)) {
            while (pad-- > 0 && out < size - 1) buf[out++] = ' ';
        }
        for (int k = 0; k < flen && out < size - 1; k++) buf[out++] = full[k];
        if (left) {
            while (pad-- > 0 && out < size - 1) buf[out++] = ' ';
        }
    }
    buf[out] = '\0';
    return out;
}

// Real sprintf / snprintf (declared in stub-headers/stdio.h).  DOOM builds
// filenames and config paths with these; see the note there.
int sprintf(char* str, const char* fmt, ...) {
    va_list ap;
    int n;
    va_start(ap, fmt);
    n = wasm_vsnprintf(str, 0x7fffffff, fmt, ap);
    va_end(ap);
    return n;
}

int snprintf(char* str, size_t size, const char* fmt, ...) {
    va_list ap;
    int n;
    va_start(ap, fmt);
    n = wasm_vsnprintf(str, (int)size, fmt, ap);
    va_end(ap);
    return n;
}

void I_Error(char* error, ...) {
    char buf[256];
    va_list args;
    va_start(args, error);
    wasm_vsnprintf(buf, sizeof(buf), error, args);
    va_end(args);
    wasm_print("ERROR: ", 7);
    wasm_print(buf, strlen(buf));
    wasm_print("\n", 1);
    wasm_exit(1);
}

// ========== Input Implementation (E2 Sprint 2: gamepad + routed mouse + raw keys) ==========
//
// DOOM consumes input as *state*: G_Responder records ev_keydown/keyup into
// gamekeydown[] and ev_mouse into mousebuttons/mousex/mousey, and the per-tic
// G_BuildTiccmd reads that state.  I_PollInput is called from I_StartTic —
// NetUpdate runs it once per tic on the normal (non-singletics) path — and
// converts the kernel's E2 input APIs into DOOM events:
//
//   * gamepad_state() — the held controller bitmask (canonical stdctl
//     layout).  Button *edges* become ev_keydown/ev_keyup carrying the
//     *runtime* binding's value (g_game.c's key_* variables, defaulted by
//     m_misc.c), so menu rebinds keep working.  Mapping: d-pad = move,
//     A = fire, B = use, START = enter (menu select), SELECT = escape
//     (menu back).
//   * input_next() — the DE focus queue (DE epic Sprint 4): kind 1 = a raw
//     key (a = keycode, b = modifiers), kind 2 = mouse move with content-local
//     x/y, kind 3 = mouse button (a = mask, bit0 L / bit1 R / bit2 M; b =
//     up/down).  Moves accumulate into deltas — clamped per event so a cursor
//     teleport (focus change, window warp) cannot spike the view — and buttons
//     are held as state; one ev_mouse per poll carries both, in the encoding
//     G_Responder's ev_mouse handler expects (data1 = button mask, data2/3 =
//     move).  The mask bits already match DOOM's (data1&1/2/4).
//
// The kernel queues true press/release edges for the focused task, so a raw
// key maps straight through: kind 1 with the release marker (bit15 of `b`) is
// ev_keyup, without it ev_keydown.  The routing-only codes (Ctrl 0x8007, Alt
// 0x8008, Shift 0x8009 — the kernel's modifier state, never chars) are posted
// through DOOM's *runtime* binding variables, so the wiki defaults (Ctrl =
// fire, Alt = strafe, Shift = run, Space = use, `,`/`.` = strafe left/right)
// work and menu rebinds keep working; Escape (27) posts raw for the menus.
// The gamepad path and the raw path can both post the same binding for one
// physical key (arrows/WASD/Enter/Tab map to a gamepad bit *and* queue as a
// raw key), which is harmless — both carry the same binding value.
//
// Both fns are non-blocking, and a task only sees input while its window is
// focused — the kernel routes keys/mouse to the focused task and sets the
// gamepad bits only then.

extern void D_PostEvent (event_t* ev);

// DOOM's key bindings are runtime variables (g_game.c; m_misc.c's
// M_LoadDefaults sets the base values before the game loop runs).
extern int key_up, key_down, key_left, key_right, key_fire, key_use;
extern int key_strafe, key_speed, key_strafeleft, key_straferight;

// Gamepad button bits — the kernel's canonical stdctl layout (gamepad.rs).
#define GPBTN_A       (1<<0)
#define GPBTN_B       (1<<1)
#define GPBTN_SELECT  (1<<2)
#define GPBTN_START   (1<<3)
#define GPBTN_UP      (1<<4)
#define GPBTN_DOWN    (1<<5)
#define GPBTN_LEFT    (1<<6)
#define GPBTN_RIGHT   (1<<7)

// Per-event mouse-delta clamp.  A focused window's events are content-local
// and continuous, so a normal packet is a few pixels; this only absorbs the
// cursor-teleport spike.
#define MOUSE_DELTA_CLAMP 64

typedef struct { int btn; int* key; } gp_map_t;

// START/SELECT post the menu's own constants (m_menu.c checks KEY_ENTER /
// KEY_ESCAPE directly — there is no runtime variable for them); harmless
// in-game, since nothing binds 13 or 27.  They live in statics so the map
// below can hold their addresses like the runtime bindings.
static int gpe_enter  = KEY_ENTER;   // 13 — menu select
static int gpe_escape = KEY_ESCAPE;  // 27 — menu back

// One gamepad button -> DOOM binding pair.  The d-pad and the face buttons go
// through the runtime variables, so menu rebinds keep working.
static const gp_map_t gp_map[] = {
    { GPBTN_UP,    &key_up   },
    { GPBTN_DOWN,  &key_down },
    { GPBTN_LEFT,  &key_left },
    { GPBTN_RIGHT, &key_right },
    { GPBTN_A,     &key_fire },
    { GPBTN_B,     &key_use  },
    { GPBTN_START, &gpe_enter  },
    { GPBTN_SELECT,&gpe_escape },
};

static int m_have, m_x, m_y;         // last content-local mouse position
static int m_dx, m_dy;               // move delta accumulated since last poll
static int m_btn, m_btn_prev;        // button mask state (bit0 L, bit1 R, bit2 M)

// Last posted down-state per DOOM keycode (256 bits).  The same physical
// press reaches the guest through more than one path — the routed queue, the
// gamepad state, and in WM mode a WM re-push — and posting from each doubled
// (or tripled) every press: menu nav moved 2+ per tap.  Collapsing all key
// sources into one per-key state machine posts exactly one down and one up
// per press regardless of which path delivered it or how the polls straddle
// it; a hold keeps the state down and posts nothing further.
static unsigned char kdown[32];

// Bindings whose current down the gamepad pass itself posted.  The pass may
// only release a down it owns: a queue-only binding (Ctrl = fire has no
// gamepad bit) would otherwise get an up from the level pass every tic while
// held, cancelling the press before any tic sees the attack.
static unsigned char kgp_down[32];

static void post_key(int code, int down) {
    event_t ev;
    if ((unsigned)code >= 256) {          // not a DOOM key: post raw, no state
        ev.type = down ? ev_keydown : ev_keyup;
        ev.data1 = code;
        ev.data2 = 0;  ev.data3 = 0;
        D_PostEvent(&ev);
        return;
    }
    unsigned char m = (unsigned char)(1u << (code & 7));
    unsigned char* slot = &kdown[code >> 3];
    if (((*slot & m) != 0) == down) return;   // no transition: nothing to post
    if (down) *slot |= m;  else *slot &= (unsigned char)~m;
    ev.type = down ? ev_keydown : ev_keyup;
    ev.data1 = code;
    ev.data2 = 0;  ev.data3 = 0;
    D_PostEvent(&ev);
}

void I_PollInput(void) {
    event_t ev;
    int b, i, kind, a, bb, dx, dy;
    long long e;

    // --- routed input (raw keys + mouse) ----------------------------------
    // Every key goes through post_key's shared state machine, so a press
    // arriving on more than one path (queue + gamepad, or a WM re-push plus
    // the router) posts one edge, not two.
    for (;;) {
        e = wasm_input_next();
        if (e == 0) break;           // queue empty (0 is not a valid pack)
        kind = (int)(e >> 32);
        a  = (int)((e >> 16) & 0xFFFF);
        bb = (int)(e & 0xFFFF);
        if (kind == 1) {             // key: a = keycode, b = mods (bit15 = release)
            int rel = bb & 0x8000;   // the kernel queues true release edges
            int bind = 0;
            // The wiki-default bindings the kernel's routing-only codes stand
            // for (Ctrl/Alt/Shift never decode to chars); posted through the
            // runtime variables so menu rebinds keep working.
            switch (a) {
                case 0x8007: bind = key_fire;         break;  // Ctrl  = fire
                case 0x8008: bind = key_strafe;       break;  // Alt   = strafe
                case 0x8009: bind = key_speed;        break;  // Shift = run
                case ' ':    bind = key_use;          break;  // Space = use
                case ',':    bind = key_strafeleft;   break;
                case '.':    bind = key_straferight;  break;
                // The kernel's arrow keycodes are 0x8001-4; DOOM's arrow
                // constants are 0xAC-0xAF (doomdef.h).  gamekeydown[] has 256
                // entries and G_Responder indexes it unchecked, so passing any
                // keycode >= 0x100 through would write out of bounds — map the
                // arrows and swallow Home/End (no DOOM key for them).
                case 0x8001: bind = KEY_UPARROW;    break;
                case 0x8002: bind = KEY_DOWNARROW;  break;
                case 0x8003: bind = KEY_LEFTARROW;  break;
                case 0x8004: bind = KEY_RIGHTARROW; break;
                case 0x8005: case 0x8006: continue;
                default: break;
            }
            int code = bind ? bind : a;
            // A queue release also ends a gamepad-owned down on the same
            // binding, so a held gamepad key re-arms on the next poll.
            if (rel && (unsigned)code < 256)
                kgp_down[code >> 3] &= (unsigned char)~(1 << (code & 7));
            post_key(code, !rel);
        } else if (kind == 2) {      // move: a = x, b = y (content-local)
            if (m_have) {
                dx = a - m_x;
                if (dx >  MOUSE_DELTA_CLAMP) dx =  MOUSE_DELTA_CLAMP;
                if (dx < -MOUSE_DELTA_CLAMP) dx = -MOUSE_DELTA_CLAMP;
                dy = bb - m_y;
                if (dy >  MOUSE_DELTA_CLAMP) dy =  MOUSE_DELTA_CLAMP;
                if (dy < -MOUSE_DELTA_CLAMP) dy = -MOUSE_DELTA_CLAMP;
                m_dx += dx;   m_dy += dy;
            }
            m_x = a;   m_y = bb;   m_have = 1;
        } else if (kind == 3) {      // button: a = mask, b = up/down
            if (bb) m_btn |= a;   else m_btn &= ~a;
        }
    }

    // --- gamepad level pass ------------------------------------------------
    // Sampled once per tic and fed as held-state, not edges: post_key only
    // posts on a transition, so a bit set by the queue is already down (no
    // double), a bit the queue missed still posts, and a hold posts nothing
    // after the first down.  A release is posted only for a down this pass
    // owns (kgp_down), so it can never cancel a queue-only binding like
    // Ctrl = fire that has no gamepad bit.
    b = wasm_gamepad_state();
    for (i = 0; i < (int)(sizeof(gp_map) / sizeof(gp_map[0])); i++) {
        int k = *gp_map[i].key;
        int owned = (kgp_down[k >> 3] >> (k & 7)) & 1;
        if (b & gp_map[i].btn) {
            if (!owned) {
                kgp_down[k >> 3] |= (unsigned char)(1 << (k & 7));
                post_key(k, 1);
            }
        } else if (owned) {
            kgp_down[k >> 3] &= (unsigned char)~(1 << (k & 7));
            post_key(k, 0);
        }
    }

    if (m_dx || m_dy || m_btn != m_btn_prev) {
        ev.type = ev_mouse;
        ev.data1 = m_btn;
        ev.data2 = m_dx;
        ev.data3 = m_dy;
        D_PostEvent(&ev);
        m_dx = 0;   m_dy = 0;   m_btn_prev = m_btn;
    }
}

// ========== Missing I_* function implementations ==========
void I_StartFrame(void) {
    // Called at start of each video frame
    // No-op for WASM
}

void I_ReadScreen(byte* scr) {
    // Copy from our screen buffer to provided buffer
    if (!screen_buffer || !scr) return;
    
    // DOOM buffer is 320x200, our buffer is 640x400 (scaled 2x)
    // We need to downscale or just copy the DOOM-native buffer
    // Actually, screens[0] should already have the DOOM buffer
    extern byte* screens[5];
    byte* doom_buffer = screens[0];
    
    if (doom_buffer && scr) {
        memcpy(scr, doom_buffer, doom_width * doom_height);
    }
}

void I_Init(void) {
    // Initialize platform
    I_InitGraphics();
    I_InitSound();
}

ticcmd_t* I_BaseTiccmd(void) {
    // Return base ticcmd for network play
    // Not implemented for single-player
    static ticcmd_t dummy_cmd;
    return &dummy_cmd;
}

void I_WaitVBL(int count) {
    // Wait for vertical blank
    // Simple sleep
    if (count > 0) {
        wasm_sleep_ms(count * 1000 / 70);  // Approximate
    }
}

// ========== Sound stubs (already partially implemented) ==========
int I_GetSfxLumpNum(sfxinfo_t* sfxinfo) {
    // Return lump number for sound effect
    // Not implemented - no sound
    (void)sfxinfo;
    return 0;
}

int I_StartSound(int id, int vol, int sep, int pitch, int priority) {
    // No sound implementation
    (void)id; (void)vol; (void)sep; (void)pitch; (void)priority;
    return 0;  // Return sound handle
}

int I_SoundIsPlaying(int handle) {
    return 0;
}

void I_StopSound(int handle) {
    // No-op
}

void I_UpdateSoundParams(int handle, int vol, int sep, int pitch) {
    // No-op
    (void)handle; (void)vol; (void)sep; (void)pitch;
}

// ========== Music stubs ==========
int I_RegisterSong(void* data) {
    return 1;  // Return song handle
}

void I_PlaySong(int handle, int looping) {
    (void)handle; (void)looping;
}

void I_PauseSong(int handle) {
    (void)handle;
}

void I_ResumeSong(int handle) {
    (void)handle;
}

void I_StopSong(int handle) {
    (void)handle;
}

void I_UnRegisterSong(int handle) {
    (void)handle;
}

void I_SetMusicVolume(int volume) {
    (void)volume;
}

// ========== Network stubs ==========
// I_InitNetwork is NOT here: it has to publish `doomcom`, and both its type and
// DOOMCOM_ID come from d_net.h — behind the d_player.h/p_mobj.h chain this shim
// does not pull in.  It lives in d_net.c next to the `doomcom` definition.  An
// empty stub here left `doomcom` NULL, so D_CheckNetGame's
// `doomcom->id != DOOMCOM_ID` check read wasm address 0 and the game died with
// "Doomcom buffer invalid!" before drawing a frame.

void I_NetCmd(void) {
    // No network
}

// ========== Tactile (force feedback) ==========
void I_Tactile(int on, int off, int total) {
    // No tactile feedback
    (void)on; (void)off; (void)total;
}

// ========== Low memory allocation ==========
byte* I_AllocLow(int length) {
    // Allocate low memory (not needed for WASM)
    return (byte*)malloc(length);
}

// ========== WI (Intermission) functions ==========
void WI_Start(int wb) {
    // Start intermission
    (void)wb;
}

void WI_Ticker(void) {
    // Intermission ticker
}

void WI_Drawer(void) {
    // Draw intermission
}

// ========== Sound Implementation (Stub) ==========
void I_InitSound(void) {
    // No sound in initial port
}

void I_ShutdownSound(void) {
    // No-op
}

void I_SetChannels(void) {
    // No-op
}

void I_UpdateSound(void) {
    // No-op
}

void I_SubmitSound(void) {
    // No-op - submit sound for playback
}

// ========== File I/O (Overrides stdio) ==========
void* I_OpenFile(const char* name) {
    // Return a token (just the size cast to pointer for simplicity)
    int size = wasm_fs_size(name, strlen(name));
    if (size <= 0) return NULL;
    
    void* buf = malloc(size);
    if (!buf) return NULL;
    
    int bytes = wasm_fs_read(name, strlen(name), buf, size);
    if (bytes != size) {
        free(buf);
        return NULL;
    }
    
    return (void*)(size_t)size;  // Token representing the file
}

void I_CloseFile(void* handle) {
    // No-op - file was already loaded into memory
}

int I_ReadFile(void* handle, void* buffer, int len) {
    // Not used in standard DOOM - WADs are loaded entirely
    return 0;
}

// ========== Memory (Use DOOM's zone) ==========
//
// TWO regions, not one.  DOOM mallocs before Z_Init — the default-WAD path
// strings in d_main.c and D_AddFile's wadfiles[] copies — and those pointers
// are still live afterwards: W_AddFile re-reads `filename` to test its
// extension *after* open() has already malloc'd the WAD.  When the bump
// allocator handed out memory from the same buffer Z_Init later claimed, the
// first Z_Malloc (the 4 MB doom1.wad) was written straight over "doom1.wad",
// so the extension test saw garbage, the WAD was classified as a single lump,
// and the game died in W_GetNumForName("PNAMES").
static byte prezone_buffer[1 * 1024 * 1024];
static byte zone_buffer[23 * 1024 * 1024];

byte* I_ZoneBase(int* size) {
    *size = sizeof(zone_buffer);
    return zone_buffer;
}

// ========== Standard Library Stubs ==========
// Simple bump allocator for early allocations before zone is initialized
static byte* bump_ptr = NULL;
static byte* bump_end = NULL;

void* malloc(size_t size) {
    extern void* Z_Malloc(int size, int tag, void* user);
    // Need to declare mainzone from z_zone.c
    extern struct memzone_s* mainzone;

    // If zone is initialized, use Z_Malloc
    if (mainzone != NULL) {
        return Z_Malloc(size, 1, NULL);
    }

    // Otherwise bump-allocate out of the *pre-zone* region, which Z_Init never
    // touches — see the note above zone_buffer.
    if (bump_ptr == NULL) {
        bump_ptr = prezone_buffer;
        bump_end = prezone_buffer + sizeof(prezone_buffer);
    }
    
    // Align to 8 bytes
    size = (size + 7) & ~7;
    
    if (bump_ptr + size > bump_end) {
        return NULL; // Out of memory
    }
    
    void* ptr = bump_ptr;
    bump_ptr += size;
    return ptr;
}

void free(void* ptr) {
    // DOOM's zone allocator doesn't have individual free
    // This is a no-op for now
}

void* calloc(size_t nmemb, size_t size) {
    void* ptr = malloc(nmemb * size);
    if (ptr) memset(ptr, 0, nmemb * size);
    return ptr;
}

void* realloc(void* ptr, size_t new_size) {
    if (!ptr) return malloc(new_size);
    // Simple implementation - allocate new, copy, free old
    void* new_ptr = malloc(new_size);
    if (new_ptr && ptr) {
        // We don't know old size, assume it's at least new_size
        memcpy(new_ptr, ptr, new_size);
        free(ptr);
    }
    return new_ptr;
}

void exit(int status) {
    wasm_exit(status);
}

int atoi(const char* nptr) {
    int result = 0;
    int sign = 1;
    
    while (*nptr == ' ' || *nptr == '\t') nptr++;
    
    if (*nptr == '-') {
        sign = -1;
        nptr++;
    } else if (*nptr == '+') {
        nptr++;
    }
    
    while (*nptr >= '0' && *nptr <= '9') {
        result = result * 10 + (*nptr - '0');
        nptr++;
    }
    
    return sign * result;
}

// POSIX access function

int isatty(int fd) {
    // Not a terminal
    (void)fd;
    return 0;
}

// ========== Standard library stubs ==========
// d_main.c refuses to boot without $HOME (it builds "$HOME/.doomrc" for the
// config file).  There is no filesystem for that here, so hand back a dummy
// path: every sprintf in this port is a no-op stub, so `basedefault` stays the
// empty string and the config load is a no-op anyway.
static const char fake_home[] = "/";

char* getenv(const char* name) {
    if (name && strcmp(name, "HOME") == 0) {
        return (char*)fake_home;
    }
    return NULL;
}

void setbuf(FILE* stream, char* buf) {
    (void)stream;
    (void)buf;
}

int getchar(void) {
    // Use our read_char
    return wasm_read_char();
}

char* strcat(char* dest, const char* src) {
    char* d = dest;
    while (*d) d++;
    while ((*d++ = *src++));
    return dest;
}

int strcasecmp(const char* s1, const char* s2) {
    while (*s1 && *s2) {
        int c1 = *s1;
        int c2 = *s2;
        if (c1 >= 'A' && c1 <= 'Z') c1 += 32;
        if (c2 >= 'A' && c2 <= 'Z') c2 += 32;
        if (c1 != c2) return c1 - c2;
        s1++;
        s2++;
    }
    return *s1 - *s2;
}

int strncasecmp(const char* s1, const char* s2, size_t n) {
    if (n == 0) return 0;
    while (n-- && *s1 && *s2) {
        int c1 = *s1;
        int c2 = *s2;
        if (c1 >= 'A' && c1 <= 'Z') c1 += 32;
        if (c2 >= 'A' && c2 <= 'Z') c2 += 32;
        if (c1 != c2) return c1 - c2;
        s1++;
        s2++;
    }
    if (n == (size_t)-1) return 0;
    return *s1 - *s2;
}

int strncmp(const char* s1, const char* s2, size_t n) {
    if (n == 0) return 0;
    while (n-- && *s1 && *s2) {
        if (*s1 != *s2) return *(unsigned char*)s1 - *(unsigned char*)s2;
        s1++;
        s2++;
    }
    if (n == (size_t)-1) return 0;
    return *(unsigned char*)s1 - *(unsigned char*)s2;
}

// Copies at most n bytes, padding with NULs to exactly n.  The previous
// version decremented n only when the copied byte was non-zero, so a source
// whose NUL landed inside the first n bytes left n one too high and the pad
// loop wrote a NUL at dest[n] — one byte PAST the caller's buffer.  WAD lump
// names are NUL-padded ("PLAYPAL\0"), so W_AddFile's
// strncpy(lump_p->name, fileinfo->name, 8) spilled that NUL into the next
// field, `handle`, zeroing every short-named lump's file descriptor and
// killing the game in W_ReadLump with "only read -1 of N".
char* strncpy(char* dest, const char* src, size_t n) {
    size_t i = 0;
    for (; i < n && src[i]; i++) {
        dest[i] = src[i];
    }
    for (; i < n; i++) {
        dest[i] = 0;
    }
    return dest;
}

int abs(int j) {
    return j < 0 ? -j : j;
}

// ========== File descriptor tracking for open files ==========
#define MAX_OPEN_FILES 16

typedef struct {
    int used;
    char* data;
    size_t size;
    size_t position;
} open_file_t;

static open_file_t open_files[MAX_OPEN_FILES];

static int allocate_fd(void) {
    int i;
    for (i = 0; i < MAX_OPEN_FILES; i++) {
        if (!open_files[i].used) {
            open_files[i].used = 1;
            return i + 3;  // Skip stdin/stdout/stderr
        }
    }
    return -1;
}

static open_file_t* get_file(int fd) {
    int idx = fd - 3;
    if (idx < 0 || idx >= MAX_OPEN_FILES || !open_files[idx].used) {
        return NULL;
    }
    return &open_files[idx];
}

// ========== POSIX functions ==========
//
// Three fixed int parameters, NOT `int oflag, ...`.  A variadic definition got
// clang to emit a 3-parameter wasm type while w_wad.c's two-argument calls
// inferred a 2-parameter one, so clang routed them to a `signature_mismatch:open`
// stub whose entire body is a bare `unreachable` — the first W_AddFile trapped
// with "error: unreachable executed" and DOOM never drew a frame.  With a fixed
// signature every call site infers the same type as this definition (w_wad.c
// passes a 0 mode; m_misc.c / m_menu.c already pass 0666).  `mode` is unused:
// this open is read-only and ignores O_CREAT.
int open(const char* path, int oflag, int mode) {
    (void)mode;
    // Only support O_RDONLY for WAD loading
    if ((oflag & O_ACCMODE) != O_RDONLY) {
        return -1;
    }

    // Check file size.  Note D_DoomMain probes a list of candidate IWAD names
    // and most do not exist on this read-only disk, so a missing file is the
    // *normal* outcome here — deliberately silent (DOOM's own printf is a
    // no-op stub, so anything written here lands on the kernel console and
    // ends up in the framebuffer).
    int size = wasm_fs_size(path, strlen(path));
    if (size <= 0) {
        return -1;
    }
    
    // Allocate file descriptor
    int fd = allocate_fd();
    if (fd < 0) {
        return -1;
    }
    
    open_file_t* file = get_file(fd);
    if (!file) {
        return -1;
    }
    
    // Allocate buffer and read file
    file->data = malloc(size);
    if (!file->data) {
        open_files[fd-3].used = 0;
        return -1;
    }
    
    int bytes = wasm_fs_read(path, strlen(path), file->data, size);
    if (bytes != size) {
        free(file->data);
        open_files[fd-3].used = 0;
        return -1;
    }
    
    file->size = size;
    file->position = 0;
    return fd;
}

int close(int fd) {
    open_file_t* file = get_file(fd);
    if (!file) {
        return -1;
    }
    
    if (file->data) {
        free(file->data);
    }
    
    int idx = fd - 3;
    open_files[idx].used = 0;
    open_files[idx].data = NULL;
    open_files[idx].size = 0;
    open_files[idx].position = 0;
    
    return 0;
}

int read(int fd, void* buf, size_t count) {
    open_file_t* file = get_file(fd);
    if (!file || !file->data || !buf) {
        return -1;
    }
    
    // Calculate available bytes
    size_t available = file->size - file->position;
    if (available == 0) {
        return 0;  // EOF
    }
    
    if (count > available) {
        count = available;
    }
    
    // Copy data
    memcpy(buf, file->data + file->position, count);
    file->position += count;
    
    return count;
}

int write(int fd, const void* buf, size_t count) {
    (void)fd;
    (void)buf;
    (void)count;
    return -1;  // Read-only
}

long lseek(int fd, long offset, int whence) {
    open_file_t* file = get_file(fd);
    if (!file) {
        return -1;
    }
    
    size_t new_pos;
    switch (whence) {
        case SEEK_SET:
            new_pos = offset;
            break;
        case SEEK_CUR:
            new_pos = file->position + offset;
            break;
        case SEEK_END:
            new_pos = file->size + offset;
            break;
        default:
            return -1;
    }
    
    if (new_pos > file->size) {
        new_pos = file->size;
    }
    
    file->position = new_pos;
    return new_pos;
}

// POSIX access().  This used to `return 0` unconditionally — i.e. "every file
// exists" — which broke DOOM's WAD auto-detect.  D_DoomMain probes a chain of
// candidate WADs with `if (!access(wad, R_OK))` and sets `gamemode` from the
// *first* one that answers; with a stub that always says yes, the very first
// probe (`./doom2f.wad`) matched, so DOOM ran with `gamemode = commercial` and
// never loaded doom1.wad as the shareware set it is.  P_InitSwitchList picks
// its switch table by episode derived from gamemode, so it then asked for the
// episode-2/3 switch textures (SW1BLUE, SW1HOT, …) that the shareware TEXTURE1
// does not define, and died:
//
//     ERROR: R_TextureNumForName: SW1BLUE not found
//
// Now the same existence test open() uses.  `mode` is ignored: R_OK/W_OK/X_OK
// are indistinguishable on this read-only FAT disk, and every caller only ever
// passes R_OK or 0.
int access(const char* pathname, int mode) {
    (void)mode;
    if (!pathname) {
        return -1;
    }
    return wasm_fs_size(pathname, strlen(pathname)) > 0 ? 0 : -1;
}