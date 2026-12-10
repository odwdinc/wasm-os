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
