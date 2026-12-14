mod common;

use std::time::Duration;
use expectrl::{spawn, Regex, Error, Session, Captures};
use serial_test::serial;
use std::path::PathBuf;
use std::sync::Mutex;
use once_cell::sync::Lazy;
use std::process::Command;

struct QemuTestHarness {
    session: Session,
}

impl QemuTestHarness {
    fn new() -> Result<Self, Error> {
        Ok(Self {
            session: setup_qemu_session()?,
        })
    }
    
    fn send_line(&mut self, line: &str) -> Result<(), Error> {
        Ok(self.session.send_line(line)?)
    }
    
    fn expect_literal(&mut self, pattern: &str) -> Result<Captures, Error> {
        // Escape regex special characters
        let escaped = regex::escape(pattern);
        println!("escaped regex: {}", escaped);
        match self.session.expect(Regex(&escaped)) {
            Ok(captures) => Ok(captures),
            Err(e) => {
                if let Ok(captures) = self.session.expect(Regex(".*")) {
                    eprintln!("Partial output before timeout: {}", String::from_utf8_lossy(&captures.as_bytes()));
                    // eprintln!("Partial output before timeout: {}", hex_dump(captures.as_bytes()));
                }
                Err(e)
            }
        }
    }

    /// Expect a raw regex and return its captures (for numeric fields).
    fn expect_capture(&mut self, pattern: &str) -> Result<Captures, Error> {
        match self.session.expect(Regex(pattern)) {
            Ok(captures) => Ok(captures),
            Err(e) => {
                if let Ok(captures) = self.session.expect(Regex(".*")) {
                    eprintln!("Partial output before timeout: {}", String::from_utf8_lossy(&captures.as_bytes()));
                }
                Err(e)
            }
        }
    }
    
    // fn expect_regex(&mut self, pattern: &str) -> Result<Captures, Error> {
    //     match self.session.expect(Regex(pattern)) {
    //         Ok(captures) => Ok(captures),
    //         Err(e) => {
    //             if let Ok(captures) = self.session.expect(Regex(".*")) {
    //                 eprintln!("Partial output before timeout: {}", String::from_utf8_lossy(&captures.as_bytes()));
    //             }
    //             Err(e)
    //         }
    //     }
    // }
}


fn hex_dump(data: &[u8]) -> String {
    data.iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                format!("{} ({:02x})", b as char, b)
            } else {
                format!("[0x{:02x}]", b)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// expectrl `Captures` elements are `&[u8]` — decode capture group `i`.
fn cap_str(caps: &Captures, i: usize) -> String {
    String::from_utf8_lossy(&caps[i]).into_owned()
}

// Use OnceCell for the harness
static QEMU_SESSION: Lazy<Mutex<Option<QemuTestHarness>>> = Lazy::new(|| Mutex::new(None));

fn get_harness() -> Result<std::sync::MutexGuard<'static, Option<QemuTestHarness>>, Error> {
    let mut guard = QEMU_SESSION.lock().unwrap();
    
    if guard.is_none() {
        *guard = Some(QemuTestHarness::new()?);
    }
    
    Ok(guard)
}


fn setup_qemu_session() -> Result<Session, Error> {
    let root_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    
    let script_path = root_dir.join("tools/run-qemu.sh");
    let cmd = format!("{} headless", script_path.display());
    let mut session = spawn(&cmd)?;

    // Generous on purpose: under TCG (no KVM) boot to shell prompt can take
    // a minute or more.  On KVM the expect returns as soon as the pattern
    // matches, so the ceiling costs nothing there.
    session.set_expect_timeout(Some(Duration::from_secs(180)));
    // Wait for initial prompt
    session.expect(Regex("Type 'help' for commands."))?;
    match session.expect(Regex("> ")) {
        Ok(_captures) => {
            return Ok(session);
        },
        Err(e) => {
            // Try to get whatever output was produced - use expect_before with a timeout
            if let Ok(captures) = session.expect(Regex(".*")) {
                // eprintln!("Partial output before timeout: {}", String::from_utf8_lossy(&captures.as_bytes()));
                eprintln!("Partial output before timeout: {}", hex_dump(captures.as_bytes()));

            }
            return Err(e);
        }
    }
}

#[test]
#[serial]
fn qemu_test_hello() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();
    
    harness.send_line("hello")?;
    harness.expect_literal("hello")?;
    harness.expect_literal("[jit] compiled 1/1 functions")?;
    harness.expect_literal("task 0 spawned: hello.wasm")?;
    harness.expect_literal("Hello from WASM!")?;
    harness.expect_literal("[task 0] done")?;
    harness.expect_literal("> ")?;
    Ok(())
}

