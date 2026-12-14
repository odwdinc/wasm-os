//! `ipc` shell command — dump the IPC mailbox + blocked tables (IPC epic,
//! Sprint 2; docs/IPC_Agile_plan.md).
//!
//! Usage: `ipc` or `ipc dump` — per pool slot, the callee-side mailbox
//! (request pending? from whom? which function and args?) and the
//! caller-side blocked record (waiting on whom? until when? last status).
//! The state behind `ipc.call`; see `kernel/src/wasm/ipc.rs`.

use crate::wasm::{engine, ipc};

pub fn run(argv: &[&str]) {
    if let Some(sub) = argv.first() {
        if *sub != "dump" {
            crate::println!("usage: ipc | ipc dump");
            return;
        }
    }

    crate::println!("ipc:");
    for slot in 0..engine::MAX_INSTANCES {
        let mut name_buf = [0u8; 32];
        let nlen = engine::instance_name(slot, &mut name_buf);
        if nlen == 0 {
            crate::println!("  slot {}: (empty)", slot);
            continue;
        }
        let name = core::str::from_utf8(&name_buf[..nlen]).unwrap_or("?");
        crate::println!("  slot {} ({}):", slot, name);

        let d = ipc::dump(slot);

        // Callee side: one mailbox queue per slot (keyed by callee), head
        // first.  A request survives a caller timeout until E7 Sprint 2 adds
        // withdrawal — `ipc dump` is where you see the stale one, and the
        // depth is how you tell a busy service from a poisoned one.
        if d.req_valid {
            let argc = d.argc.min(ipc::MAX_IPC_ARGS);
            let fname = core::str::from_utf8(&d.func_name[..d.func_len.min(ipc::MAX_IPC_NAME)])
                .unwrap_or("?");
            crate::print!("    mailbox: {} queued, head from slot {} - func \"{}\", argc {}",
                d.queued, d.caller_slot, fname, argc);
            for i in 0..argc {
                crate::print!(" {}", d.args[i]);
            }
            crate::println!();
        } else {
            crate::println!("    mailbox: idle");
        }

        // Caller side: blocked record (keyed by caller).
        if d.blocked {
            if d.deadline == ipc::NO_DEADLINE {
                crate::println!("    blocked: waiting on slot {}, until forever, status {}",
                    d.callee_slot, d.status);
            } else {
                crate::println!("    blocked: waiting on slot {}, deadline tick {}, status {}",
                    d.callee_slot, d.deadline, d.status);
            }
        } else {
            crate::println!("    blocked: no (last status {})", d.status);
        }
    }
}