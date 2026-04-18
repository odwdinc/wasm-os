use rgy::cpu::Cpu;
use alloc::collections::VecDeque;
extern "C" {
    fn print(ptr: i32, len: i32);
}

macro_rules! dbg_print {
    ($s:expr) => {
        unsafe { print($s.as_ptr() as i32, $s.len() as i32); }
    };
}


pub struct Debugger {
    exec_path: VecDeque<u16>,
}

impl Debugger {
    pub fn new() -> Self {
        dbg_print!("[gb-debug] Entering new...\n");
        Self {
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
    fn init(&mut self, _cpu: &Cpu) {
        dbg_print!("[gb-debug] Entering debug shell...\n");
    }

    fn take_cpu_snapshot(&mut self, _cpu: Cpu) {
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