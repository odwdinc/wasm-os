# mcp-qemu

An MCP server that exposes QEMU + GDB as tools for Claude Code, for kernel
and JIT debugging.  It runs a single persistent `gdb -i=mi2` session against
QEMU's gdbstub (`tcp::1234`), so breakpoints survive between tool calls —
QEMU's gdbstub deletes all breakpoints when a GDB client disconnects.

## Requirements

- Node.js (`npm install` in this directory)
- `qemu-system-x86_64` with KVM (`qemu_start` launches QEMU with
  `accel=kvm`)
- `gdb` and `readelf`

## Usage

Register the server with Claude Code as a stdio MCP server (command:
`node <repo>/tools/mcp-qemu/server.js`), then call `qemu_start` before any
other tool.  `qemu_start` refuses to run if something already listens on the
GDB port — there is no attach mode; it always launches its own QEMU.  For
manual GDB sessions use `tools/run-qemu.sh gdb` instead.

The launched QEMU is headless (`-display none`, serial, HMP monitor, and QMP on
unix sockets under `target/x86_64-unknown-none/debug/`), uses the debug
`kernel-bios.img`, and attaches `disk.img` (repo root) as virtio-blk when
present.  It picks `accel=kvm` when `/dev/kvm` exists, else falls back to TCG,
passes **`-cpu host`** (KVM) / **`-cpu max`** (TCG) so the guest's CPUID
matches what the CPU can actually execute — QEMU's default `qemu64` model
under-reports SSE4.1 even under KVM, which broke the JIT's CPUID gate — and
gives the guest **1 GiB** (the 8-slot task pool puts BSS at ~319 MiB; 512 MiB
no longer fits).

Setting `MCP_QEMU_AUDIO_WAV=<file>` gives QEMU an SB16 with that WAV backend,
so guest audio is captured for `audio_analysis` (E3 epic).

The QMP channel (connected at `qemu_start`) powers the input-injection tools:
`mouse_move`, `mouse_button`, `key_send` route through QEMU's
`input-send-event`, so the guest sees real i8042/PS-2 device events — useful
for exercising the WM mouse/keyboard path headlessly (no physical mouse or
typist required).  `qmp_cmd` is an escape hatch to any other QMP command.

## Kernel relocation

The bootloader loads the kernel at runtime base `0x8000000000`.  GDB's
symtab is loaded with `add-symbol-file` at the relocated base so symbols,
breakpoints, and backtraces resolve.  The base is auto-detected from `$rip`
once the guest boots; override with `KERNEL_RELOC` or the `reloc` tool.

## Environment variables

| Variable | Default | Purpose |
|---|---|---|
| `QEMU_BIN` | `qemu-system-x86_64` | QEMU binary |
| `GDB_BIN` | `gdb` | GDB binary |
| `QEMU_GDB_PORT` | `1234` | gdbstub port |
| `KERNEL_ELF` | `target/x86_64-unknown-none/debug/kernel` | ELF for symbols |
| `BOOT_IMG` | `target/x86_64-unknown-none/debug/kernel-bios.img` | boot image |
| `FS_IMG` | `disk.img` | FAT disk (attached if it exists) |
| `GDB_TIMEOUT_MS` | `15000` | per-command GDB timeout |
| `KERNEL_RELOC` | `0x8000000000` | kernel runtime base |
| `MCP_QEMU_TRACE` | unset | set to trace GDB/monitor traffic |
| `MCP_QEMU_AUDIO_WAV` | unset | WAV path for SB16 audio capture (`audio_analysis`) |

## Tools

| Tool | Description |
|---|---|
| `qemu_start` | Boot the kernel in QEMU and attach the persistent GDB/MI session; `halt=true` stays halted at reset |
| `qemu_stop` | Kill QEMU, close the GDB session and serial socket |
| `qemu_status` | Session state: pids, running vs halted, last stop, breakpoint count, relocation base |
| `serial_send` | Send text to the kernel serial console (`send_enter` appends `\r`); returns output captured after sending |
| `serial_read` | Serial output captured since the last read (`clear=true` discards without returning) |
| `mouse_move` | Relative PS/2 pointer move via QMP (`dx`, `dy`, optional `repeat` = N moves 60 ms apart); screen-space deltas — the guest driver applies the wire axis convention |
| `mouse_button` | PS/2 mouse button press/release via QMP (`button`: `left\|middle\|right\|side\|extra\|wheel-up\|wheel-down`, `down`: bool) |
| `key_send` | PS/2 key event via QMP (`key` qcode name or `keycode` evdev number); default is a tap (press+release) so a key is never left latched — pass an explicit boolean `down` for a single hold/release edge (modifier keys) |
| `qmp_cmd` | Run any QMP command in the persistent session (`quit` is blocked — use `qemu_stop`) |
| `gdb_cmd` | Run plain GDB console commands in the persistent session; state persists |
| `set_breakpoint` | Breakpoint by symbol, `file:line`, or hex address; persists across calls |
| `delete_breakpoint` | Delete a breakpoint by its GDB number |
| `continue_` | Resume the guest; `wait_ms > 0` blocks until a stop (default 5000 ms) |
| `step_instruction` | Single-step (interrupts first if running); returns `rip` and next instructions |
| `next_instruction` | Step over (default 1 instruction) |
| `finish` | Run until the current function returns; shows return value and caller frame |
| `read_registers` | Read GPRs / `rip` / `rsp` / `rflags` |
| `read_memory` | Examine memory: hex, `$rip`, or symbol (bare <4 GiB addresses shifted by the reloc base); units `b/h/w/g`, formats `x/i/...` |
| `write_memory` | Write raw bytes (hex string) to guest memory |
| `disassemble` | Whole function at a symbol, or `count` instructions (default 16) at an address |
| `backtrace` | Backtrace of the halted guest (default depth 12); interrupts if running |
| `jit_table` | Dump the kernel JIT function table (`crate::jit::JIT_FN_TABLE`): per-slot code pointer + length |
| `jit_stats` | Read kernel JIT counters (compiles, rejects, OOB, indirect-call, memory stats) |
| `set_variable` | Evaluate a GDB statement, e.g. `set $rax = 0` |
| `print_symbol` | Print a GDB expression / symbol value |
| `reloc` | Show or set the kernel relocation base; setting it reloads the symtab |
| `screenshot` | Capture the VGA framebuffer as PNG via the HMP monitor (`screendump`); works running or halted |
| `audio_analysis` | Analyze a captured WAV (the `MCP_QEMU_AUDIO_WAV` file, or `path=`): format, peak/RMS/DC offset, per-50 ms silence map, dominant pitch via a Goertzel scan |
| `hmp` | Run a QEMU HMP monitor command over the monitor socket — GDB-independent escape hatch (`x/16x`, `info registers`, `stop`/`cont`); halt first for a stable memory read |
| `guest_reset` | Reboot the guest in place via QMP `system_reset`, keeping the MCP session alive |
| `serial_grep` | Regex-filter the pending serial buffer and return matching lines (read-only) |
| `serial_wait` | Block until a regex appears in the pending serial buffer (default 10 s timeout), returning the line with context |