/// E1 Sprint 1 — the JIT's silent-`return 0` bug class.
///
/// Each `trap_*` module must print an `error: …` line and end the task.  Before
/// the fix every one of them silently returned 0 and the task carried on: that
/// is what made gb-wasm diverge (four rejected functions returning bogus
/// values) and left DOOM at -O0 with 212 of 617 results fabricated.  The
/// indirect case was worse than silent — `jit_call_indirect_dispatch` set
/// `JIT_YIELDED`, so the engine resumed the task, which re-ran the identical
/// failing call and yielded again: an infinite loop with no error line.
///
/// `div_edge.wasm` is the companion that must **not** trap: `INT_MIN / -1`
/// reached a bare `idiv`, which raises #DE — a guest crash, not a trap.
///
/// Assertions are on kernel output only, never on the command echo: the shell
/// redraws its line editor character by character, so the echoed command is not
/// a contiguous string in the serial stream.
#[test]
#[serial]
fn qemu_test_jit_traps() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    // ── the original Sprint-F trap regression still works ────────────────────
    harness.send_line("run trap.wasm")?;
    harness.expect_literal("error: unreachable executed")?;
    harness.expect_literal("> ")?;

    // ── zero divisor, both widths (the guards are distinct emit sites) ───────
    harness.send_line("run trap_div.wasm")?;
    harness.expect_literal("[jit] compiled 1/1 functions")?;
    harness.expect_literal("error: integer divide by zero")?;
    harness.expect_literal("> ")?;

    harness.send_line("run trap_div_i64.wasm")?;
    harness.expect_literal("error: integer divide by zero")?;
    harness.expect_literal("> ")?;

    // ── out of bounds: load and store, and the trap names the address ────────
    harness.send_line("run trap_oob.wasm")?;
    harness.expect_literal("[jit] trap: memory access out of bounds (ea=0x20000)")?;
    harness.expect_literal("error: memory access out of bounds")?;
    harness.expect_literal("> ")?;

    harness.send_line("run trap_oob_store.wasm")?;
    harness.expect_literal("error: memory access out of bounds")?;
    harness.expect_literal("> ")?;

    // ── a call into an empty JIT_FN_TABLE slot: direct, then indirect ────────
    // `0xFC` sub 0x10 is `table.size`, which the JIT's 0xFC handler does not
    // decode (only sub 0–7, 9, 10, 11) — so the callee is rejected and its slot
    // stays empty.  Table ops are not on any roadmap, so this rejection is
    // stable and the test cannot silently stop testing the hole.
    harness.send_line("run trap_uncompiled.wasm")?;
    harness.expect_literal("[jit] fn abs=0 REJECTED at ip=0 op=0xFC")?;
    harness.expect_literal("[jit] compiled 1/2 functions")?;
    harness.expect_literal(
        "[jit] trap: call to uncompiled fn abs=0 (rejected at load)",
    )?;
    harness.expect_literal(
        "error: call to a function the JIT rejected (uncompiled slot)",
    )?;
    harness.expect_literal("> ")?;

    // `in_table=true` is the dangerous case: the rejected function really is
    // referenced, so the empty slot is reachable.  The element segment is what
    // makes `table_size` non-zero — a bare `(table 1 funcref)` leaves it 0 and
    // the dispatch traps as a null entry instead, testing the wrong path.
    harness.send_line("run trap_indirect.wasm")?;
    harness.expect_literal("[jit] compiled 1/2 functions")?;
    harness.expect_literal("table_size=1")?;
    harness.expect_literal(
        "[jit] indirect call: abs=0 not dispatchable (jit=0, host=0)",
    )?;
    harness.expect_literal(
        "error: call to a function the JIT rejected (uncompiled slot)",
    )?;
    harness.expect_literal("> ")?;

    // ── the companion that must NOT trap ─────────────────────────────────────
    harness.send_line("run div_edge.wasm")?;
    harness.expect_literal("[jit] compiled 1/1 functions")?;
    // i32::MIN/-1, i32::MIN%-1, i64::MIN/-1, i64::MIN%-1, then the ordinary
    // cases.  The first line #DE'd the guest before the fix.
    harness.expect_literal("-2147483648")?;
    harness.expect_literal("0")?;
    harness.expect_literal("-9223372036854775808")?;
    harness.expect_literal("0")?;
    harness.expect_literal("3")?;
    harness.expect_literal("-1")?;
    harness.expect_literal("1073741824")?;
    harness.expect_literal("142857142857")?;
    harness.expect_literal("> ")?;

    Ok(())
}

