# E9 plan — folders, desktop registration, terminal

User request (2026-12-14): full folder support (wasm apps callable from any
directory), desktop-icon cleanup (only registered apps show icons), a new
terminal-like app with a desktop icon + Apple-menu entry, and gb/nes/doom
registered to show icons.

## What the code already gives us

- The **fatfs crate traverses `/`-separated paths natively** (`Dir::open_dir`
  / `open_file` split and recurse), so nested folders work at the FAT layer
  today — `fat_list_path("a/b")`, `fat_read_path("a/b/c")`, shell `cd`/`ls`/
  `cat` all already reach subdirectories.
- The gap is the **boot loader**: `load_fat_files_to_table` walks the FAT root
  only (`fat_list`), so subdirectory files never enter the in-memory
  `FILE_TABLE` — and `find_file` (the lookup behind `fs_read`, `fs_size`,
  `task_spawn`, shell `run`) is exact-match against that table.
- `fs_list` reports the table flat with `is_dir` always 0. With path-qualified
  names in the table, **no host-ABI change is needed**: apps get
  `fs_read("apps/hello.wasm")`, `task_spawn("apps/fib")`, and the WM can
  derive directories from name prefixes.

## Sprint 1 — kernel: folders all the way down

- `fat.rs`: `fat_walk_all(cb(path, size, is_dir))` — one-lock depth-first walk
  of the whole volume, path-qualified names, arbitrary depth.
- `mod.rs`: boot loader walks recursively (`fat_walk_all`), registers files
  under their path-qualified names, reads via `fat_read_path`.
- `tools/pack-fs.sh`: accept `dest/rel` arguments — `mmd` the directory in the
  image and `mcopy` to `::dest/rel`.
- `tools/build-image.sh`: pack `apps/hello.wasm` + `apps/fib.wasm` (copies of
  the root fixtures) as the folder-support demonstration.
- Fixture: `userland/test/dirprobe.wat` — fs_list contains the path-qualified
  entry, fs_read from the subdir works, a missing path reads -1,
  `task_spawn("apps/fib")` succeeds. `DIRPROBE PASS`.
- Verify: build, MCP QEMU boot, shell `ls` / `cd apps` / `ls` / `cd ..`,
  `run apps/hello.wasm`, `task-run dirprobe.wasm`, de_probe unregressed.

## Sprint 2 — the terminal app (`userland/term`)

WAT app modelled on `kbdtest.wat` (same `input_next` loop): banner, prompt,
line editing (printable 32–126, backspace = keycode 8, Enter = 13), and three
commands:

- `help` — list the commands.
- `ls` — `fs_list`, one name per line (path-qualified: folders show as
  prefixes — the folder-support proof).
- `run <name>` — `task_spawn(name, flags=0)`, prints the handle or the error.

The WM spawns icon-clicked apps with console capture on and focuses them, so a
terminal window with typed-input routing comes free (the DE Sprint-2 path
`kbdtest` already proves). Runs until its window closes (kill).

## Sprint 3 — icon registration (`desktop.list`) + Apple-menu Terminal

"Flags/registers with the desktop" = a **manifest file** `desktop.list` in the
FAT root, one app basename per line (`#` comments allowed). Icons must exist
before an app runs, so registration is disk-side; the manifest is the
registration mechanism.

- `desktop.list` (repo root, packed by build-image.sh): `term`, `nes`, `gb`,
  `doom` — the user's list. Apps not listed get **no icon** (they still run
  from the shell, Files window, and `task_spawn`).
- WM `discover_icons`: `fs_read("desktop.list")` → parse → add an icon per
  name whose `<name>.wasm` exists in `fs_list` (a listed-but-missing app is
  skipped, not fatal). No manifest → no app icons; the task-manager system
  icon remains.
- Apple menu gains **Terminal** (row 3, before Shut Down): fires the existing
  icon-spawn intent channel for `term` (icon present → `pending_spawn`;
  absent → error alert). Row-indexed tests move with it (the Sprint-1 lesson).
- Verify: desktop shows exactly 4 app icons + taskmgr; Apple ▸ Terminal
  launches term into a console window; golden selftests pass.

## Sprint 4 — Files-window navigation + named spawn channel

`fs_list` now returns path-qualified names, so the Files window (E6 6.3) can
navigate without any ABI change:

- `FilesView` gains `cwd`; a pure `build_file_rows(records, cwd)` in `core.rs`
  derives the visible rows: a `..` row (when not root), derived **directory**
  rows (first path component after cwd, first-appearance order), then direct
  file rows. `FileRow` gains `is_dir`.
- Press: a directory row descends (cwd set, `files_refresh`, window title
  follows); an app row launches **by name** — a new `pending_spawn_name`
  intent (the icon channel can't carry unregistered/path names); a data row
  stays inert.
- `lib.rs`: `sync_files` feeds `build_file_rows`; the named intent executes
  `task_spawn(name)` and opens a bound window titled with the full name
  (`complete_spawn`'s body refactored so icon and named paths share it).
- Verify: host tests (derivation, `..`, descend, named intent, title);
  selftest Files block; live: Files → `apps` → hello launches → `..` back.

## Success criteria

1. `run apps/hello.wasm` and `task_spawn("apps/fib")` work from any depth;
   `dirprobe` passes.
2. The desktop shows only manifest-registered apps (+ taskmgr); the golden
   selftests and `qemu_test_de` pass unchanged.
3. Apple ▸ Terminal and the term desktop icon both open a working terminal
   window (type, `help`, `ls` shows folders, `run` spawns).
4. Files window descends into `apps`, launches a row by path, and returns via
   `..`.

## Deliberately out

- Writing files into subdirectories (`fs_write`/`save` persist by bare name —
  path-qualified writes are a root-name literal; noted, not fixed).
- A path argument on `fs_list` (prefix filtering over the flat list replaces
  it; the table is ≤ 64 entries).
- Moving existing root apps into folders (shell paths, docs and tests all
  reference root names; the `apps/` fixture proves the capability instead).