#!/usr/bin/env node
// MCP server: QEMU/GDB debugging bridge for the wasm-os kernel.
//
// Architecture: ONE persistent `gdb -i=mi2` session connected to QEMU's
// gdbstub (tcp::1234).  QEMU's gdbstub DELETES all breakpoints when a GDB
// client disconnects, so the old batch-per-call design could never keep
// breakpoints alive across tool calls.  With a persistent MI session:
//   - breakpoints survive between MCP tool calls
//   - the guest keeps running while we set breakpoints (QEMU supports it)
//   - inspection tools auto-interrupt the guest when it's running
//
// Relocation: the bootloader loads the kernel at runtime base 0x8000000000
// (verified: rip=0x80000bcc5d, bytes at 0x800007d0e4 match the ELF).  GDB's
// symtab is loaded with `add-symbol-file` at the relocated base so symbols,
// breakpoints and backtraces resolve to real runtime addresses.  The offset
// is auto-detected from $rip once the guest boots (override with the
// KERNEL_RELOC env var or the `reloc` tool).

const { Server } = require('@modelcontextprotocol/sdk/server/index.js');
const { StdioServerTransport } = require('@modelcontextprotocol/sdk/server/stdio.js');
const {
  CallToolRequestSchema,
  ListToolsRequestSchema,
} = require('@modelcontextprotocol/sdk/types.js');

const { spawn, execSync, execFileSync } = require('child_process');
const net = require('net');
const path = require('path');
const fs = require('fs');

// ── Config ─────────────────────────────────────────────────────────────────────

const ROOT = path.resolve(__dirname, '../..');
const QEMU_BIN = process.env.QEMU_BIN || 'qemu-system-x86_64';
const GDB_BIN = process.env.GDB_BIN || 'gdb';
const GDB_PORT = Number(process.env.QEMU_GDB_PORT || 1234);
const KERNEL_ELF = process.env.KERNEL_ELF ||
  path.join(ROOT, 'target/x86_64-unknown-none/debug/kernel');
const BOOT_IMG = process.env.BOOT_IMG ||
  path.join(ROOT, 'target/x86_64-unknown-none/debug/kernel-bios.img');
const FS_IMG = process.env.FS_IMG || path.join(ROOT, 'disk.img');
const SERIAL_LOG = path.join(ROOT, 'target/x86_64-unknown-none/debug/serial.log');
const SERIAL_SOCK = path.join(ROOT, 'target/x86_64-unknown-none/debug/serial.sock');
const MON_SOCK = path.join(ROOT, 'target/x86_64-unknown-none/debug/monitor.sock');
const QMP_SOCK = path.join(ROOT, 'target/x86_64-unknown-none/debug/qmp.sock');
const GDB_TIMEOUT_MS = Number(process.env.GDB_TIMEOUT_MS || 15000);

// Audio capture (E3 epic).  When MCP_QEMU_AUDIO_WAV is set, QEMU gets an SB16
// sound device backed by the `wav` audio driver, which writes the played PCM to
// that file — no audio socket needed, so it stays inside the sandbox (PipeWire /
// pulse sockets are blocked, but a file is not).  The guest drives the device;
// the test asserts the captured WAV's frequency/pitch.  Unset = no audio device
// (the default rig is unchanged).
const AUDIO_WAV = process.env.MCP_QEMU_AUDIO_WAV || '';

// Opt-in stderr tracing (MCP_QEMU_TRACE=1) for debugging the QEMU/gdb plumbing.
const TRACE = !!process.env.MCP_QEMU_TRACE;
const trace = (...a) => { if (TRACE) { try { process.stderr.write(`[mcp-qemu ${new Date().toISOString()}] ${a.map(String).join(' ')}\n`); } catch {} } };

// ── State ──────────────────────────────────────────────────────────────────────

let qemuProc = null;
let qemuStartedAt = null;
let serialClient = null;
let serialLogBuf = '';
let monitorClient = null;
let monitorBuf = '';

// QMP session (input injection: mouse_move / mouse_button / key_send)
let qmpClient = null;
let qmpBuf = '';
let qmpGreeted = false;
const qmpPending = [];          // FIFO of {resolve, timer} — QMP answers in order

// Persistent GDB/MI session
let gdbProc = null;
let miSeq = 0;
let miBuf = '';
let miLastStarted = null;
const miPending = new Map();   // seq -> {lines, timer, resolve}
let stopWaiters = [];
let lastStop = null;           // last *stopped record
let targetConnected = false;
let targetRunning = false;

// Runtime relocation of the kernel image.
let KRELOC = BigInt(process.env.KERNEL_RELOC || '0x8000000000');
let relocDetected = false;
let elfSections = null;        // parsed from readelf

// ── GDB/MI plumbing ────────────────────────────────────────────────────────────

function miUnquote(s) {
  try { return JSON.parse(s); } catch { return s; }
}

function miAttach(proc) {
  proc.stdout.on('data', (d) => {
    miBuf += d.toString('utf8');
    let idx;
    while ((idx = miBuf.indexOf('\n')) >= 0) {
      const line = miBuf.slice(0, idx);
      miBuf = miBuf.slice(idx + 1);
      miLine(line);
    }
  });
  proc.on('exit', () => {
    gdbProc = null;
    targetConnected = false;
    targetRunning = false;
    for (const [, p] of miPending) {
      clearTimeout(p.timer);
      p.resolve({ ok: false, msg: 'gdb exited', output: p.lines.join('') });
    }
    miPending.clear();
    const ws = stopWaiters;
    stopWaiters = [];
    for (const w of ws) { clearTimeout(w.timer); w.resolve(null); }
  });
}

function miLine(line) {
  trace(`MI< ${line.slice(0, 220)}`);
  // Result record: <seq>^(done|error|exit|running|connected)[,body]
  const m = /^(\d+)\^(done|error|exit|running|connected)(?:,(.*))?$/s.exec(line);
  if (m) {
    const p = miPending.get(Number(m[1]));
    if (p) {
      miPending.delete(Number(m[1]));
      clearTimeout(p.timer);
      if (m[2] === 'error') {
        const msgM = /msg="((?:[^"\\]|\\.)*)"/.exec(m[3] || '');
        p.resolve({ ok: false, msg: msgM ? miUnquote('"' + msgM[1] + '"') : (m[3] || 'error'), output: p.lines.join('') });
      } else {
        p.resolve({ ok: true, result: m[3] || '', output: p.lines.join('') });
      }
    }
    return;
  }
  // Async execution records
  if (line.startsWith('*stopped')) {
    lastStop = line;
    targetRunning = false;
    trace(`*stopped: ${line.slice(0, 160)}`);
    const ws = stopWaiters;
    stopWaiters = [];
    for (const w of ws) { clearTimeout(w.timer); w.resolve(line); }
    return;
  }
  if (line.startsWith('*running')) { targetRunning = true; return; }
  if (line.startsWith('*exit') || line.startsWith('*detached')) {
    targetRunning = false;
    targetConnected = false;
    return;
  }
  // Console output for the command currently in flight
  if (line.startsWith('~') || line.startsWith('@')) {
    if (miLastStarted) miLastStarted.lines.push(miUnquote(line.slice(1)));
    return;
  }
  // =record-*, +notify, &console-stream: ignore (could enrich later)
}

function miCmd(cmd, timeoutMs = GDB_TIMEOUT_MS) {
  return new Promise((resolve) => {
    if (!gdbProc || !gdbProc.stdin.writable) {
      resolve({ ok: false, msg: 'no gdb session — call qemu_start first', output: '' });
      return;
    }
    const seq = ++miSeq;
    const entry = {
      lines: [],
      resolve,
      timer: setTimeout(() => {
        miPending.delete(seq);
        resolve({ ok: false, msg: `gdb command timed out after ${timeoutMs}ms`, output: entry.lines.join('') });
      }, timeoutMs),
    };
    miPending.set(seq, entry);
    miLastStarted = entry;
    // MI wire format is SEQ-COMMAND: the command itself has NO leading dash.
    // (gdb 16 rejects "1--exec-continue" as "Undefined MI command: -exec-continue".)
    if (cmd.startsWith('-')) cmd = cmd.slice(1);
    trace(`MI> ${seq}-${cmd.slice(0, 200)}`);
    gdbProc.stdin.write(`${seq}-${cmd}\n`);
  });
}