#[test]
#[serial]
fn qemu_test_f32() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    // ── E1 Sprint 2: the JIT's f32 coverage ──────────────────────────────────
    // `f32.wasm` prints one decimal line per case between two sentinels.  The
    // sentinels matter: the `[jit] compiled 48/48` banner and the shell prompt
    // both contain digits, so without them a result line and a log line are
    // indistinguishable.
    //
    // Every value is checked against `common::f32_expected` — the *same* table
    // the host-side interpreter test (`f32_ops.rs`) uses, whose expectations are
    // written as plain Rust `f32`/`f64` expressions rather than derived from
    // either implementation.  Interpreter == table (host test) and JIT == table
    // (this test) together give "JIT == interpreter", the epic's criterion.
    harness.send_line("run f32.wasm")?;
    harness.expect_literal("[jit] compiled")?;
    harness.expect_literal("F32 BEGIN")?;

    // One whole number per match.  The trailing `\n` is what makes that true —
    // without it, a chunk boundary landing mid-number would let `\d+` match a
    // fragment.  The *leading* newline must NOT be anchored or consumed: after
    // `F32 BEGIN` the stream is line-aligned, and `\n(-?\d+)\n` would eat the
    // delimiter that starts the next line, skipping every alternate result.
    // `f32_result_lines_parse` below pins this down.
    for (idx, desc, want) in common::f32_expected() {
        let caps = harness.expect_capture(r"(-?\d+)\n")?;
        let got: i64 = cap_str(&caps, 1)
            .trim()
            .parse()
            .unwrap_or_else(|e| panic!("case {idx} ({desc}): not a number: {e}"));
        assert_eq!(got, want, "case {idx} ({desc}): JIT disagrees with the table");
    }

    harness.expect_literal("F32 END")?;
    harness.expect_literal("> ")?;

    Ok(())
}

/// E1 Sprint 4 (item 1.15): the JIT opcode-coverage regression.
///
/// Known-good modules must compile **N/N with zero rejects**.  A rejected
/// function leaves an empty `JIT_FN_TABLE` slot — the silent-hole class that
/// made gb-wasm diverge and DOOM bogus — so a coverage module that loses one
/// function fails here instead of showing up as a behaviour change somewhere
/// else.  The banner is the assertion: `compiled n/m` with `n < m` means
/// `m - n` rejections, and the `[jit] reject stats:` line that follows names
/// the opcode.  `want: Some(_)` pins the absolute count for the modules whose
/// full-compile count is ground truth (observed under KVM); `None` modules
/// only assert self-consistency (`n == m`).
#[test]
#[serial]
fn qemu_test_jit_coverage() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    for (name, want) in [
        ("hello.wasm", Some(1)),
        ("fib.wasm", Some(2)),
        ("f32.wasm", None),
        ("div_edge.wasm", None),
        ("counter.wasm", None),
    ] {
        harness.send_line(&format!("run {}", name))?;
        let caps = harness.expect_capture(r"\[jit\] compiled (\d+)/(\d+) functions")?;
        let n: usize = cap_str(&caps, 1).parse().expect("compiled count is numeric");
        let m: usize = cap_str(&caps, 2).parse().expect("total count is numeric");
        assert_eq!(n, m, "{}: {} of {} functions were rejected", name, m - n, m);
        if let Some(w) = want {
            assert_eq!(n, w, "{}: compiled count changed from the ground truth", name);
        }
        harness.expect_literal("> ")?;
    }

    Ok(())
}

/// Pure parsing check for `qemu_test_f32`'s line matcher — no QEMU involved.
///
/// The pattern has to (a) take a whole number rather than a fragment, (b) not
/// consume the newline that *starts* the next line, and (c) handle negatives.
/// A leading `\n` anchor fails (b): it eats the delimiter and skips every
/// alternate result.  That is not hypothetical — the first version of
/// `qemu_test_f32` used `\n(-?\d+)\n` and would have compared the wrong numbers.
#[test]
fn f32_result_lines_parse() {
    let stream = "F32 BEGIN\n1\n0\n1\n0\n-4613937818241073152\n1073741824\nF32 END\n";

    let re = regex::Regex::new(r"(-?\d+)\n").unwrap();
    let got: Vec<i64> = re
        .captures_iter(stream)
        .map(|c| c[1].parse::<i64>().expect("numeric capture"))
        .collect();
    assert_eq!(got, vec![1, 0, 1, 0, -4613937818241073152, 1073741824]);

    // And the leading-anchor form really does lose lines, so the comment is not
    // superstition.
    let bad = regex::Regex::new(r"\n(-?\d+)\n").unwrap();
    let bad_got: Vec<String> = bad.captures_iter(stream).map(|c| c[1].to_owned()).collect();
    assert_eq!(bad_got.len(), 3, "the leading-anchor form skips alternate lines");
}

#[test]
#[serial]
fn qemu_test_arith() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    harness.send_line("arith 5")?;
    harness.expect_literal("arith 5")?;
    harness.expect_literal("[jit] compiled 5/5 functions")?;
    harness.expect_literal("task 0 spawned: arith.wasm")?;
    harness.expect_literal("15")?;
    harness.expect_literal("22")?;
    harness.expect_literal("336")?;
    harness.expect_literal("42")?;
    harness.expect_literal("[task 0] done")?;
    harness.expect_literal("> ")?;
    Ok(())
}

