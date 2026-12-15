# E9 work log — folders, desktop registration, terminal

Plan: [`E9_Folders_Desktop_Terminal_Agile_plan.md`](E9_Folders_Desktop_Terminal_Agile_plan.md).

## Sprint 1 — kernel: folders all the way down

The fatfs crate's `Dir::open_dir`/`open_file` traverse `/`-separated paths
themselves, so nested folders already worked at the FAT layer (shell `cd`/`ls`/
`cat` reach subdirectories).  The gap was the **boot loader**:
`load_fat_files_to_table` walked the root only (`fat_list`), so subdirectory
files never entered `FILE_TABLE` — and `find_file` (behind `fs_read`, `fs_size`,
`task_spawn`, shell `run`) is exact-match against that table.

- `kernel/src/fs/fat.rs`: **`fat_walk_all(cb(path, size, is_dir))`** — one-lock
  depth-first walk of the whole volume, path-qualified names, arbitrary depth
  (children collected per level so no directory iterator is alive across the
  recursive call).  `fat_list`/`do_list` (root-only, now dead) deleted.
- `kernel/src/fs/mod.rs`: the boot loader walks with `fat_walk_all`, registers
  files under their path-qualified names (`"apps/hello.wasm"`), reads via
  `fat_read_path`.  Directories are not table entries — a name's prefix is how
  callers see folders (the `fs_list` is_dir bit stays 0, documented).
- **No host-ABI change**: `fs_read`/`fs_size`/`task_spawn`/shell `run` reach
  any depth through `find_file` untouched.
- `tools/pack-fs.sh`: `DEST=SRC` arguments pack SRC at a disk-relative path
  (`mmd` per component, then `mcopy ::dest/rel`).
- `tools/build-image.sh`: packs `apps/hello.wasm` + `apps/fib.wasm` (copies of
  the root fixtures — root names stay put; shell paths, docs and tests all
  reference them) as the folder demonstration.
- Fixture: `userland/test/dirprobe.wat` — fs_list contains the path-qualified
  entry, fs_read from the subdir returns its bytes, a missing path reads -1,
  `task_spawn("apps/fib")` succeeds.  `DIRPROBE PASS` / `DIRPROBE FAIL`.

Two `pack-fs.sh` bugs found by live boot, both fixed before commit:

1. The first draft kept `dest="$f"` for bare arguments — but source paths
   contain `/`, so every root file was `mmd`'d into a `userland/...` (and, for
   the absolute `data/` paths, `home/ap/...`) tree **on the disk**.  Bare
   arguments must use their basename into the root, as before.
2. The fix's first version set `name="$dest"` for the `DEST=SRC` branch, so
   mcopy targeted `::apps/apps/hello.wasm` — mcopy failed, `set -e` aborted the
   pack **after** the root files (apps entries are last), leaving a root-full /
   apps-empty image with no summary line.  `name` is now `basename(dest)`.
   Lesson: the build was piped through `grep | head`, which swallowed the
   non-zero exit — re-run builds with `pipefail` or check `$?` directly.

Verified (MCP QEMU, KVM): boot loads **49** files (47 root + 2 path-qualified);
`cd apps` / `ls` lists them; `run apps/hello.wasm` → "Hello from WASM!";
`task-run dirprobe.wasm` → **DIRPROBE PASS** (fs_list n=49, fs_read hello=90,
missing=-1, spawn h=1); `task-run de_probe.wasm` → **DE_PROBE PASS** unregressed
(fs_list=49 ≥ 5, wasm_apps=44); `run fib.wasm 20` → 6765.

**Test-harness note:** `task-run de_probe.wasm` and a synchronous `run …`
batched together make de_probe FAIL its console-capture check — the shell's
foreground `run` competes with the task scheduler and hello's output misses the
capture window.  Run de_probe alone (it passes).
## Sprint 2 — the terminal app (`userland/term`)

`term.wat` — a console task on the `kbdtest` model (same `input_next` poll,
same event packing): banner + `> ` prompt, line buffer (cap 250), printable
32–126 append+echo, backspace (keycode 8) delete + `\b \b` echo, Enter (13)
executes.  Three commands:

- `help` — the command list.
- `ls` — `fs_list`, one path-qualified name per line (E9 folders show as
  `apps/` prefixes).
- `run <app>` — `task_spawn(name, no args, no capture)`; prints the pool
  handle or `run: failed`.  The spawned task runs, but the WM does not open
  windows for task-spawned tasks (the known E4 gap), so its output goes to
  serial.

Command match is exact (length + bytes) via a `$eq` helper; `run` takes the
rest of the line minus leading spaces.  Mouse events (kind 2/3) are ignored —
a terminal has no pointer.

Verified: 7/7 functions JIT-compiled, banner + prompt render, idle loop stable
under `task-run`, Ctrl+C kills (`[task 0] killed (Ctrl-C)`).  Full interactive
verification (typed input through the WM window) lands with Sprint 3, which
gives it the icon and the Apple-menu entry.

