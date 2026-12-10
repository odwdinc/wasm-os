//! Interrupt subsystem — IDT setup + hardware timer init.

mod handlers;
mod idt;

/// Install the IDT and start the PIT.
/// Call this before enabling interrupts anywhere else.
pub fn init() {
    // CPU exception handlers (vectors 0–19).
    idt::set_gate(0,  handlers::exc_stub_0  as *const () as u64);
    idt::set_gate(1,  handlers::exc_stub_1  as *const () as u64);
    idt::set_gate(2,  handlers::exc_stub_2  as *const () as u64);
    idt::set_gate(3,  handlers::exc_stub_3  as *const () as u64);
    idt::set_gate(4,  handlers::exc_stub_4  as *const () as u64);
    idt::set_gate(5,  handlers::exc_stub_5  as *const () as u64);
    idt::set_gate(6,  handlers::exc_stub_6  as *const () as u64);
    idt::set_gate(7,  handlers::exc_stub_7  as *const () as u64);
    idt::set_gate(8,  handlers::exc_stub_8  as *const () as u64);
    idt::set_gate(10, handlers::exc_stub_10 as *const () as u64);
    idt::set_gate(11, handlers::exc_stub_11 as *const () as u64);
    idt::set_gate(12, handlers::exc_stub_12 as *const () as u64);
    idt::set_gate(13, handlers::exc_stub_13 as *const () as u64);
    idt::set_gate(14, handlers::exc_stub_14 as *const () as u64);
    idt::set_gate(16, handlers::exc_stub_16 as *const () as u64);
    idt::set_gate(17, handlers::exc_stub_17 as *const () as u64);
    idt::set_gate(18, handlers::exc_stub_18 as *const () as u64);
    idt::set_gate(19, handlers::exc_stub_19 as *const () as u64);
    // Hardware interrupts: PIT timer (IRQ0 → vector 0x20), COM1 serial RX
    // (IRQ4 → vector 0x24), and the PS/2 mouse (IRQ12 → vector 0x2C —
    // attribution flag for the polled mouse driver, see drivers::mouse).
    idt::set_gate(0x20, handlers::timer_isr_stub as *const () as u64);
    idt::set_gate(0x24, handlers::serial_isr_stub as *const () as u64);
    idt::set_gate(0x2C, handlers::mouse_isr_stub as *const () as u64);
    idt::load();
    crate::drivers::pit::init(); // programs PIC+PIT, executes `sti`
}