// Run a plain GDB console command through the MI session.
async function gdbConsole(cmd, timeoutMs = GDB_TIMEOUT_MS) {
  const esc = String(cmd).replace(/\\/g, '\\\\').replace(/"/g, '\\"').replace(/\n/g, '\\n');
  return miCmd(`interpreter-exec console "${esc}"`, timeoutMs);
}

// Wait for the NEXT *stopped record.
function waitStop(timeoutMs) {
  return new Promise((resolve) => {
    const w = {
      resolve,
      timer: setTimeout(() => {
        stopWaiters = stopWaiters.filter((x) => x !== w);
        resolve(null);
      }, timeoutMs),
    };
    stopWaiters.push(w);
  });
}

// Make sure the target is halted before inspecting; halt via the QEMU monitor
// if running. (exec-interrupt hangs gdb under KVM — see monitor helpers note.)
async function ensureStopped(timeoutMs = 3000) {
  if (!targetConnected) throw new Error('not connected to target — call qemu_start first');
  if (!targetRunning) return lastStop;
  if (monitorClient && !monitorClient.destroyed) {
    // Preferred path: monitor `stop` halts the VM through the main loop and
    // gdb emits a *stopped record.
    const stopPromise = waitStop(timeoutMs + 3000);
    monitorSend('stop');
    const stop = await stopPromise;
    if (!stop) throw new Error('could not halt guest (monitor stop timed out)');
  } else {
    // Fallback (no monitor socket): try exec-interrupt anyway.
    const r = await miCmd('exec-interrupt', timeoutMs);
    if (!r.ok) throw new Error('interrupt failed: ' + r.msg);
    const stop = await waitStop(timeoutMs + 2000);
    if (!stop) throw new Error('could not halt guest (interrupt timed out)');
  }
  return lastStop;
}

// ── Serial helpers ─────────────────────────────────────────────────────────────

function tryConnect(host, port, timeoutMs) {
  return new Promise((resolve) => {
    const s = net.createConnection({ host, port });
    const done = (v) => { s.destroy(); resolve(v); };
    s.setTimeout(timeoutMs);
    s.on('connect', () => done(true));
    s.on('error', () => done(false));
    s.on('timeout', () => done(false));
  });
}

function gdbAlive() {
  return gdbProc !== null && !gdbProc.killed && targetConnected;
}

function waitForSocket(sockPath, timeoutMs, label = 'socket') {
  const t0 = Date.now();
  return new Promise((resolve, reject) => {
    const tick = () => {
      try { fs.statSync(sockPath); return resolve(); } catch {}
      if (Date.now() - t0 > timeoutMs) return reject(new Error(`${label} never appeared`));
      setTimeout(tick, 50);
    };
    tick();
  });
}
function waitForSerialSocket(timeoutMs) {
  return waitForSocket(SERIAL_SOCK, timeoutMs, 'serial socket');
}

function connectSerialClient() {
  return new Promise((resolve, reject) => {
    const c = net.createConnection(SERIAL_SOCK);
    c.setEncoding('latin1');
    c.on('connect', () => { serialClient = c; resolve(); });
    c.on('error', reject);
    c.on('data', (d) => {
      serialLogBuf += d;
      try { fs.appendFileSync(SERIAL_LOG, d); } catch {}
    });
  });
}

function serialSend(str) {
  if (!serialClient || serialClient.destroyed) throw new Error('no serial client');
  serialClient.write(str);
}

// ── QEMU monitor helpers ───────────────────────────────────────────────────────
//
// QEMU's gdbstub does NOT answer `exec-interrupt` (or `break-insert`, which
// interrupts internally) while the VM runs under KVM: gdb sends the request,
// QEMU never replies, and gdb blocks forever — every later MI command queues
// behind it and times out. The guest itself keeps running fine.
//
// Workaround: the HMP monitor `stop` command runs through QEMU's main loop
// (proven alive — the serial chardev works while running), halts the VM, and
// gdb then receives a normal `*stopped` record. So we halt via the monitor and
// let gdb stay in charge of everything else.

function connectMonitor() {
  return new Promise((resolve, reject) => {
    const c = net.createConnection(MON_SOCK);
    c.setEncoding('latin1');
    c.on('connect', () => { monitorClient = c; resolve(); });
    c.on('error', reject);
    c.on('data', (d) => {
      monitorBuf += d;
      if (monitorBuf.length > 16384) monitorBuf = monitorBuf.slice(-8192);
    });
  });
}

// Fire-and-forget monitor command. The VM-state effect (a `*stopped` in gdb)
// is what we wait on, not the monitor's echoed prompt.
function monitorSend(cmd) {
  if (!monitorClient || monitorClient.destroyed) throw new Error('no monitor client');
  monitorClient.write(cmd + '\n');
}

// Send a monitor command and return its echoed output (best-effort; used for
// `info status`-style queries, not for halting).
async function monitorCmd(cmd, timeoutMs = 1500) {
  const start = monitorBuf.length;
  monitorSend(cmd);
  const t0 = Date.now();
  while (Date.now() - t0 < timeoutMs) {
    if (monitorBuf.indexOf('(qemu)', start) >= 0) break;
    await new Promise((r) => setTimeout(r, 40));
  }
  return monitorBuf.slice(start);
}

// ── QMP plumbing ───────────────────────────────────────────────────────────────
//
// QEMU's QMP gives us `input-send-event` — real pointer/keyboard injection into
// the emulated i8042 devices, no display or VNC protocol involved.  This is what
// the mouse_move / mouse_button / key_send tools use.  QEMU 10.0 reshaped the
// event union (discovered via query-qmp-schema):
//   pointer rel : {"type":"rel","data":{"axis":"x"|"y","value":<int>}}
//   pointer abs : {"type":"abs","data":{"axis":"x"|"y","value":<int>}}
//   button      : {"type":"btn","data":{"button":"left|middle|right|wheel-up|...","down":bool}}
//   key         : {"type":"key","data":{"key":{"type":"qcode","data":"a"} |
//                                              {"type":"number","data":<evdev int>},
//                                       "down":bool}}
// Responses are one JSON object per line; async events ({\"event\":...}) are
// interleaved and skipped.  QMP answers commands in order, so a FIFO of
// waiters matches responses to requests.

function qmpHandle(msg) {
  if (msg.QMP !== undefined) { qmpGreeted = true; trace('QMP greeting'); return; }
  if (msg.event) { trace(`QMP event: ${msg.event}`); return; }
  const w = qmpPending.shift();
  if (w) { clearTimeout(w.timer); w.resolve(msg); }
  else trace(`QMP< unsolicited: ${JSON.stringify(msg).slice(0, 120)}`);
}

function qmpExec(cmd, timeoutMs = 5000) {
  return new Promise((resolve, reject) => {
    if (!qmpClient || qmpClient.destroyed) {
      reject(new Error('no QMP session — call qemu_start first'));
      return;
    }
    const w = {
      resolve,
      timer: setTimeout(() => {
        const i = qmpPending.indexOf(w);
        if (i >= 0) qmpPending.splice(i, 1);
        reject(new Error(`QMP '${cmd.execute}' timed out after ${timeoutMs}ms`));
      }, timeoutMs),
    };
    qmpPending.push(w);
    trace(`QMP> ${JSON.stringify(cmd).slice(0, 240)}`);
    qmpClient.write(JSON.stringify(cmd) + '\n');
  });
}

async function connectQmp(timeoutMs = 5000) {
  qmpBuf = '';
  qmpGreeted = false;
  const c = net.createConnection(QMP_SOCK);
  c.setEncoding('utf8');
  await new Promise((resolve, reject) => {
    const t = setTimeout(() => { try { c.destroy(); } catch {} reject(new Error('QMP connect timeout')); }, timeoutMs);
    c.once('error', (e) => { clearTimeout(t); reject(e); });
    c.once('connect', () => { clearTimeout(t); resolve(); });
  });
  qmpClient = c;
  c.on('data', (d) => {
    qmpBuf += d;
    let idx;
    while ((idx = qmpBuf.indexOf('\n')) >= 0) {
      const line = qmpBuf.slice(0, idx);
      qmpBuf = qmpBuf.slice(idx + 1);
      if (!line.trim()) continue;
      let msg;
      try { msg = JSON.parse(line); } catch { trace(`QMP< unparseable: ${line.slice(0, 120)}`); continue; }
      if (!msg || typeof msg !== 'object') continue;
      qmpHandle(msg);
    }
  });
  // Commands sent before negotiation are rejected, so wait for the greeting.
  const t0 = Date.now();
  while (!qmpGreeted && Date.now() - t0 < 2000) await new Promise((r) => setTimeout(r, 20));
  if (!qmpGreeted) throw new Error('QMP greeting never arrived');
  const r = await qmpExec({ execute: 'qmp_capabilities' }, 3000);
  if (r.return === undefined) throw new Error('qmp_capabilities rejected: ' + JSON.stringify(r.error || r));
}

function closeQmp() {
  if (qmpClient) { try { qmpClient.destroy(); } catch {} qmpClient = null; }
  for (const w of qmpPending) clearTimeout(w.timer);
  qmpPending.length = 0;
  qmpGreeted = false;
  qmpBuf = '';
}

// ── QEMU lifecycle ─────────────────────────────────────────────────────────────

async function startQemu(waitForHalt, haltOnly) {
  if (qemuProc) {
    return `QEMU already running (pid ${qemuProc.pid}). Use qemu_stop first.`;
  }
  if (await tryConnect('127.0.0.1', GDB_PORT, 400)) {
    return `error: something already listens on gdb port ${GDB_PORT}. Stop it or set QEMU_GDB_PORT.`;
  }
  try { fs.unlinkSync(SERIAL_SOCK); } catch {}
  try { fs.unlinkSync(MON_SOCK); } catch {}
  try { fs.unlinkSync(QMP_SOCK); } catch {}
  try { fs.writeFileSync(SERIAL_LOG, ''); } catch {}

  // Accelerator: KVM when available, TCG otherwise (same fallback as
  // tools/run-qemu.sh).  Without /dev/kvm QEMU aborts with "Could not
  // access KVM kernel module"; TCG boots the same image, just slower.
  const accel = fs.existsSync('/dev/kvm') ? 'kvm' : 'tcg';
  const qemuArgs = [
    '-machine', `accel=${accel},type=q35`,
    '-drive', `format=raw,file=${BOOT_IMG}`,
    '-m', '1G',
    '-netdev', 'user,id=net0,hostfwd=tcp::8080-:8080',
    '-device', 'virtio-net-pci,netdev=net0',
    '-display', 'none',
    '-serial', `unix:${SERIAL_SOCK},server,nowait`,
    '-monitor', `unix:${MON_SOCK},server,nowait`,
    '-qmp', `unix:${QMP_SOCK},server,nowait`,
    '-no-reboot', '-no-shutdown',
    '-d', 'guest_errors',
    '-s', '-S',
  ];
  // CPU model.  The kernel's JIT gates SSE4.1/4.2 emission (roundss/roundsd/
  // popcnt) on a CPUID check (E1 finding #1), so the guest's CPUID must reflect
  // real capabilities.  QEMU's default x86 model under-reports them — it says
  // no SSE4.1 even though KVM executes SSE4.1 on the host — which made the gate
  // falsely reject f32.wasm's rounding ops.  `-cpu host` (KVM) passes the host
  // CPU through so CPUID is accurate; TCG has no host to pass through, so it
  // gets `-cpu max` (every emulated feature), matching tools/shadow_check.sh.
  qemuArgs.push('-cpu', accel === 'kvm' ? 'host' : 'max');
  if (fs.existsSync(FS_IMG)) {
    qemuArgs.push(
      '-drive', `format=raw,file=${FS_IMG},id=fs0,if=none`,
      '-device', 'virtio-blk-pci,drive=fs0,disable-modern=on',
    );
  }
  // Audio capture (E3 epic): SB16 + wav backend when MCP_QEMU_AUDIO_WAV is set.
  // The guest drives the SB16 via DMA; QEMU writes the played PCM to the file.
  if (AUDIO_WAV) {
    qemuArgs.push(
      '-audiodev', `id=snd0,driver=wav,path=${AUDIO_WAV}`,
      '-device', 'sb16,audiodev=snd0',
    );
    trace(`audio capture enabled: wav -> ${AUDIO_WAV}`);
  }
  qemuProc = spawn(QEMU_BIN, qemuArgs, { stdio: 'ignore' });
  qemuStartedAt = Date.now();
  trace(`qemu spawned pid=${qemuProc.pid} args=${qemuArgs.join(' ')}`);
  qemuProc.on('error', (e) => trace(`qemu error: ${e.message}`));
  qemuProc.on('exit', (code) => {
    if (qemuProc && qemuProc.pid) {
      // keep state for qemu_status until stopQemu cleans up
    }
  });

  await waitForSerialSocket(3000);
  trace('serial socket present');
  await connectSerialClient();
  trace('serial client connected');

  // QEMU monitor — required for halting the guest (`stop`), since the gdbstub
  // ignores exec-interrupt under KVM.
  monitorBuf = '';
  try {
    await waitForSocket(MON_SOCK, 5000, 'monitor socket');
    await connectMonitor();
    trace('monitor client connected');
  } catch (e) {
    trace(`monitor connect failed: ${e.message}`);
  }

  // QMP — input injection (mouse/keyboard) via input-send-event.  Non-fatal:
  // the input tools report "no QMP session" if this failed.
  try {
    await waitForSocket(QMP_SOCK, 5000, 'qmp socket');
    await connectQmp();
    trace('qmp session ready');
  } catch (e) {
    trace(`qmp connect failed: ${e.message}`);
  }

  // Persistent GDB/MI session (no ELF as file arg — symtab comes from
  // add-symbol-file at the relocated base, so symbols resolve to runtime
  // addresses directly).
  miBuf = '';
  miLastStarted = null;
  miPending.clear();
  stopWaiters = [];
  lastStop = null;
  targetConnected = false;
  targetRunning = false;
  gdbProc = spawn(GDB_BIN, ['-nx', '-q', '-i=mi2'], { cwd: ROOT, stdio: ['pipe', 'pipe', 'pipe'] });
  trace(`gdb spawned pid=${gdbProc.pid}`);
  gdbProc.stdin.on('error', () => {});
  gdbProc.stderr.on('data', () => {});
  miAttach(gdbProc);

  const r1 = await gdbConsole('set pagination off');
  trace(`set pagination off -> ok=${r1.ok} msg=${r1.msg}`);
  const r2 = await gdbConsole('set remotetimeout 10');
  trace(`set remotetimeout -> ok=${r2.ok} msg=${r2.msg}`);
  // Never block on "Make breakpoint pending?" prompts — fail fast instead so
  // the address-based fallback in set_breakpoint is reachable.
  const r3 = await gdbConsole('set breakpoint pending off');
  trace(`set breakpoint pending off -> ok=${r3.ok} msg=${r3.msg}`);
  const conn = await miCmd(`interpreter-exec console "target remote 127.0.0.1:${GDB_PORT}"`, 15000);
  trace(`target remote -> ok=${conn.ok} msg=${conn.msg} out=${JSON.stringify((conn.output || '').slice(0, 200))}`);
  if (!conn.ok) {
    return `error: failed to connect gdb to QEMU gdbstub: ${conn.msg}`;
  }
  targetConnected = true;
  const ls = await loadSymtab();
  trace(`loadSymtab -> ${JSON.stringify(ls).slice(0, 300)}`);

  if (!haltOnly) {
    // Boot the guest immediately; breakpoints can be added while running.
    const rc = await miCmd('exec-continue');
    trace(`exec-continue -> ok=${rc.ok} msg=${rc.msg}`);
  }

  const upMs = Date.now() - qemuStartedAt;
  return [
    `QEMU started (pid ${qemuProc.pid}), gdb MI session attached on port ${GDB_PORT}.`,
    `kernel reloc base: 0x${KRELOC.toString(16)}${relocDetected ? ' (detected from rip)' : ' (default)'}`,
    haltOnly ? 'guest HALTED at reset (use continue_ to boot).' : 'guest BOOTING (serial ready).',
    `uptime ${upMs}ms`,
  ].join('\n');
}

function stopQemu() {
  const bits = [];
  if (gdbProc) {
    const gp = gdbProc; // capture: module var is nulled before the kill timer fires
    gdbProc = null;
    targetConnected = false;
    targetRunning = false;
    try { gp.stdin.write('gdb-exit\n'); } catch {}
    setTimeout(() => { try { gp.kill('SIGKILL'); } catch {} }, 300);
    bits.push('gdb session closed');
  }
  if (serialClient) { try { serialClient.destroy(); } catch {} serialClient = null; bits.push('serial client closed'); }
  if (monitorClient) { try { monitorClient.destroy(); } catch {} monitorClient = null; bits.push('monitor client closed'); }
  closeQmp(); bits.push('qmp session closed');
  if (qemuProc) {
    const qp = qemuProc;
    qemuProc = null;
    qemuStartedAt = null;
    try { qp.kill('SIGTERM'); } catch {}
    setTimeout(() => { try { qp.kill('SIGKILL'); } catch {} }, 1000);
    bits.push('QEMU killed');
  }
  try { fs.unlinkSync(SERIAL_SOCK); } catch {}
  try { fs.unlinkSync(MON_SOCK); } catch {}
  try { fs.unlinkSync(QMP_SOCK); } catch {}
  return bits.length ? bits.join('; ') : 'nothing to stop';
}

// ── Relocation / symtab ────────────────────────────────────────────────────────

function parseElfSections() {
  // Returns [{name, vaddr(BigInt), size, type, flags}] for alloc sections.
  let out;
  try {
    const txt = execSync(`readelf -S -W ${JSON.stringify(KERNEL_ELF)}`, { encoding: 'utf8', timeout: 10000 });
    out = [];
    for (const line of txt.split('\n')) {
      // Wide format columns: [Nr] Name Type Address Off Size EntSize Flg Lk Inf Al
      const m = /^\s*\[\s*\d+\]\s+(\S+)\s+(\S+)\s+([0-9a-fA-F]+)\s+([0-9a-fA-F]+)\s+([0-9a-fA-F]+)\s+([0-9a-fA-F]+)\s+(\S+)/.exec(line);
      if (!m) continue;
      const [, name, type, addr, , size, , flags] = m;
      if (!flags.includes('A')) continue;   // only allocated sections
      if (name.startsWith('.debug') || name.startsWith('.comment') || name.startsWith('.note')) continue;
      out.push({ name, type, vaddr: BigInt('0x' + addr), size: BigInt('0x' + size), flags });
    }
  } catch (e) {
    trace(`parseElfSections failed: ${e && e.message}`);
    return [];
  }
  return out;
}

async function loadSymtab() {
  if (!elfSections) elfSections = parseElfSections();
  if (!elfSections.length) return { ok: false, msg: 'no ELF sections parsed (readelf failed?)' };
  const text = elfSections.find((s) => s.name === '.text');
  if (!text) return { ok: false, msg: 'no .text section in ELF' };
  let cmd = `add-symbol-file ${JSON.stringify(KERNEL_ELF)} 0x${(text.vaddr + KRELOC).toString(16)}`;
  for (const s of elfSections) {
    if (s.name === '.text') continue;
    cmd += ` -s ${s.name} 0x${(s.vaddr + KRELOC).toString(16)}`;
  }
  const r = await gdbConsole(cmd, 20000);
  return r.ok ? { ok: true } : { ok: false, msg: r.msg };
}

// Auto-detect the runtime base from $rip once the guest has booted into
// high memory.  At reset rip=0xfff0 (real mode) — not detectable then.
async function maybeDetectKreloc() {
  if (relocDetected || !targetConnected) return;
  const r = await gdbConsole('p/x $rip', 5000);
  const out = (r.output || '') + (r.result || '');
  const m = /=\s*(0x[0-9a-fA-F]+)/.exec(out);
  if (!m) return;
  const v = BigInt(m[1]);
  if (v >= 0x100000000n) {
    KRELOC = v & ~0xFFFFFFFFn;
    relocDetected = true;
    await loadSymtab();
  }
}

// Shift bare hex addresses below 4GiB by KRELOC (file offsets / link
// addresses).  Expressions ($rip, symbols) pass through — the symtab is
// already relocated, so symbols resolve correctly on their own.
function relocAddr(expr) {
  const s = String(expr).trim();
  if (/^0x[0-9a-fA-F]+$/i.test(s)) {
    const v = BigInt(s);
    if (v < 0x100000000n && KRELOC !== 0n) return '0x' + (v + KRELOC).toString(16);
    return s;
  }
  return s;
}

// ── WAV analysis (E3 audio epic) ───────────────────────────────────────────────
//
// Reads a RIFF/WAV — the file QEMU's `wav` audiodev writes when
// MCP_QEMU_AUDIO_WAV is set — and reports what the audio epic needs to know:
// is there sound at all and where it starts/stops (the silence-after-first-
// transient question), whether the waveform is centred (DC offset), how loud
// (peak/RMS), and the dominant pitch (Goertzel peak scan).  Pure Node, no deps;
// decodes 8/16/32-bit PCM to a centered mono mixdown in [-1, 1].

function decodeWavMono(buf) {
  if (buf.length < 44) return null;
  if (buf.toString('ascii', 0, 4) !== 'RIFF' || buf.toString('ascii', 8, 12) !== 'WAVE') return null;
  let off = 12;
  let fmt = null;
  let data = null;
  while (off + 8 <= buf.length) {
    const id = buf.toString('ascii', off, off + 4);
    const size = buf.readUInt32LE(off + 4);
    const body = off + 8;
    if (id === 'fmt ' && size >= 16) {
      fmt = {
        channels: buf.readUInt16LE(body + 2),
        rate: buf.readUInt32LE(body + 4),
        bits: buf.readUInt16LE(body + 14),
      };
    } else if (id === 'data') {
      data = { off: body, size: Math.min(size, buf.length - body) };
    }
    off = body + size + (size & 1);
  }
  if (!fmt || !data || data.size <= 0 || fmt.bits !== 8 && fmt.bits !== 16 && fmt.bits !== 32) return null;
  const bytesPer = fmt.bits / 8;
  const frame = bytesPer * fmt.channels;
  const frames = Math.floor(data.size / frame);
  const mono = new Float64Array(frames);
  for (let f = 0; f < frames; f++) {
    let acc = 0;
    for (let c = 0; c < fmt.channels; c++) {
      const o = data.off + f * frame + c * bytesPer;
      let v;
      if (fmt.bits === 16) v = buf.readInt16LE(o) / 32768;
      else if (fmt.bits === 8) v = (buf[o] - 128) / 128;
      else v = buf.readInt32LE(o) / 2147483648;
      acc += v;
    }
    mono[f] = acc / fmt.channels;
  }
  return { rate: fmt.rate, channels: fmt.channels, bits: fmt.bits, mono, frames };
}

// Goertzel magnitude of `x` at frequency `f` (tonal peak detection).
function goertzel(x, f, rate) {
  const n = x.length;
  if (n < 2) return 0;
  const coef = 2 * Math.cos((2 * Math.PI * f) / rate);
  let q1 = 0;
  let q2 = 0;
  for (let i = 0; i < n; i++) {
    const q0 = coef * q1 - q2 + x[i];
    q2 = q1;
    q1 = q0;
  }
  return Math.sqrt(Math.max(0, q1 * q1 + q2 * q2 - coef * q1 * q2));
}

function analyzeWavFile(path) {
  const buf = fs.readFileSync(path);
  const wav = decodeWavMono(buf);
  if (!wav) return `not a readable 8/16/32-bit PCM WAV: ${path} (${buf.length} bytes)`;
  const { rate, mono, frames, channels, bits } = wav;
  const dur = frames / rate;
  let sum = 0;
  let peak = 0;
  let sq = 0;
  for (let i = 0; i < frames; i++) {
    const v = mono[i];
    sum += v;
    const a = Math.abs(v);
    if (a > peak) peak = a;
    sq += v * v;
  }
  const dc = frames ? sum / frames : 0;
  const rms = frames ? Math.sqrt(sq / frames) : 0;

  // 50 ms windows: where is there sound, and does it stop after a transient?
  const winSec = 0.05;
  const win = Math.max(1, Math.floor(rate * winSec));
  const nWin = Math.floor(frames / win);
  const audible = [];
  for (let w = 0; w < nWin; w++) {
    let s = 0;
    for (let i = 0; i < win; i++) {
      const v = mono[w * win + i];
      s += v * v;
    }
    audible.push(Math.sqrt(s / win) > 0.01); // ~-40 dBFS
  }
  const nAud = audible.filter(Boolean).length;
  const firstAud = audible.indexOf(true);
  const lastAud = audible.lastIndexOf(true);

  // Pitch: Goertzel peak scan over the audible span (whole file if all silent).
  // Coarse 5%-spaced log scan to locate the peak, then a fine sweep at one
  // resolution bin (rate/segLen) around it — the coarse pass alone is ~10% off,
  // too coarse to tell 440 from 441.5.
  const lo = firstAud >= 0 ? firstAud * win : 0;
  const hi = lastAud >= 0 ? Math.min((lastAud + 1) * win, frames) : frames;
  const seg = mono.subarray(lo, hi);
  const tops = [];
  for (let f = 40; f <= 8000; f = f * 1.05) tops.push({ f: Math.round(f), m: goertzel(seg, f, rate) });
  tops.sort((a, b) => b.m - a.m);
  if (tops.length && tops[0].m > 0) {
    const step = Math.max(1, Math.round(rate / Math.max(1, seg.length)));
    let bf = tops[0].f;
    let bm = tops[0].m;
    for (let f = Math.max(20, Math.round(tops[0].f * 0.97)); f <= Math.round(tops[0].f * 1.03); f += step) {
      const m = goertzel(seg, f, rate);
      if (m > bm) { bm = m; bf = f; }
    }
    tops[0] = { f: bf, m: bm };
  }

  const lines = [];
  lines.push(`wav: ${path} (${buf.length} bytes)`);
  lines.push(`format: ${rate} Hz, ${channels} ch, ${bits} bit, ${dur.toFixed(2)} s (${frames} frames)`);
  lines.push(`level: peak ${peak.toFixed(3)}  rms ${rms.toFixed(3)}  dc offset ${dc.toFixed(4)}  (full-scale 1.0)`);
  lines.push(`silence: ${nWin - nAud}/${nWin} windows (${winSec * 1000} ms) below -40 dBFS`);
  if (firstAud < 0) {
    lines.push('verdict: ALL SILENCE — the device never played audible audio');
  } else {
    const t0 = (firstAud * win) / rate;
    const t1 = ((lastAud + 1) * win) / rate;
    lines.push(`onset: audible ${t0.toFixed(2)}s .. ${t1.toFixed(2)}s of ${dur.toFixed(2)}s` +
      (lastAud < nWin - 1 ? '  -> SILENT AFTER TRANSIENT (drops out before end)' : '  -> audible to end'));
  }
  if (tops.length && tops[0].m > 0) {
    lines.push(`pitch (Goertzel): ${tops[0].f} Hz; runners-up ${tops[1] ? tops[1].f : '-'} / ${tops[2] ? tops[2].f : '-'} Hz`);
  }
  return lines.join('\n');
}

// ── MCP helpers ────────────────────────────────────────────────────────────────

const text = (s) => ({ content: [{ type: 'text', text: String(s) }] });
const errText = (s) => ({ content: [{ type: 'text', text: `error: ${s}` }], isError: true });

// ── Tool definitions ───────────────────────────────────────────────────────────

const TOOLS = [
  {
    name: 'qemu_start',
    description: 'Boot the kernel in QEMU (headless, gdbstub on tcp::1234) and attach a persistent GDB/MI session. By default the guest boots immediately; pass halt=true to stay halted at reset. Call this before any other tool.',
    inputSchema: {
      type: 'object',
      properties: {
        halt: { type: 'boolean', description: 'Stay halted at reset instead of booting (default false)' },
      },
    },
  },
  {
    name: 'qemu_stop',
    description: 'Kill QEMU, close the GDB session and the serial socket.',
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'qemu_status',
    description: 'Report QEMU/GDB session state: pids, running vs halted, last stop, breakpoint count, relocation base.',
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'serial_send',
    description: 'Send text to the kernel serial console (shell). send_enter appends \\r. Returns serial output captured after sending.',
    inputSchema: {
      type: 'object',
      properties: {
        text: { type: 'string', description: 'Text to send (no trailing newline needed)' },
        send_enter: { type: 'boolean', description: 'Append carriage return (default true)' },
      },
      required: ['text'],
    },
  },
  {
    name: 'serial_read',
    description: 'Return serial output captured since the last read (clear=true resets the buffer without returning it). tail_chars=N returns only the LAST N chars of the pending output (still consumes the buffer) — use it to avoid drowning in a huge boot/log flood when you only care about the tail.',
    inputSchema: {
      type: 'object',
      properties: {
        clear: { type: 'boolean', description: 'Clear buffer and return nothing' },
        tail_chars: { type: 'number', description: 'Return only the last N chars of the pending output (buffer still cleared)' },
      },
    },
  },
  {
    name: 'gdb_cmd',
    description: 'Run one or more plain GDB console commands in the persistent session (e.g. "info threads", "maintenance info sections"). Breakpoints and state persist afterwards.',
    inputSchema: {
      type: 'object',
      properties: {
        commands: { type: 'array', items: { type: 'string' } },
      },
      required: ['commands'],
    },
  },
  {
    name: 'set_breakpoint',
    description: 'Set a breakpoint: symbol (e.g. kernel::jit::compile::jit_compile_body), file:line, or hex address. Symbol breakpoints resolve against the relocated symtab and persist across calls.',
    inputSchema: {
      type: 'object',
      properties: {
        location: { type: 'string', description: 'Symbol, file:line, or 0x-address' },
      },
      required: ['location'],
    },
  },
  {
    name: 'delete_breakpoint',
    description: 'Delete a breakpoint by its GDB number (see gdb_cmd "info breakpoints").',
    inputSchema: {
      type: 'object',
      properties: {
        number: { type: 'string', description: 'Breakpoint number' },
      },
      required: ['number'],
    },
  },
  {
    name: 'continue_',
    description: 'Resume the guest. If wait_ms > 0, block until a breakpoint/stop occurs (default 5000ms; 0 = return immediately). Returns stop info if it stopped.',
    inputSchema: {
      type: 'object',
      properties: {
        wait_ms: { type: 'number', description: 'How long to wait for a stop (default 5000, 0=fire and forget)' },
      },
    },
  },
  {
    name: 'step_instruction',
    description: 'Single-step the guest (interrupting it first if running). Returns rip and the next instructions.',
    inputSchema: {
      type: 'object',
      properties: {
        count: { type: 'number', description: 'Number of steps (default 1)' },
      },
    },
  },
  {
    name: 'next_instruction',
    description: 'Step over one source line / instruction (default 1).',
    inputSchema: {
      type: 'object',
      properties: {
        count: { type: 'number', description: 'Number of steps (default 1)' },
      },
    },
  },
  {
    name: 'finish',
    description: 'Run until the current function returns; shows the return value and caller frame.',
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'read_registers',
    description: 'Read GPRs / rip / rsp / rflags. Default set: rip rsp rbp rax rbx rcx rdx rsi rdi r8-r15.',
    inputSchema: {
      type: 'object',
      properties: {
        regs: { type: 'array', items: { type: 'string' } },
      },
    },
  },
  {
    name: 'read_memory',
    description: 'Examine memory. addr: hex (bare <4GiB addresses are shifted by the kernel reloc base), $rip, or a symbol. unit: b/h/w/g. format: x/i/etc.',
    inputSchema: {
      type: 'object',
      properties: {
        addr: { type: 'string' },
        count: { type: 'number', description: 'Items to show (default 8)' },
        unit: { type: 'string', description: 'b, h, w, or g (default g)' },
        format: { type: 'string', description: 'x (hex), i (instructions), etc (default x)' },
      },
      required: ['addr'],
    },
  },
  {
    name: 'write_memory',
    description: 'Write raw bytes (hex string) to guest memory at addr.',
    inputSchema: {
      type: 'object',
      properties: {
        addr: { type: 'string' },
        bytes_hex: { type: 'string', description: 'Even-length hex string, e.g. "9090c3"' },
      },
      required: ['addr', 'bytes_hex'],
    },
  },
  {
    name: 'disassemble',
    description: 'Disassemble at a symbol or address. With a symbol, disassembles the whole function; with an address, `count` instructions (default 16).',
    inputSchema: {
      type: 'object',
      properties: {
        symbol: { type: 'string', description: 'Function symbol (takes precedence)' },
        start_addr: { type: 'string', description: 'Hex address or expression' },
        count: { type: 'number' },
      },
    },
  },
  {
    name: 'backtrace',
    description: 'Backtrace of the halted guest (default depth 12). Interrupts the guest first if it is running.',
    inputSchema: {
      type: 'object',
      properties: {
        depth: { type: 'number' },
      },
    },
  },
  {
    name: 'jit_table',
    description: 'Dump the kernel JIT function table (crate::jit::JIT_FN_TABLE): per-slot code pointer + length.',
    inputSchema: {
      type: 'object',
      properties: {
        max_entries: { type: 'number', description: 'Cap on slots printed (default 32)' },
      },
    },
  },
  {
    name: 'jit_stats',
    description: 'Read kernel JIT counters (compile counts, rejects, OOB, indirect-call stats, memory stats).',
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'set_variable',
    description: 'Evaluate a GDB statement, e.g. set $rax = 0 or set var x = 5.',
    inputSchema: {
      type: 'object',
      properties: {
        statement: { type: 'string' },
      },
      required: ['statement'],
    },
  },
  {
    name: 'print_symbol',
    description: 'Print a GDB expression / symbol value, e.g. crate::jit::JIT_FN_TABLE[0].',
    inputSchema: {
      type: 'object',
      properties: {
        expression: { type: 'string' },
      },
      required: ['expression'],
    },
  },
  {
    name: 'reloc',
    description: 'Show or set the kernel runtime relocation base (default 0x8000000000, auto-detected from rip). Setting it reloads the symtab.',
    inputSchema: {
      type: 'object',
      properties: {
        offset_hex: { type: 'string', description: 'New base as hex, e.g. 0x8000000000. Omit to just query.' },
      },
    },
  },
  {
    name: 'screenshot',
    description: 'Capture the QEMU display (VGA framebuffer) as a PNG screenshot via the HMP monitor (screendump). Works while the guest is running or halted. Returns the saved file path and the image itself.',
    inputSchema: {
      type: 'object',
      properties: {
        path: { type: 'string', description: 'Output PNG path (default: target/x86_64-unknown-none/debug/screenshot.png)' },
      },
    },
  },
  {
    name: 'mouse_move',
    description: 'Move the guest\'s PS/2 mouse pointer by a signed pixel delta via QEMU QMP (input-send-event) — the guest kernel receives real ps/2 mouse packets on IRQ12, exactly like a physical mouse. dx: +right, dy: +down. The guest clamps per-packet deltas to ±127.',
    inputSchema: {
      type: 'object',
      properties: {
        dx: { type: 'number', description: 'Horizontal delta in pixels, +right (default 0)' },
        dy: { type: 'number', description: 'Vertical delta in pixels, +down (default 0)' },
        repeat: { type: 'number', description: 'Send this delta N times, 60ms apart — each send becomes its own guest mouse packet (default 1)' },
      },
    },
  },
  {
    name: 'mouse_button',
    description: 'Press or release a mouse button via QMP. Buttons: left, middle, right, side, extra, wheel-up, wheel-down. Wheel buttons are usually momentary — send down:true then down:false.',
    inputSchema: {
      type: 'object',
      properties: {
        button: { type: 'string', enum: ['left', 'middle', 'right', 'side', 'extra', 'wheel-up', 'wheel-down'], description: 'Button to act on (default left)' },
        down: { type: 'boolean', description: 'true = press, false = release (default true)' },
      },
    },
  },
  {
    name: 'key_send',
    description: 'Send a PS/2 keyboard key event via QMP (input-send-event) — the guest sees a real scancode on the i8042 (IRQ1 is masked in this kernel; the keyboard is polled, so this exercises the same demux path as a physical keyboard). key: QEMU qcode name ("a", "enter", "leftctrl", "f1"...) OR keycode: raw evdev number (e.g. 30 = KEY_A). Default is a tap (press+release) so the key is never left latched; pass an explicit boolean down for a single hold/release edge (modifier keys).',
    inputSchema: {
      type: 'object',
      properties: {
        key: { type: 'string', description: 'QEMU qcode name (e.g. "a", "enter", "space", "leftshift")' },
        keycode: { type: 'number', description: 'Raw evdev keycode number (alternative to key)' },
        down: { type: 'boolean', description: 'If set, send a single edge instead of a tap: true = press-and-hold, false = release. Omit for a press+release tap (the default).' },
        repeat: { type: 'number', description: 'Number of press+release taps, 60ms apart (default 1). Ignored when an explicit boolean down is given.' },
      },
    },
  },
  {
    name: 'qmp_cmd',
    description: 'Run an arbitrary QMP command and return the raw JSON response (e.g. {"execute":"query-mice"}). Escape hatch for anything the input tools do not cover; "quit" is blocked (use qemu_stop).',
    inputSchema: {
      type: 'object',
      properties: {
        command: { type: 'string', description: 'QMP command name, e.g. query-mice' },
        arguments: { type: 'object', description: 'Optional argument object' },
      },
      required: ['command'],
    },
  },
  {
    name: 'audio_analysis',
    description: 'Analyze a captured WAV (the QEMU `wav` audiodev file set via MCP_QEMU_AUDIO_WAV, or an explicit path): format, peak/RMS/DC offset, per-50ms-window silence map (onset + whether audio drops out after a transient), and dominant pitch via a Goertzel peak scan. Reads the file off disk, so it works while or after QEMU runs (qemu_stop flushes the wav).',
    inputSchema: {
      type: 'object',
      properties: {
        path: { type: 'string', description: 'WAV file to analyze (default: the MCP_QEMU_AUDIO_WAV capture path)' },
      },
    },
  },
  {
    name: 'hmp',
    description: 'Run a QEMU HMP monitor command over the monitor socket — the GDB-independent escape hatch: memory examine ("x/16x 0x8000000000"), "info registers", "info status", "stop"/"cont". Returns the echoed monitor output. Use instead of gdb_cmd while the GDB/MI channel is down; halt ("stop") first for a stable memory read.',
    inputSchema: {
      type: 'object',
      properties: {
        command: { type: 'string', description: 'HMP command, e.g. "x/16x 0x8000000000" or "info registers"' },
        timeout_ms: { type: 'number', description: 'Wait for the (qemu) prompt up to this many ms (default 4000)' },
      },
      required: ['command'],
    },
  },
  {
    name: 'guest_reset',
    description: 'Reboot the guest in place via QMP system_reset, keeping the MCP session (serial/monitor/QMP sockets and the GDB attach) alive — faster than qemu_stop + qemu_start for iteration loops.',
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'serial_grep',
    description: 'Regex-filter the pending serial buffer and return the matching lines (read-only; does not clear the buffer). Finds one error line in a large flood without pulling the whole buffer.',
    inputSchema: {
      type: 'object',
      properties: {
        pattern: { type: 'string', description: 'Regular expression matched against each line' },
        ignore_case: { type: 'boolean', description: 'Case-insensitive match (default false)' },
      },
      required: ['pattern'],
    },
  },
  {
    name: 'serial_wait',
    description: 'Block until a regex appears in the pending serial buffer (polls every 100ms up to timeout_ms), then return the matching line with context. Read-only (does not clear). Use to wait for "SELFTEST PASS" / a panic / a trap line instead of polling serial_read.',
    inputSchema: {
      type: 'object',
      properties: {
        pattern: { type: 'string', description: 'Regular expression to wait for' },
        timeout_ms: { type: 'number', description: 'Give up after this many ms (default 10000)' },
        ignore_case: { type: 'boolean', description: 'Case-insensitive match (default false)' },
      },
      required: ['pattern'],
    },
  },
];

// ── Tool implementation ────────────────────────────────────────────────────────

async function callTool(name, args) {
  switch (name) {
    case 'qemu_start':
      return text(await startQemu(false, !!args.halt));

    case 'qemu_stop':
      return text(stopQemu());

    case 'qemu_status': {
      const bits = [];
      bits.push(`QEMU: ${qemuProc && !qemuProc.killed ? `running (pid ${qemuProc.pid}, uptime ${Math.round((Date.now() - qemuStartedAt) / 1000)}s)` : 'not running'}`);
      bits.push(`gdb MI session: ${gdbAlive() ? 'attached' : 'none'}`);
      bits.push(`target: ${targetConnected ? (targetRunning ? 'RUNNING' : 'halted') : 'disconnected'}`);
      if (lastStop) bits.push(`last stop: ${lastStop.slice(0, 300)}`);
      bits.push(`kernel reloc base: 0x${KRELOC.toString(16)}${relocDetected ? ' (detected)' : ' (default)'}`);
      if (targetConnected) {
        const r = await gdbConsole('info breakpoints', 5000);
        if (r.ok) bits.push('breakpoints:\n' + r.output.trim());
      }
      return text(bits.join('\n'));
    }

    case 'serial_send': {
      const payload = String(args.text) + (args.send_enter === false ? '' : '\r');
      serialSend(payload);
      await new Promise((r) => setTimeout(r, 300));
      const out = serialLogBuf;
      serialLogBuf = '';
      return text(out || '(no serial output yet)');
    }

    case 'serial_read': {
      if (args.clear) { serialLogBuf = ''; return text('(cleared)'); }
      const out = serialLogBuf;
      serialLogBuf = '';
      if (!out) return text('(no new serial output)');
      const n = Number(args.tail_chars);
      if (Number.isFinite(n) && n > 0 && out.length > n) {
        return text(`(showing last ${n} of ${out.length} chars)\n` + out.slice(-n));
      }
      return text(out);
    }

    case 'gdb_cmd': {
      const out = [];
      for (const cmd of args.commands) {
        const r = await gdbConsole(cmd);
        out.push(`gdb> ${cmd}\n${(r.output + (r.ok ? '' : `\nERROR: ${r.msg} `)).trim() || '(no output)'}`);
      }
      return text(out.join('\n\n'));
    }

    case 'set_breakpoint': {
      await ensureStopped().catch(() => {});   // ok to set while running; just be polite
      await maybeDetectKreloc();
      const loc = String(args.location).trim();
      let r;
      if (/^0x[0-9a-fA-F]+$/i.test(loc)) {
        const v = BigInt(loc);
        const rt = v < 0x100000000n ? v + KRELOC : v;
        r = await miCmd(`break-insert *0x${rt.toString(16)}`);
      } else {
        r = await miCmd(`break-insert ${loc}`);
        if (r.ok) {
          // If the symtab somehow still resolved to a link address (<4GiB),
          // shift it: delete and re-insert at the runtime address.
          const am = /addr="([^"]+)"/.exec(r.result);
          if (am) {
            const av = BigInt(am[1]);
            if (av < 0x100000000n && KRELOC !== 0n) {
              const nm = /number="(\d+)"/.exec(r.result);
              if (nm) await miCmd(`break-delete ${nm[1]}`);
              r = await miCmd(`break-insert *0x${(av + KRELOC).toString(16)}`);
            }
          }
        }
      }
      if (!r.ok) {
        // Fallback: search for the function by its last :: segment.
        const shortName = loc.split('::').pop();
        const f = await gdbConsole(`info functions ${shortName}`, 8000);
        const fm = /0x([0-9a-fA-F]+)\s+(\S*.*?)/.exec((f.output || '').split('\n').find((l) => l.includes(shortName)) || '');
        if (fm) {
          r = await miCmd(`break-insert *0x${fm[1]}`);
          if (r.ok) r.note = `resolved via info functions: ${shortName}`;
        }
      }
      if (!r.ok) return errText(`break-insert failed: ${r.msg}${r.note ? ' (' + r.note + ')' : ''}`);
      const ib = await gdbConsole('info breakpoints', 5000);
      return text(`breakpoint set.\n${ib.ok ? ib.output.trim() : ''}${r.note ? '\n(' + r.note + ')' : ''}`);
    }

    case 'delete_breakpoint': {
      const r = await miCmd(`break-delete ${args.number}`);
      return r.ok ? text(`breakpoint ${args.number} deleted`) : errText(r.msg);
    }

    case 'continue_': {
      await maybeDetectKreloc();
      if (targetRunning) {
        return text('target is already running (breakpoints stay armed). Use serial_read / qemu_status to watch; backtrace etc. will interrupt it.');
      }
      const waitMs = args.wait_ms != null ? Number(args.wait_ms) : 5000;
      const stopP = waitMs > 0 ? waitStop(waitMs) : Promise.resolve(null);
      const r = await miCmd('exec-continue');
      if (!r.ok) return errText('continue failed: ' + r.msg);
      if (waitMs <= 0) return text('resumed (fire-and-forget)');
      const stop = await stopP;
      if (!stop) return text(`resumed; no stop within ${waitMs}ms (still running)`);
      const bt = await gdbConsole(`bt 8`, 5000);
      const regs = await gdbConsole('info registers rip rsp', 5000);
      return text(`STOPPED:\n${stop}\n\n${regs.output.trim()}\n\n${bt.output.trim()}`);
    }

    case 'step_instruction':
    case 'next_instruction': {
      await ensureStopped();
      const mi = name === 'step_instruction' ? 'exec-step' : 'exec-next';
      const n = Math.max(1, Number(args.count || 1));
      for (let i = 0; i < n; i++) {
        const r = await miCmd(mi, 8000);
        if (!r.ok) return errText(`${mi} failed: ${r.msg}`);
        const stop = await waitStop(8000);
        if (!stop) return errText('guest did not stop after step');
      }
      const regs = await gdbConsole('info registers rip', 5000);
      const dis = await gdbConsole('x/4i $rip', 5000);
      return text(`${lastStop}\n${regs.output.trim()}\n${dis.output.trim()}`);
    }

    case 'finish': {
      await ensureStopped();
      const r = await miCmd('exec-finish', 15000);
      if (!r.ok) return errText('finish failed: ' + r.msg);
      const stop = await waitStop(15000);
      if (!stop) return errText('finish did not stop in time');
      const bt = await gdbConsole('bt 4', 5000);
      return text(`${stop}\n${bt.output.trim()}`);
    }

    case 'read_registers': {
      await ensureStopped();
      const regs = (args.regs && args.regs.length) ? args.regs : ['rip', 'rsp', 'rbp', 'rax', 'rbx', 'rcx', 'rdx', 'rsi', 'rdi', 'r8', 'r9', 'r10', 'r11', 'r12', 'r13', 'r14', 'r15'];
      const r = await gdbConsole(`info registers ${regs.join(' ')}`, 8000);
      return r.ok ? text(r.output.trim() || r.result) : errText(r.msg);
    }

    case 'read_memory': {
      await ensureStopped();
      await maybeDetectKreloc();
      const count = Math.max(1, Number(args.count || 8));
      const unit = args.unit || 'g';
      const format = args.format || 'x';
      const r = await gdbConsole(`x/${count}${unit}${format} ${relocAddr(args.addr)}`, 10000);
      return r.ok ? text(r.output.trim() || r.result) : errText(r.msg);
    }

    case 'write_memory': {
      await ensureStopped();
      await maybeDetectKreloc();
      const hex = String(args.bytes_hex).replace(/[^0-9a-fA-F]/g, '');
      if (hex.length % 2) return errText('bytes_hex must have an even number of hex digits');
      const addr = relocAddr(args.addr);
      const out = [];
      for (let i = 0; i < hex.length; i += 2) {
        const r = await gdbConsole(`set {unsigned char}(${addr}+${i / 2}) = 0x${hex.slice(i, i + 2)}`, 5000);
        if (!r.ok) return errText(`write at +${i / 2} failed: ${r.msg}`);
        out.push(`wrote 0x${hex.slice(i, i + 2)} to ${addr}+${i / 2}`);
      }
      return text(out.join('\n'));
    }

    case 'disassemble': {
      await ensureStopped().catch(() => {});
      await maybeDetectKreloc();
      if (args.symbol) {
        const r = await gdbConsole(`disassemble ${args.symbol}`, 10000);
        return r.ok ? text(r.output.trim()) : errText(r.msg);
      }
      const count = Math.max(1, Number(args.count || 16));
      const addr = relocAddr(args.start_addr || '$rip');
      const r = await gdbConsole(`x/${count}i ${addr}`, 10000);
      return r.ok ? text(r.output.trim()) : errText(r.msg);
    }

    case 'backtrace': {
      await ensureStopped();
      const depth = Math.max(1, Number(args.depth || 12));
      const r = await gdbConsole(`bt ${depth}`, 10000);
      return r.ok ? text(r.output.trim() || r.result) : errText(r.msg);
    }

    case 'jit_table': {
      await ensureStopped();
      await maybeDetectKreloc();
      const max = Math.max(1, Number(args.max_entries || 32));
      const py = `
import gdb
t = None
for name in ("crate::jit::JIT_FN_TABLE", "kernel::jit::JIT_FN_TABLE"):
    try:
        t = gdb.parse_and_eval(name)
        break
    except Exception:
        pass
if t is None:
    print("JIT_FN_TABLE not found")
else:
    n = min(len(t), ${max})
    for i in range(n):
        e = t[i]
        try:
            ptr = int(e["ptr"]) if e.type.code == gdb.TYPE_CODE_STRUCT else int(e)
            length = int(e["length"]) if e.type.code == gdb.TYPE_CODE_STRUCT else 0
        except Exception:
            ptr = -1; length = 0
        if ptr:
            print("slot[%d] ptr=0x%x len=%d" % (i, ptr, length))
`;
      const r = await gdbConsole('python\n' + py, 15000);
      const out = (r.output || '').trim();
      return r.ok && out ? text(out) : errText('jit_table read failed: ' + (r.msg || out || 'no output'));
    }

    case 'jit_stats': {
      await ensureStopped();
      await maybeDetectKreloc();
      const py = `
import gdb
names = ["crate::jit::JIT_FN_TABLE", "kernel::jit::JIT_FN_TABLE"]
counters = ["JIT_OOB_COUNT", "JIT_CALL_INDIRECT_COUNT", "JIT_CI_NO_JIT_COUNT",
            "JIT_MISS_COUNT", "JIT_MEM_LEN", "JIT_CURRENT_PAGES",
            "crate::jit::compile::JIT_REJECT_MULTIRET"]
for n in names + counters:
    for cand in (n, n.split("::")[-1]):
        try:
            v = gdb.parse_and_eval(cand)
            print("%s = %s" % (cand, v))
            break
        except Exception:
            pass
`;
      const r = await gdbConsole('python\n' + py, 15000);
      const out = (r.output || '').trim();
      return r.ok && out ? text(out) : errText('jit_stats read failed: ' + (r.msg || out || 'no output'));
    }

    case 'set_variable': {
      await ensureStopped();
      const r = await gdbConsole(String(args.statement), 8000);
      return r.ok ? text((r.output || r.result || 'ok').trim()) : errText(r.msg);
    }

    case 'print_symbol': {
      await ensureStopped();
      await maybeDetectKreloc();
      const r = await gdbConsole(`p ${args.expression}`, 10000);
      return r.ok ? text((r.output || r.result || '').trim()) : errText(r.msg);
    }

    case 'reloc': {
      if (args.offset_hex) {
        const v = BigInt(args.offset_hex);
        KRELOC = v;
        relocDetected = true;
        const r = await loadSymtab();
        return text(`reloc base set to 0x${KRELOC.toString(16)}; symtab reload: ${r.ok ? 'ok' : 'FAILED — ' + r.msg}`);
      }
      return text(`kernel reloc base: 0x${KRELOC.toString(16)}${relocDetected ? ' (detected from rip)' : ' (default)'}`);
    }

    case 'screenshot': {
      if (!monitorClient || monitorClient.destroyed) {
        return errText('QEMU monitor not connected — call qemu_start first');
      }
      const outPng = args.path
        ? path.resolve(String(args.path))
        : path.join(ROOT, 'target/x86_64-unknown-none/debug/screenshot.png');
      fs.mkdirSync(path.dirname(outPng), { recursive: true });
      // screendump always writes PPM; convert to PNG when ImageMagick exists.
      const ppm = outPng.replace(/\.(png|ppm)$/i, '') + '-raw.ppm';
      try { fs.unlinkSync(ppm); } catch {}
      const echo = await monitorCmd(`screendump ${ppm}`, 4000);
      // QEMU writes the file when it processes the command; poll briefly.
      const t0 = Date.now();
      while (!fs.existsSync(ppm) && Date.now() - t0 < 4000) {
        await new Promise((r) => setTimeout(r, 50));
      }
      if (!fs.existsSync(ppm)) {
        const tail = String(echo).replace(/\x1b\[[0-9;]*[A-Za-z]/g, '').trim();
        return errText(`screendump produced no file (monitor: ${tail.slice(-120)})`);
      }
      let finalPath = ppm;
      let convErr = null;
      try {
        execFileSync('convert', [ppm, outPng], { stdio: 'pipe' });
        finalPath = outPng;
      } catch (e) {
        convErr = e.message;
      }
      const stat = fs.statSync(finalPath);
      const lines = [`screenshot saved: ${finalPath} (${(stat.size / 1024).toFixed(0)} KiB)`];
      if (convErr) lines.push(`note: PPM->PNG conversion failed (${convErr.split('\n')[0]}); kept raw PPM`);
      const content = [{ type: 'text', text: lines.join('\n') }];
      if (/\.png$/i.test(finalPath)) {
        content.push({
          type: 'image',
          data: fs.readFileSync(finalPath).toString('base64'),
          mimeType: 'image/png',
        });
      }
      return { content };
    }

    case 'mouse_move': {
      const dx = Math.trunc(Number(args.dx || 0));
      const dy = Math.trunc(Number(args.dy || 0));
      const repeat = Math.max(1, Math.trunc(Number(args.repeat || 1)));
      if (!qmpClient || qmpClient.destroyed) return errText('QMP not connected — call qemu_start first');
      const events = [];
      if (dx !== 0) events.push({ type: 'rel', data: { axis: 'x', value: dx } });
      if (dy !== 0) events.push({ type: 'rel', data: { axis: 'y', value: dy } });
      if (!events.length) return errText('dx and dy are both 0 — nothing to send');
      for (let i = 0; i < repeat; i++) {
        const r = await qmpExec({ execute: 'input-send-event', arguments: { events } });
        if (r.error) return errText(`input-send-event failed: ${JSON.stringify(r.error)}`);
        if (i + 1 < repeat) await new Promise((res) => setTimeout(res, 60));
      }
      return text(`mouse moved by (${dx}, ${dy})${repeat > 1 ? ` ×${repeat}` : ''} — guest should show new packets`);
    }

    case 'mouse_button': {
      const button = args.button || 'left';
      const down = args.down !== false;
      if (!qmpClient || qmpClient.destroyed) return errText('QMP not connected — call qemu_start first');
      const r = await qmpExec({
        execute: 'input-send-event',
        arguments: { events: [{ type: 'btn', data: { button, down } }] },
      });
      if (r.error) return errText(`input-send-event failed: ${JSON.stringify(r.error)}`);
      return text(`mouse ${button} ${down ? 'pressed' : 'released'}`);
    }

    case 'key_send': {
      if (!qmpClient || qmpClient.destroyed) return errText('QMP not connected — call qemu_start first');
      let key;
      if (args.keycode != null) key = { type: 'number', data: Math.trunc(Number(args.keycode)) };
      else if (args.key) key = { type: 'qcode', data: String(args.key) };
      else return errText('provide either key (qcode name) or keycode (evdev number)');
      const sendEdge = async (d) => {
        const r = await qmpExec({
          execute: 'input-send-event',
          arguments: { events: [{ type: 'key', data: { key, down: d } }] },
        });
        return r.error ? errText(`input-send-event failed: ${JSON.stringify(r.error)}`) : null;
      };
      // An explicit boolean `down` sends a single press-or-release edge
      // (hold / release) — for modifier keys held across other events.
      // Otherwise the default is a *tap* (press then release), which is what
      // "type this key" means; a bare press with no release would leave the
      // key latched in the guest's keyboard buffer.  `repeat` > 1 sends that
      // many taps, 60 ms apart.
      if (typeof args.down === 'boolean') {
        const e = await sendEdge(args.down);
        if (e) return e;
        return text(`key ${JSON.stringify(key)} ${args.down ? 'pressed (held)' : 'released'}`);
      }
      const repeat = Math.max(1, Math.trunc(Number(args.repeat || 1)));
      for (let i = 0; i < repeat; i++) {
        let e = await sendEdge(true);
        if (e) return e;
        e = await sendEdge(false);
        if (e) return e;
        if (i + 1 < repeat) await new Promise((res) => setTimeout(res, 60));
      }
      return text(`key ${JSON.stringify(key)} tapped${repeat > 1 ? ` ×${repeat}` : ''}`);
    }

    case 'qmp_cmd': {
      if (!qmpClient || qmpClient.destroyed) return errText('QMP not connected — call qemu_start first');
      const cmdName = String(args.command);
      if (cmdName === 'quit') return errText('"quit" is blocked — use qemu_stop');
      const cmd = { execute: cmdName };
      if (args.arguments && typeof args.arguments === 'object') cmd.arguments = args.arguments;
      const r = await qmpExec(cmd, 10000);
      return text(JSON.stringify(r, null, 2));
    }

    case 'audio_analysis': {
      const p = args.path || AUDIO_WAV;
      if (!p) return errText('no WAV configured — set MCP_QEMU_AUDIO_WAV when starting QEMU, or pass path=');
      if (!fs.existsSync(p)) return errText(`no such WAV: ${p} (is MCP_QEMU_AUDIO_WAV set and QEMU started?)`);
      let out = analyzeWavFile(p);
      if (qemuProc && !qemuProc.killed) out += '\n(note: QEMU still running — the wav may be incomplete; qemu_stop flushes it)';
      return text(out);
    }

    case 'hmp': {
      if (!monitorClient || monitorClient.destroyed) return errText('no monitor client — call qemu_start first');
      const t = Number(args.timeout_ms);
      const out = await monitorCmd(String(args.command), Number.isFinite(t) && t > 0 ? t : 4000);
      return text(out.trim() || '(no monitor output)');
    }

    case 'guest_reset': {
      if (!qmpClient || qmpClient.destroyed) return errText('QMP not connected — call qemu_start first');
      const r = await qmpExec({ execute: 'system_reset' }, 5000);
      return text(`system_reset issued (${JSON.stringify(r)}) — guest rebooting; serial/monitor/QMP/GDB stay attached`);
    }

    case 'serial_grep': {
      let re;
      try { re = new RegExp(String(args.pattern), args.ignore_case ? 'i' : ''); }
      catch (e) { return errText(`bad pattern: ${e.message}`); }
      const lines = serialLogBuf.split('\n').filter((l) => re.test(l));
      if (!lines.length) return text(`(no pending line matches /${args.pattern}/)`);
      return text(lines.join('\n'));
    }

    case 'serial_wait': {
      let re;
      try { re = new RegExp(String(args.pattern), args.ignore_case ? 'i' : ''); }
      catch (e) { return errText(`bad pattern: ${e.message}`); }
      const t0 = Date.now();
      const timeout = Number(args.timeout_ms) > 0 ? Number(args.timeout_ms) : 10000;
      while (Date.now() - t0 < timeout) {
        const lines = serialLogBuf.split('\n');
        const idx = lines.findIndex((l) => re.test(l));
        if (idx >= 0) {
          const ctx = lines.slice(Math.max(0, idx - 2), idx + 3).join('\n');
          return text(`matched /${args.pattern}/ after ${Date.now() - t0}ms:\n${ctx}`);
        }
        await new Promise((r) => setTimeout(r, 100));
      }
      return text(`TIMEOUT after ${timeout}ms waiting for /${args.pattern}/; pending tail:\n` + serialLogBuf.slice(-500));
    }

    default:
      return errText(`unknown tool: ${name}`);
  }
}