**Ctrl+C injection note:** the MCP rig kills a foreground task with **left**
Ctrl (evdev 29) held + `c` (46) tapped — **right** Ctrl (evdev 97) leaks the
`c` to the shell as plain text on the current kernel (the E0-prefixed scancode
never reaches `keyboard::feed` as the bare `0x1D` that sets the CTRL flag).
The saved memory note claiming 97 works is stale; corrected.

## Sprint 3 — icon registration + the Apple-menu Terminal entry

**The desktop manifest is `desktop.list` on the FAT root.**  One app basename
per line (`#` comments, blank lines skipped); an app shows a desktop icon only
if it is listed **and** `<name>.wasm` exists on disk (the WM validates each
listed name against the `fs_list` records, so a listed-but-missing app is
skipped, not fatal).  No manifest → no app icons; the task-manager system icon
is always present.  This is the "registration" mechanism: icons must exist
before an app runs, so registration lives on disk, not in app code.  Packed to
the root by `tools/build-image.sh` (`EXTRA_FS_FILES`).

**Pure parser, host-tested.**  `wm_core::parse_manifest(buf, out) -> usize`
(`userland/wm/src/core.rs`, `MANIFEST_MAX = 16`) trims trailing `\r`/spaces and
leading spaces, skips empty and `#` lines; `lib.rs::discover_icons` reads the
file with `fs_read` into a 512 B buffer, parses, and for each name builds
`base + ".wasm"` (≤ 32 B) and scans the `fs_list` records for a
NUL-terminated match before `add_icon`.  Host test:
`manifest_parse_skips_comments_blanks_and_crlf`.

**Apple ▸ Terminal reuses the icon-spawn channel.**  New
`MenuAction::Terminal` at Apple-menu row 3; `fire()` looks up the `term` icon
index and sets `pending_spawn` — the same channel an icon click uses, so the
spawn/complete cascade (capture, window, bind, focus) is shared code, not a
copy.  With no `term` icon on the desktop it raises the error alert instead of
silently doing nothing.  Host test:
`apple_menu_terminal_uses_the_icon_channel` (with icon → `take_spawn()`
Some(0); without → None + `AlertKind::Error`).  Apple-menu row tests updated
for six items (About, Task Manager, System Settings, Terminal, Shut Down,
Restart).

**term release-edge fix (found live).**  The kernel queues key *release*
edges to the focused task (E2, so held bindings see them) with `KEY_RELEASE`
(0x8000) in the modifiers word; `term` decoded only kind/a and echoed **both**
edges, so every typed character doubled (`hheellff` for `help`+Enter).  The
kind-1 handler now also requires bit 15 of `b` clear.  Verified live: `help`
echoes once and the command list renders.

Verified: host suite `wm_core` 108/108; `SELFTEST PASS` + `DE_SELFTEST PASS`
at 111/111 functions; live under KVM — desktop shows exactly term/nes/gb/doom/
taskmgr, term-icon click spawns a working terminal window, typed `help` echoes
once, Apple ▸ Terminal spawns a second term window raised and focused.

## Sprint 4 — Files-window folder navigation + the name-keyed spawn channel

**The file manager browses.**  `FilesView` gained `cwd` (empty = FAT root) and
a pure `fill(&[FileRec])`: a record whose name starts with the cwd contributes
the rest as a row; the first `/` component of the rest becomes a deduped **dir
row**; a non-empty cwd gets a leading `..` row.  Row names stay relative, so the
renderer needed no change and the cwd is the only state that moves.  Two passes,
**dirs first**: the row list caps at 24 and a dir discovered after a dozen root
files would sit below the fold with no scroll to reach it (found live — the
first build listed root files only, `apps` below the cap).

**Row clicks navigate; app rows spawn by name.**  `..` → `go_up`, a dir row →
`set_cwd` + the `files_refresh` intent, an app row → the new **name-keyed spawn
intent** (`pending_spawn_name`, `take_spawn_name`, `complete_spawn_name`).  The
icon-index channel can't name a path-qualified row anymore — icons are
manifest-limited since Sprint 3 — so this closes the hole Sprint 3 opened for
the Files window (a row for an unregistered app would have found no icon and
done nothing).  `lib.rs` checks the name intent before the icon one; both funnel
into the same `finish_spawn` window cascade.  `join_path`/`parent_path` are pure
helpers; the borrow checker's two traps (a `cwd` slice alive across row
assignments; a borrowed slice passed into `set_cwd`) are why `fill` copies the
cwd locally and `go_up` exists.

Verified: host suite `wm_core` **110/110** (three new tests: dir derivation +
dedupe, cwd filtering + `..` row, click navigation + path-qualified spawn name);
WM compiles **124/124**; live under KVM — Files ▸ root view shows `apps` first,
clicking it lists `..`/hello/fib, `..` returns, an app-row click spawns the task
and opens its bound console window with the exit banner.