#[test]
#[serial]
fn qemu_test_collatz() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    harness.send_line("collatz 10")?;
    harness.expect_literal("collatz 10")?;
    harness.expect_literal("[jit] compiled 1/1 functions")?;
    harness.expect_literal("task 0 spawned: collatz.wasm")?;
    harness.expect_literal("Collatz sequence:")?;
    harness.expect_literal("10\r\r\n5\r\r\n16\r\r\n8\r\r\n4\r\r\n2\r\r\n1")?;
    harness.expect_literal("[task 0] done")?;
    harness.expect_literal("> ")?;
    Ok(())
}

#[test]
#[serial]
fn qemu_test_counter() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    harness.send_line("counter")?;
    harness.expect_literal("counter")?;
    harness.expect_literal("[jit] compiled 1/1 functions")?;
    harness.expect_literal("task 0 spawned: counter.wasm")?;
    harness.expect_literal("counter: 1")?;
    harness.expect_literal("counter: 2")?;
    harness.expect_literal("counter: 3")?;
    harness.expect_literal("counter: 4")?;
    harness.expect_literal("counter: 5")?;
    harness.expect_literal("[task 0] done")?;
    harness.expect_literal("> ")?;
    Ok(())
}

#[test]
#[serial]
fn qemu_test_fib_small_values() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    harness.send_line("fib 10")?;
    harness.expect_literal("fib 10")?;
    harness.expect_literal("[jit] compiled 2/2 functions")?;
    harness.expect_literal("task 0 spawned: fib.wasm")?;
    harness.expect_literal("55")?;
    harness.expect_literal("[task 0] done")?;
    harness.expect_literal("> ")?;
    Ok(())
}

#[test]
#[serial]
fn qemu_test_fib_larger_values() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    harness.send_line("fib 30")?;
    harness.expect_literal("fib 30")?;
    harness.expect_literal("[jit] compiled 2/2 functions")?;
    harness.expect_literal("task 0 spawned: fib.wasm")?;
    harness.expect_literal("832040")?;
    harness.expect_literal("[task 0] done")?;
    harness.expect_literal("> ")?;
    Ok(())
}

#[test]
#[serial]
fn qemu_test_primes() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    harness.send_line("primes")?;
    harness.expect_literal("primes")?;
    harness.expect_literal("[jit] compiled 2/2 functions")?;
    harness.expect_literal("task 0 spawned: primes.wasm")?;
    harness.expect_literal("Primes up to 50: 2 3 5 7 11 13 17 19 23 29 31 37 41 43 47")?;
    harness.expect_literal("[task 0] done")?;
    harness.expect_literal("> ")?;
    Ok(())
}



#[test]
#[serial]
fn qemu_test_httpd() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    harness.send_line("httpd")?;
    harness.expect_literal("httpd")?;
    harness.expect_literal("[jit] compiled 1/1 functions")?;
    harness.expect_literal("task 0 spawned: httpd.wasm")?;
    harness.expect_literal("[httpd] listening on :8080")?;

    let output = Command::new("curl")
        .arg("-L")
        .arg("http://127.0.0.1:8080")
        .output()
        .expect("curl could not be executed");

    println!("status: {}", output.status);
    println!("stdout: {}", String::from_utf8_lossy(&output.stdout));

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "Hello from WASM-First OS!\n");

    harness.send_line("task-kill 0")?;
    harness.expect_literal("task 0 killed")?;
    harness.expect_literal("> ")?;
    Ok(())
}

// ── WM epic Sprint 0: PS/2 mouse driver E2E ─────────────────────────────────
//
// Exercises the injection path end-to-end: shell `mouse <dx> <dy> <btn>` →
// `mouse::inject` FIFO → `pump()` (sole reader of 0x60) → cursor state →
// `env`-adjacent `mouse_state`-style readout via the `mouse` command.
// Hardware IRQ12 attribution can't fire under `-display none` (no pointer
// input), so `irqs` stays 0 here; the real-mouse path is verified manually
// in `run-qemu.sh debug` mode (see docs/wm_work.md).

