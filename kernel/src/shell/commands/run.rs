pub fn run(args: &[&str]) {
    let name = match args.first() {
        Some(n) if !n.is_empty() => *n,
        _ => { crate::println!("usage: run <name> [args...]"); return; }
    };
    let data = match crate::fs::find_file(name) {
        Some(d) => d,
        None    => { crate::println!("not found: {}", name); return; }
    };
    let mut wasm_args = [0i32; 8];
    let mut arg_count = 0usize;
    for s in &args[1..] {
        if arg_count >= 8 { break; }
        match crate::shell::parse_i32(s) {
            Some(n) => { wasm_args[arg_count] = n; arg_count += 1; }
            None    => {} //crate::println!("invalid arg: {}", s); return; 
        }
    }

    // Build the raw args string (space-joined) into a stack buffer for set_args.
    let mut raw_buf = [0u8; 128];
    let mut raw_len = 0usize;

    for (i, s) in args.iter().enumerate() {        
        // Add space before subsequent args
        if i > 0 {
            if raw_len + 1 > raw_buf.len() {
                break; // No space for space
            }
            raw_buf[raw_len] = b' ';
            raw_len += 1;
        }
        
        // Copy string bytes
        let bytes = s.as_bytes();
        let remaining = raw_buf.len() - raw_len;
        let copy = bytes.len().min(remaining);
        
        if copy > 0 {
            raw_buf[raw_len..raw_len + copy].copy_from_slice(&bytes[..copy]);
            raw_len += copy;
        } else {
            break; // No space left
        }
    }

    if let Ok(s) = core::str::from_utf8(&raw_buf[..raw_len]) {
        crate::wasm::engine::set_args(s);
    }

    let handle = match crate::wasm::engine::spawn(name, data) {
        Ok(h)  => h,
        Err(e) => { crate::println!("error: {}", e.as_str()); return; }
    };
    // Run to completion on the synchronous path.  A yield normally means
    // "resume me", but `env.sleep_ms` sets a pending duration that must be
    // waited out — this loop used to ignore it and resume immediately, which
    // collapsed every sleep to ~0 (E1 finding 1.12: frame pacing inert under
    // `run`).  The wake convention matches `task::task_step`: the PIT runs at
    // 1 tick/ms, and +1 tick of slack covers being partway through a tick.
    //
    // The kernel is single-threaded and the scheduler only steps tasks from
    // the main loop, so nothing else consumes `PENDING_SLEEP_MS` while a
    // synchronous run owns the CPU.
    let mut result = crate::wasm::engine::start_task(handle, "main", &wasm_args[..arg_count]);
    while let Ok(crate::wasm::engine::TaskResult::Yielded) = result {
        // Ctrl+C aborts a synchronous run.  The preemptive watchdog
        // guarantees a Yielded comes back every quantum even from
        // non-yielding code, so this check is always reached.
        if crate::wasm::task::take_kill_request() {
            crate::wasm::engine::destroy(handle);
            crate::println!("killed: {}", name);
            return;
        }
        let sleep_ms = crate::wasm::engine::take_pending_sleep_ms();
        if sleep_ms > 0 {
            let wake = crate::drivers::pit::ticks() + sleep_ms as u64 + 1;
            while crate::drivers::pit::ticks() < wake {
                // Poll Ctrl+C inside the wait so a long sleep stays
                // interruptible, and let the CPU idle between ticks.
                if crate::wasm::task::take_kill_request() {
                    crate::wasm::engine::destroy(handle);
                    crate::println!("killed: {}", name);
                    return;
                }
                core::hint::spin_loop();
            }
        }
        result = crate::wasm::engine::resume_task(handle);
    }
    crate::wasm::engine::destroy(handle);
    if let Err(e) = result {
        crate::println!("error: {}", e.as_str());
    }
}