// ── Server wiring ──────────────────────────────────────────────────────────────

const server = new Server(
  { name: 'mcp-qemu', version: '2.0.0' },
  { capabilities: { tools: {} } },
);

server.setRequestHandler(ListToolsRequestSchema, async () => ({ tools: TOOLS }));

server.setRequestHandler(CallToolRequestSchema, async (req) => {
  const { name, arguments: args } = req.params;
  try {
    return await callTool(name, args || {});
  } catch (e) {
    return errText(e && e.message ? e.message : String(e));
  }
});

async function main() {
  const transport = new StdioServerTransport();
  await server.connect(transport);
  process.stderr.write('mcp-qemu v2.0.0 ready (persistent GDB/MI session)\n');
}

function cleanup() {
  try { stopQemu(); } catch {}
  process.exit(0);
}
process.on('SIGINT', cleanup);
process.on('SIGTERM', cleanup);
process.on('exit', () => {
  try { if (gdbProc) gdbProc.kill('SIGKILL'); } catch {}
  try { if (serialClient) serialClient.destroy(); } catch {}
  try { if (monitorClient) monitorClient.destroy(); } catch {}
  closeQmp();
  try { fs.unlinkSync(SERIAL_SOCK); } catch {}
  try { fs.unlinkSync(MON_SOCK); } catch {}
  try { fs.unlinkSync(QMP_SOCK); } catch {}
});

main().catch((e) => {
  process.stderr.write(`mcp-qemu fatal: ${e && e.stack ? e.stack : e}\n`);
  process.exit(1);
});