#[test]
#[serial]
fn qemu_test_mouse_inject() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    // State line format:
    // mouse: x={} y={} buttons={} packets={} irqs={} bad={} drops={}
    let state_re = r"mouse: x=(\d+) y=(\d+) buttons=(\d+) packets=(\d+) irqs=(\d+) bad=(\d+) drops=(\d+)";

    harness.send_line("mouse")?;
    let caps = harness.expect_capture(state_re)?;
    let x0: i32 = cap_str(&caps, 1).parse().unwrap();
    let y0: i32 = cap_str(&caps, 2).parse().unwrap();
    let packets0: u32 = cap_str(&caps, 4).parse().unwrap();
    let bad0: u32 = cap_str(&caps, 6).parse().unwrap();

    // Inject +10 / -7: the cursor must move exactly that far (init centres
    // it, so both coordinates are mid-screen and far from the clamp edges).
    harness.send_line("mouse 10 -7 0")?;
    harness.expect_literal("mouse: injected dx=10 dy=-7 buttons=0")?;
    harness.send_line("mouse")?;
    let caps = harness.expect_capture(state_re)?;
    let x1: i32 = cap_str(&caps, 1).parse().unwrap();
    let y1: i32 = cap_str(&caps, 2).parse().unwrap();
    let packets1: u32 = cap_str(&caps, 4).parse().unwrap();
    let bad1: u32 = cap_str(&caps, 6).parse().unwrap();

    assert_eq!(x1, x0 + 10, "cursor x did not advance by +10");
    assert_eq!(y1, y0 - 7, "cursor y did not advance by -7");
    assert_eq!(packets1, packets0 + 1, "packet counter did not advance");
    assert_eq!(bad1, bad0, "mis-assembled packet count changed");

    // Button mask: inject a middle-button press (4), read it back.
    harness.send_line("mouse 0 0 4")?;
    harness.expect_literal("mouse: injected dx=0 dy=0 buttons=4")?;
    harness.send_line("mouse")?;
    let caps = harness.expect_capture(state_re)?;
    assert_eq!(cap_str(&caps, 3), "4", "button mask not tracked");

    // Large deltas: the shell clamps args to i8 and the cursor clamps to the
    // screen edge, so the position must move right/down or sit pinned at an
    // edge — never wrap or jump backwards.  (clamp_pos edge behaviour itself
    // is unit-tested host-side; screen size is environment-dependent here.)
    harness.send_line("mouse 127 127 0")?;
    harness.expect_literal("mouse: injected dx=127 dy=127 buttons=0")?;
    harness.send_line("mouse 127 127 0")?;
    harness.expect_literal("mouse: injected dx=127 dy=127 buttons=0")?;
    harness.send_line("mouse")?;
    let caps = harness.expect_capture(state_re)?;
    let x2: i32 = cap_str(&caps, 1).parse().unwrap();
    let y2: i32 = cap_str(&caps, 2).parse().unwrap();
    let bad2: u32 = cap_str(&caps, 6).parse().unwrap();
    assert!(x2 >= x1, "cursor x went backwards on large delta");
    assert!(y2 >= y1, "cursor y went backwards on large delta");
    assert_eq!(bad2, bad1, "large-delta injection mis-assembled");

    // Note: this test drives the shell over *serial*, which bypasses PS/2 —
    // the PS/2 keyboard path through the demux is pinned by the host-side
    // keyboard unit tests and with a real keyboard in debug mode.
    harness.expect_literal("> ")?;
    Ok(())
}

// ── IPC epic Sprint 2: inter-task RPC E2E ─────────────────────────────────────
//
// Drives the full `ipc.call` matrix through a live shell session with
// `ipc_srv` (math service; `2` = hang mode) and `ipc_cli`:
//   1. happy path — five round trips through the live service
//   2. fast-path errors — unknown callee (-1), self (-2), argc (-7),
//      bad pointer (-6)
//   3. timeout (-3) — hang-mode server, the 5 s deadline expires; while the
//      client is blocked, `ipc dump` shows the live mailbox + blocked record
//   4. callee death (-4) — `task-kill` mid-call unblocks the client
//   5. cancellation (E7 Sprint 2) — a timeout **withdraws** the request, so
//      `ipc dump` during the sleep shows the mailbox *idle* rather than a stale
//      head, and a live resubmit is accepted instead of rejected -5 busy.  (The
//      resubmit then times out again, -3, along with the hang-mode server.)
//   6. cycle guard (-9) — `ipc_cli 4` blocks calling `ipc_cycle.wasm`, which
//      calls back into it while it is blocked; the kernel rejects the callback
//      at block time instead of deadlocking both sides.  E7 item 7.7 — this
//      previously had host-side unit tests only.

