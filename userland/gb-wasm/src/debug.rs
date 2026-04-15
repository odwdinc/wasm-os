use rgy::cpu::Cpu;
use alloc::sync::Arc;
use alloc::collections::VecDeque;
use core::sync::atomic::AtomicBool;
use core::sync::atomic::Ordering;

extern "C" {
    fn print(ptr: i32, len: i32);
    fn print_int(n: i32);
}

macro_rules! dbg_print {
    ($s:expr) => {
        unsafe { print($s.as_ptr() as i32, $s.len() as i32); }
    };
}
macro_rules! dbg_int {
    ($n:expr) => {
        unsafe { print_int($n as i32); }
    };
}


pub struct Debugger {
    prompt: bool,
    stepping: bool,
    // cpu_state: Cpu,
    exec_path: VecDeque<u16>,
}

impl Debugger {
    pub fn new() -> Self {
        dbg_print!("[gb-debug] Entering new...\n");
        Self {
            prompt: false,
            stepping: false,
            exec_path: VecDeque::new(),
        }
    }

    fn add_exec_path(&mut self, pc: u16) {
        if let Some(p) = self.exec_path.back() {
            if pc == *p {
                return;
            }
        }

        self.exec_path.push_back(pc);
    }
}

impl rgy::debug::Debugger for Debugger {
    fn init(&mut self, cpu: &Cpu) {
        dbg_print!("[gb-debug] Entering debug shell...\n");
    }

    fn take_cpu_snapshot(&mut self, cpu: Cpu) {
        dbg_print!("[gb-debug] take cpu snapshot...\n");
        // self.cpu_state = cpu;
    }

    fn on_decode(&mut self, cpu: &Cpu) {
        dbg_print!("[gb-debug] on decode...\n");
        let pc = cpu.get_pc();
        self.add_exec_path(pc);
    }

    fn check_signal(&mut self) {
        dbg_print!("[gb-debug] check signal...\n");
        // if self.signal.signaled() {
        //     println!("Signaled.");
        //     self.stepping = true;
        // }
    }
}