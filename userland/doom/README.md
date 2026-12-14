# doom — DOOM port

id Software's shareware DOOM source (`doom-src/`) compiled to WebAssembly and
run as a userland task.  **562/562 functions JIT-compiled, zero rejects**;
attract mode cycles `TITLEPIC → HELP2 → CREDIT` at 640×400 on the framebuffer,
and it is **playable** (keyboard + mouse via the gamepad host API, E2 epic).

## Build

```
cd userland/doom && cargo build --release
```

`build.rs` compiles the C sources with `cc` at **-O2 — required for
correctness, not just size**: at `-O0` clang gives every SSA value its own
stack slot (DOOM's functions declare up to 1089 locals vs the kernel JIT's
`MAX_LOCALS = 128`, and 212 of 617 functions were rejected), and keeps one
private copy of every static-inline stdlib stub per translation unit (function
count past `MAX_FUNCS`).  `-O2` inlines those away and register-allocates the
locals, which is what keeps the module compiling clean (zero rejects at the
current 562 functions).

`stub-headers/` provides the platform shims (`alloca.h`, `math.h`, …) and
`doom-src/i_wasm.c` is the platform shim itself: input via the gamepad API +
`input_next`, framebuffer via `env.fb_blit`, files via `env.fs_*`, and window
declaration via `win_present`/`win_open` (E4 Sprint 4) from `I_InitGraphics`, so
the WM composites DOOM inside a window with no `GUI_APPS` entry on the WM's side.

## Run

```
task-run doom.wasm keyboard   # focused-keyboard mode (playable)
# or launch from the WM desktop (icon click) — keyboard routed to the window
```

The WAD: DOOM needs `data/doom.wad` on the FAT disk (shareware; **untracked in
git** — a fresh clone must supply one before `tools/pack-fs.sh`).  The engine
also probes `doom1.wad`/`doom2.wad` names.  Note the WADs' demo lumps are v109
vs the engine's `VERSION = 110`, so `G_DoPlayDemo` skips every demo (authentic
vanilla behaviour).

## Known issues

- **Intermittent in-level freeze under a WM window** (2026-12-14, not
  root-caused): on one clean boot DOOM played in-window for ~2 min; on another
  the identical sequence froze at the first in-level frame — doom stops
  blitting while the WM keeps compositing the stale surface.  `task-run` mode
  works.  Repro and analysis: [`AGENTS.md`](../../AGENTS.md) § DOOM input
  (Sprint 2 "Outstanding").
- The ~1.8 MiB JIT image spills past a per-slot code region into the shared
  JIT tail; `jit_tail_reclaim` hands the tail's top block back on task death
  when the dying slot allocated it last (a spill buried under a still-live
  slot's block stays lost — partial reclaim).