#[test]
#[serial]
fn qemu_test_ipc() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    let spawn_srv = r"task (\d+) spawned: ipc_srv\.wasm";
    let spawn_cli = r"task (\d+) spawned: ipc_cli\.wasm";
    let killed    = r"task (\d+) killed";
    // The whole `ipc dump` block, prompt-terminated; slot order isn't fixed
    // (whoever gets the lower pool slot prints first), so capture and
    // substring-assert instead of expecting line-by-line.  Anchors: the
    // "ipc:" header, and the line editor's prompt "\r\x1b[0K> "
    // (command_line_editor.rs).  No newline assumptions — the serial driver
    // emits "\r\n" and the test PTY's ONLCR doubles the CR ("\r\r\n").
    let dump_re   = r"(?s)(ipc:.*?\x1b\[0K> )";

    // Let a just-spawned task actually run before the shell's next command
    // inspects or kills state that depends on it: the scheduler's shell turn
    // precedes the task step, so an immediate follow-up command could be
    // processed before the task's first instruction.
    let settle = || std::thread::sleep(Duration::from_millis(250));

    let num = |s: &str| -> usize { s.parse().unwrap() };

    // ── 1. Happy path ─────────────────────────────────────────────────────────
    harness.send_line("ipc_srv")?;
    let srv = num(&cap_str(&harness.expect_capture(spawn_srv)?, 1));
    harness.send_line("ipc_cli")?;
    harness.expect_capture(spawn_cli)?;
    harness.expect_literal("IPC_CLI add = 7")?;
    harness.expect_literal("IPC_CLI sub = 5")?;
    harness.expect_literal("IPC_CLI mul = 42")?;
    harness.expect_literal("IPC_CLI fib(10) = 55")?;
    harness.expect_literal("IPC_CLI fib(20) = 6765")?;
    harness.expect_literal("IPC_CLI OK")?;

    // ── 2. Fast-path errors (no server cooperation needed) ────────────────────
    harness.send_line("ipc_cli 1")?;
    harness.expect_literal("IPC_CLI unknown = -1")?;
    harness.expect_literal("IPC_CLI self = -2")?;
    harness.expect_literal("IPC_CLI argc = -7")?;
    harness.expect_literal("IPC_CLI badptr = -6")?;
    harness.expect_literal("IPC_CLI ERRORS OK")?;

    // ── 3. Timeout (-3) + live `ipc dump` while blocked ───────────────────────
    harness.send_line(&format!("task-kill {}", srv))?;
    assert_eq!(num(&cap_str(&harness.expect_capture(killed)?, 1)), srv);
    harness.send_line("ipc_srv 2")?;                       // hang mode
    let srv2 = num(&cap_str(&harness.expect_capture(spawn_srv)?, 1));
    harness.send_line("ipc_cli 2")?;
    let cli2 = num(&cap_str(&harness.expect_capture(spawn_cli)?, 1));
    settle();  // let the client block before the dump inspects it

    harness.send_line("ipc dump")?;
    let dump = cap_str(&harness.expect_capture(dump_re)?, 1);
    assert!(dump.contains(&format!("slot {} (ipc_srv.wasm):", srv2)), "dump:\n{}", dump);
    assert!(dump.contains(&format!("mailbox: 1 queued, head from slot {} - func \"add\", argc 2 3 4", cli2)), "dump:\n{}", dump);
    assert!(dump.contains(&format!("blocked: waiting on slot {},", srv2)), "dump:\n{}", dump);

    harness.expect_literal("IPC_CLI timeout = -3")?;       // 5 s deadline
    harness.expect_literal("IPC_CLI status = -3")?;
    harness.expect_literal("IPC_CLI TIMEOUT OK")?;

    // ── 4. Callee death (-4): kill the hang server mid-call ───────────────────
    // (The timeout left a stale request in srv2's mailbox; the kill sweeps
    // it — covered by unit tests, not re-asserted here.)
    harness.send_line(&format!("task-kill {}", srv2))?;
    assert_eq!(num(&cap_str(&harness.expect_capture(killed)?, 1)), srv2);
    harness.send_line("ipc_srv 2")?;
    let srv3 = num(&cap_str(&harness.expect_capture(spawn_srv)?, 1));
    harness.send_line("ipc_cli 2")?;
    harness.expect_capture(spawn_cli)?;
    settle();  // client blocks; then kill inside the 5 s window
    harness.send_line(&format!("task-kill {}", srv3))?;
    harness.expect_literal("IPC_CLI timeout = -4")?;
    harness.expect_literal("IPC_CLI status = -4")?;
    harness.expect_literal("IPC_CLI TIMEOUT OK")?;

    // ── 5. Cancellation (E7 Sprint 2): a timeout withdraws the request ────────
    // (srv3 died in phase 4; the queue is empty again.)
    harness.send_line("ipc_srv 2")?;
    let srv4 = num(&cap_str(&harness.expect_capture(spawn_srv)?, 1));
    harness.send_line("ipc_cli 3")?;                       // timeout-then-retry mode
    let cli4 = num(&cap_str(&harness.expect_capture(spawn_cli)?, 1));
    harness.expect_literal("IPC_CLI timeout = -3")?;      // call #1: deadline expired

    // While the client sleeps (its 2 s window), srv4's queue must be **empty**:
    // the timed-out request was withdrawn, not left to occupy a slot.  Before
    // E7 Sprint 2 it sat here until served or the caller died.
    harness.send_line("ipc dump")?;
    let dump = cap_str(&harness.expect_capture(dump_re)?, 1);
    assert!(dump.contains(&format!("slot {} (ipc_srv.wasm):", srv4)), "dump:\n{}", dump);
    assert!(dump.contains("mailbox: idle"), "expected the withdrawn request gone:\n{}", dump);
    assert!(!dump.contains(&format!("head from slot {}", cli4)), "stale request survived:\n{}", dump);

    // Call #2, client still alive: **accepted** — not rejected -5 — and it
    // times out along with the server, which never answers.
    harness.expect_literal("IPC_CLI retry = -3")?;
    harness.expect_literal("IPC_CLI status = -3")?;
    harness.expect_literal("IPC_CLI RETRY OK")?;

    // ── 6. Two callers, one callee (E7 Sprint 1's headline) ───────────────────
    // Both block on the hang server at once, so the mailbox reads depth 2.
    // Before the queue the second caller was rejected -5 on every call.
    harness.send_line(&format!("task-kill {}", srv4))?;
    assert_eq!(num(&cap_str(&harness.expect_capture(killed)?, 1)), srv4);
    harness.send_line("ipc_srv 2")?;
    let srv5 = num(&cap_str(&harness.expect_capture(spawn_srv)?, 1));
    harness.send_line("ipc_cli 2")?;                      // caller A
    let cli_a = num(&cap_str(&harness.expect_capture(spawn_cli)?, 1));
    harness.send_line("ipc_cli 2")?;                      // caller B — queues behind A
    let cli_b = num(&cap_str(&harness.expect_capture(spawn_cli)?, 1));
    assert_ne!(cli_a, cli_b, "both clients landed in pool slot {}", cli_a);
    settle();  // let both block before the dump inspects them

    harness.send_line("ipc dump")?;
    let dump = cap_str(&harness.expect_capture(dump_re)?, 1);
    assert!(dump.contains("mailbox: 2 queued"), "dump:\n{}", dump);
    // Both callers wait on the same server.  Which one is at the head depends
    // on scheduling (the shell's turn can precede a fresh task's first
    // instruction), so count the waiters rather than ordering them.
    let waiting = dump.matches(&format!("blocked: waiting on slot {},", srv5)).count();
    assert_eq!(waiting, 2, "expected both callers blocked on slot {}, dump:\n{}", srv5, dump);

    // Killing the server releases both waiters (-4 each).
    harness.send_line(&format!("task-kill {}", srv5))?;
    assert_eq!(num(&cap_str(&harness.expect_capture(killed)?, 1)), srv5);
    harness.expect_literal("IPC_CLI timeout = -4")?;
    harness.expect_literal("IPC_CLI timeout = -4")?;
    harness.expect_literal("IPC_CLI TIMEOUT OK")?;
    harness.expect_literal("IPC_CLI TIMEOUT OK")?;

    // ── Cycle guard (-9): the A→B→A deadlock guard, end to end (E7 item 7.7) ──
    // This had only host-side unit tests (`IpcState::would_cycle`).  `ipc_cli 4`
    // blocks calling `ipc_cycle.wasm`, which calls back into it while it is
    // blocked — a shape that would deadlock both sides if the kernel did not
    // reject it at block time.  `ipc_cli` retries until the callee exists, so
    // the two may be started in either order; both tasks then unwind on their
    // own (the callback is rejected, the callee responds, nobody blocks forever).
    harness.send_line("ipc_cli 4")?;
    harness.send_line("task-run ipc_cycle.wasm")?;
    harness.expect_literal("IPC_CYCLE callback = -9")?;
    harness.expect_literal("IPC_CYCLE PASS")?;
    harness.expect_literal("IPC_CLI cycle = 0")?;
    harness.expect_literal("IPC_CLI CYCLE OK")?;
    // Both exited unprompted — that is the "no deadlock" half of the assertion.
    harness.send_line("tasks")?;
    harness.expect_literal("(no tasks)")?;

    // ── Cleanup ───────────────────────────────────────────────────────────────
    harness.send_line("tasks")?;
    harness.expect_literal("(no tasks)")?;
    harness.expect_literal("> ")?;
    Ok(())
}

