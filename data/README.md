# data/

Files placed here are packed into the FAT disk image (`disk.img`) by
`tools/pack-fs.sh` (via `tools/build-image.sh`), alongside the `.wasm` modules
under `userland/`.  The kernel mounts the volume at boot and registers every
file in its in-memory file table.

## Contents

| File | Description |
|---|---|
| `doom.wad` | **Untracked** — the shareware WAD DOOM needs at runtime (`data/doom.wad`, registered v1.9).  A fresh clone must supply one before `tools/pack-fs.sh`, or `doom.wasm` has nothing to load.  The engine's `VERSION = 110` also rejects the WADs' v109 demo lumps, so demo playback skips them (authentic vanilla behaviour). |
| `game.nes` | NES ROM (Super Mario Bros. 3) for `nes.wasm` |
| `game.gb` | Game Boy ROM (Pokémon Red) for `gb.wasm` |
| `T.wat` | Hello-world WAT sample for the in-OS assembler (`asm T.wat`) |

## Notes

- Only files in this directory are packed; nothing here is required for the
  kernel or userland modules to build or boot — the emulators just have
  nothing to run without their ROMs, and DOOM without its WAD.
- ROMs and WADs are large binaries; keep them out of git (`doom.wad` is
  gitignored — check before adding new ones).