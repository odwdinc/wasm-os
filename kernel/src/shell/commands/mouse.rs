//! `mouse` — cursor state readout and synthetic packet injection.
//!
//! `mouse`                  print cursor x/y, button mask, packet counter,
//!                          and debug counters (IRQ12s, bad packets, drops).
//! `mouse <dx> <dy> <btn>`  inject one synthetic relative packet (i8 deltas,
//!                          button mask 1=L 2=R 4=M) through the *real*
//!                          driver path (`mouse::inject` → the same FIFO
//!                          `pump` drains) — the headless E2E input source.

pub fn run(args: &[&str]) {
    if args.is_empty() {
        let (x, y, buttons, packets) = crate::drivers::mouse::state();
        let (irqs, bad, drops) = crate::drivers::mouse::debug_stats();
        crate::println!(
            "mouse: x={} y={} buttons={} packets={} irqs={} bad={} drops={}",
            x, y, buttons, packets, irqs, bad, drops
        );
        return;
    }

    if args.len() != 3 {
        crate::println!("usage: mouse [<dx> <dy> <buttons>]");
        return;
    }
    let dx = match crate::shell::parse_i32(args[0]) {
        Some(v) => v.clamp(-128, 127) as i8,
        None => { crate::println!("mouse: bad dx '{}'", args[0]); return; }
    };
    let dy = match crate::shell::parse_i32(args[1]) {
        Some(v) => v.clamp(-128, 127) as i8,
        None => { crate::println!("mouse: bad dy '{}'", args[1]); return; }
    };
    let buttons = match crate::shell::parse_usize(args[2]) {
        Some(v) => (v & 7) as u8,
        None => { crate::println!("mouse: bad buttons '{}'", args[2]); return; }
    };

    if crate::drivers::mouse::inject(dx, dy, buttons) {
        crate::println!("mouse: injected dx={} dy={} buttons={}", dx, dy, buttons);
    } else {
        crate::println!("mouse: inject FIFO full");
    }
}