// ── DE epic Sprint 5: desktop-environment E2E ────────────────────────────────
//
// The DE plumbing end-to-end through a live shell session:
//   1. both WM golden-pixel selftests — `wm selftest` (WM epic) and `wm de`
//      (DE epic: icons, console windows, task lifecycle)
//   2. `de_probe` — every DE host fn exercised from inside a spawned task,
//      self-checking to `DE_PROBE PASS` on serial
//   3. WM-as-a-task kill → relaunch.  This is the Sprint-4 "GUI stranded"
//      anomaly's regression check: a killed WM must auto-release `GUI_TASK_SLOT`
//      in `engine::destroy`, or the next WM dies at `gui_acquire` and prints
//      `wm: gui_acquire failed` instead of `SELFTEST PASS`.
//   4. the GUI-stomp guard — `stomp.wasm` declares no window, so it attaches no
//      surface and its `env.fb_blit` takes the global path.  With the WM owning
//      GUI mode the kernel must reject that blit (one line naming the offending
//      slot) rather than paint over the desktop.  The subject is a dedicated
//      fixture, not a real app: since E4 Sprint 4 every app on disk declares its
//      own window, so no shipping module is unwindowed any more.

#[test]
#[serial]
fn qemu_test_de() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    let spawned = r"task (\d+) spawned: (\w+)\.wasm";
    let killed  = r"task (\d+) killed";
    let list_row = r"\[(\d+)\] (\w+)\.wasm";
    // The guard is one-shot (`STOMP_NOTED`), so exactly one line ever prints.
    let stomp_re = r"\[vga\] fb_blit from task (\d+) rejected";

    let num = |s: &str| -> usize { s.parse().unwrap() };

    // ── 1. Golden-pixel selftests (synchronous `run` context) ────────────────
    harness.send_line("run wm.wasm selftest")?;
    harness.expect_literal("SELFTEST PASS")?;
    harness.send_line("run wm.wasm de")?;
    harness.expect_literal("DE_SELFTEST PASS")?;

    // ── 2. de_probe: the DE host-fn matrix from a spawned task ────────────────
    harness.send_line("task-run de_probe.wasm")?;
    let probe = num(&cap_str(&harness.expect_capture(spawned)?, 1));
    assert_eq!(probe, 0, "de_probe should take the free pool slot 0");
    harness.expect_literal("DE_PROBE PASS")?;
    // The probe kills its own children before exiting, so the pool is empty.
    harness.send_line("tasks")?;
    harness.expect_literal("(no tasks)")?;

    // ── 3. Kill → relaunch: GUI ownership must not strand ────────────────────
    harness.send_line("task-run wm.wasm")?;
    let caps = harness.expect_capture(spawned)?;
    assert_eq!(cap_str(&caps, 2), "wm", "expected wm.wasm to spawn");
    let wm = num(&cap_str(&caps, 1));

    harness.send_line(&format!("task-kill {}", wm))?;
    assert_eq!(num(&cap_str(&harness.expect_capture(killed)?, 1)), wm);

    // A stranded `GUI_TASK_SLOT` would make this selftest print the
    // gui_acquire diagnostic (or nothing) instead of passing.
    harness.send_line("run wm.wasm selftest")?;
    harness.expect_literal("SELFTEST PASS")?;

    // Relaunch as a task: the pool slot is reusable and the spawn succeeds.
    harness.send_line("task-run wm.wasm")?;
    let wm2 = num(&cap_str(&harness.expect_capture(spawned)?, 1));
    harness.send_line("tasks")?;
    let caps = harness.expect_capture(list_row)?;
    assert_eq!(num(&cap_str(&caps, 1)), wm2, "tasks list disagrees with spawn");
    harness.send_line(&format!("task-kill {}", wm2))?;
    assert_eq!(num(&cap_str(&harness.expect_capture(killed)?, 1)), wm2);
    harness.send_line("tasks")?;
    harness.expect_literal("(no tasks)")?;

    // ── 4. GUI-stomp guard: an unwindowed framebuffer app must be rejected ────
    harness.send_line("task-run wm.wasm")?;
    let wm3 = num(&cap_str(&harness.expect_capture(spawned)?, 1));
    harness.send_line("task-run stomp.wasm")?;
    let stomp = num(&cap_str(&harness.expect_capture(spawned)?, 1));
    let caps = harness.expect_capture(stomp_re)?;
    assert_eq!(
        num(&cap_str(&caps, 1)), stomp,
        "the rejected blit must name stomp's slot, not the WM's"
    );

    harness.send_line(&format!("task-kill {}", stomp))?;
    assert_eq!(num(&cap_str(&harness.expect_capture(killed)?, 1)), stomp);
    harness.send_line(&format!("task-kill {}", wm3))?;
    assert_eq!(num(&cap_str(&harness.expect_capture(killed)?, 1)), wm3);
    harness.send_line("tasks")?;
    harness.expect_literal("(no tasks)")?;
    harness.expect_literal("> ")?;
    Ok(())
}

// ── E2 epic Sprint 0: gamepad host API E2E ───────────────────────────────────
//
// `gamepad_probe` exercises the gamepad host API from inside a live task:
// present/state/held queries, `EV_GAMEPAD` injection through `input_push`
// (press/release, all 8 buttons, the invalid-argument matrix, the dead-handle
// rejection), and the guarantee that gamepad injection is state — never
// queued.  Self-checks to `GAMEPAD_PROBE PASS` on serial.

#[test]
#[serial]
fn qemu_test_gamepad() -> Result<(), Error> {
    let mut guard = get_harness()?;
    let harness = guard.as_mut().unwrap();

    harness.send_line("task-run gamepad_probe.wasm")?;
    harness.expect_literal("GAMEPAD_PROBE PASS")?;
    // The probe kills its own child before exiting, so the pool is empty.
    harness.send_line("tasks")?;
    harness.expect_literal("(no tasks)")?;
    harness.expect_literal("> ")?;
    Ok(())
}
