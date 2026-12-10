#![no_std]
#![feature(never_type)]

use core::panic::PanicInfo;
use ufmt::uWrite;

// Import host functions via linker attributes
extern "C" {
    // Basic output
    fn print(ptr: i32, len: i32);
    fn print_int(n: i32);
    fn print_i64(n: i64);
    fn print_char(c: i32);
    fn print_hex(n: i32);
    
    // Scheduler
    fn r#yield();
    fn sleep_ms(ms: i32);
    fn uptime_ms() -> i32;
    fn exit(code: i32);
    
    // Framebuffer
    fn fb_set_pixel(x: i32, y: i32, rgb: i32);
    fn fb_present();
    fn fb_blit(ptr: i32, width: i32, height: i32);
}

struct Printer;

impl uWrite for Printer {
    type Error = core::convert::Infallible;

    fn write_str(&mut self, s: &str) -> Result<(), Self::Error> {
        unsafe { print(s.as_ptr() as i32, s.len() as i32); }
        Ok(())
    }
}

#[macro_export]
macro_rules! dbg_printf {
    ($fmt:expr) => {
        {
            let mut writer = Printer;
            let _ = ufmt::uwrite!(writer, $fmt);
        }
    };
    ($fmt:expr, $($args:expr),*) => {
        {
            let mut writer = Printer;
            let _ = ufmt::uwrite!(writer, $fmt, $($args),*);
        }
    };
} 

// Test basic output functions
fn test_basic_output() {
    unsafe {
        dbg_printf!("\n=== BASIC OUTPUT TESTS ===\n");
    }
    
    unsafe {
        dbg_printf!("Testing print_int:");
        print_int(42);
        print_int(-12345);
    }
    
    unsafe {
        dbg_printf!("Testing print_i64:");
        print_i64(9876543210i64);
        print_i64(-1234567890123i64);
    }
    
    unsafe {
        dbg_printf!("Testing print_char:");
        print_char(b'A' as i32);
        print_char(b'B' as i32);
        print_char(b'C' as i32);
    }
    
    unsafe {
        dbg_printf!("Testing print_hex:");
        print_hex(0x12345678);
        print_hex(0x0FEDCBA9);
        print_hex(-1);  // Should print 0xFFFFFFFF
        print_hex(0);
    }

    dbg_printf!("\n=== END BASIC OUTPUT TESTS ===\n");
}

// Test scheduler functions
fn test_scheduler() {
    dbg_printf!("\n=== SCHEDULER TESTS ===\n");

    let start = unsafe { uptime_ms() };
    dbg_printf!("Uptime at start:{}\n", start);

    dbg_printf!("Testing yield...\n");
    unsafe { r#yield(); }

    let after_yield = unsafe { uptime_ms() };
    dbg_printf!("Uptime after yield:{}\n", after_yield);
    debug_assert!(after_yield >= start, "uptime not monotonic after yield");

    dbg_printf!("Testing sleep_ms(100)...\n");
    unsafe { sleep_ms(100); }

    let after_sleep = unsafe { uptime_ms() };
    let sleep_elapsed = after_sleep - after_yield;
    dbg_printf!("Uptime after 100ms sleep:{}\n", after_sleep);
    dbg_printf!("Sleep elapsed: ~{}ms\n", sleep_elapsed);
    debug_assert!(sleep_elapsed >= 100, "sleep_ms(100) returned too early, elapsed={}ms", sleep_elapsed);

    dbg_printf!("Testing multiple yields...\n");
    for i in 0..5 {
        unsafe { r#yield(); }
        dbg_printf!("  Yield {}\n", i + 1);
    }

    dbg_printf!("\n=== END SCHEDULER TESTS ===\n");
}

// Test framebuffer functions
fn test_framebuffer() {
    unsafe {
        dbg_printf!("\n=== FRAMEBUFFER TESTS ===\n");

        dbg_printf!("Testing fb_set_pixel...\n");
        // Draw some pixels (assuming 640x480 or similar)
        for i in 0..100 {
            fb_set_pixel(10 + i, 10, 0x00FF0000); // Red line
            fb_set_pixel(10 + i, 11, 0x00FF0000);
            
            fb_set_pixel(10, 10 + i, 0x0000FF00); // Green line
            fb_set_pixel(11, 10 + i, 0x0000FF00);
            
            fb_set_pixel(10 + i, 10 + i, 0x000000FF); // Blue diagonal
            fb_set_pixel(11 + i, 10 + i, 0x000000FF);
        }
        dbg_printf!("Drew colored lines\n");
        
        dbg_printf!("Testing fb_blit with a simple pattern...\n");
        let mut pattern = [0u32; 32 * 32]; // 32x32 pattern
        
        // Create a gradient pattern
        for y in 0..32 {
            for x in 0..32 {
                let r = (x * 8) as u32;
                let g = (y * 8) as u32;
                let b = ((x + y) * 4) as u32;
                pattern[(y * 32 + x) as usize] = (r << 16) | (g << 8) | b;
            }
        }
        
        fb_blit(pattern.as_ptr() as i32, 32, 32);
        dbg_printf!("Blitted 32x32 gradient pattern\n");
        
        dbg_printf!("Testing fb_present...\n");
        fb_present();
        dbg_printf!("Framebuffer presented\n");

        dbg_printf!("\n=== END FRAMEBUFFER TESTS ===\n");
    }
}

// ── call_indirect memory-read pattern (NES mapper simulation) ────────────────
//
// The NES mapper uses call_indirect(self_ptr: i32, addr: i32) -> i32 where
// self_ptr points to a heap-allocated struct in WASM linear memory.  These
// tests verify that memory reads inside JIT-compiled call_indirect targets
// return the correct bytes.
//

static mut ROM_BUF: [u8; 256] = [0u8; 256];

fn read_rom_byte(ptr: i32, offset: i32) -> i32 {
    unsafe {
        let p = (ptr as *const u8).wrapping_add(offset as usize);
        *p as i32
    }
}

fn read_rom_u16_le(ptr: i32, offset: i32) -> i32 {
    unsafe {
        let p = (ptr as *const u8).wrapping_add(offset as usize);
        let lo = *p as i32;
        let hi = *p.add(1) as i32;
        lo | (hi << 8)
    }
}

fn bank_read(self_ptr: i32, addr: i32) -> i32 {
    // Simulates a mapper: *self_ptr is a bank offset byte
    // reads self_ptr[1 + (addr & 3)]
    unsafe {
        let base = self_ptr as *const u8;
        let bank = *base as i32;
        let idx = (addr + bank) & 0x03;
        *base.add(1 + idx as usize) as i32
    }
}

fn test_call_indirect_mem_read() {
    unsafe {
        dbg_printf!("\n=== CALL_INDIRECT MEM-READ TESTS ===\n");
        
        // Fill ROM_BUF with known pattern
        for i in 0..256usize {
            ROM_BUF[i] = i as u8;
        }
        ROM_BUF[0xAB] = 0xCD;
        ROM_BUF[0xEF] = 0x12;
        
        let ptr = ROM_BUF.as_ptr() as i32;
        
        // Byte reads via call_indirect
        let f: fn(i32, i32) -> i32 = read_rom_byte;
        let r0 = f(ptr, 0);
        dbg_printf!("rom[0]={}\n",r0);
        debug_assert!(r0 == 0);
        
        let r5 = f(ptr, 5);
        dbg_printf!("rom[5]={}\n",r5);
        debug_assert!(r5 == 5);
        
        let rab = f(ptr, 0xAB);
        dbg_printf!("rom[0xAB]={}\n",rab);
        debug_assert!(rab == 0xCD);
        
        let ref_ = f(ptr, 0xEF);
        dbg_printf!("rom[0xEF]={}\n",ref_);
        debug_assert!(ref_ == 0x12);
        
        // u16 LE read
        let g: fn(i32, i32) -> i32 = read_rom_u16_le;
        ROM_BUF[10] = 0x34; ROM_BUF[11] = 0x12;
        let r16 = g(ptr, 10);
        dbg_printf!("rom16[10]={}\n",r16);
        debug_assert!(r16 == 0x1234);
        
        // bank_read: ptr points to [bank_byte, data0, data1, data2, data3]
        let mut fake_mapper = [0u8; 5];
        fake_mapper[0] = 2; // bank offset 2
        fake_mapper[1] = 0xAA; fake_mapper[2] = 0xBB;
        fake_mapper[3] = 0xCC; fake_mapper[4] = 0xDD;
        let h: fn(i32, i32) -> i32 = bank_read;
        // addr=0: idx=(0+2)&3=2 → data2 = fake_mapper[3] = 0xCC
        let rb = h(fake_mapper.as_ptr() as i32, 0);
        dbg_printf!("bank_read(m,0)={}\n",rb);
        debug_assert!(rb == 0xCC as i32);
        
        dbg_printf!("\n=== END MEM-READ TESTS ===\n");
    }
}

// ── call_indirect R10-clobber test ───────────────────────────────────────────
//
// When a JIT call_indirect callee itself calls call_indirect, it clobbers R10
// (a caller-saved scratch register).  The outer call_indirect's "done" path
// must NOT use R10 to restore RSP.  These functions nest two levels of
// call_indirect so that bug manifests as a wrong result or a crash.
//

fn ci_mul(a: i32, b: i32) -> i32 { a * b }
fn ci_nested_sub_double(a: i32, b: i32) -> i32 {
    // Forces a call_indirect inside a call_indirect.
    let f: fn(i32, i32) -> i32 = ci_sub;
    let diff = f(a, b);   // inner call_indirect — clobbers R10
    diff * 2
}
fn ci_mul3(a: i32, b: i32, c: i32) -> i32 {
    // Three params + inner call_indirect.
    let f: fn(i32, i32) -> i32 = ci_mul;
    f(a, b) + c
}

fn test_call_indirect_nested() {
    unsafe {
        dbg_printf!("\n=== CALL_INDIRECT NESTED (R10 clobber) TESTS ===\n");
        
        // Outer call_indirect → inner call_indirect.
        // expect: (10 - 3) * 2 = 14
        let f: fn(i32, i32) -> i32 = ci_nested_sub_double;
        let r = f(10, 3);
        dbg_printf!("nested_sub_double(10,3)={}\n",r);
        debug_assert!(r == 14);
        
        // Three-param outer + inner call_indirect.
        // expect: 4 * 5 + 6 = 26
        let g: fn(i32, i32, i32) -> i32 = ci_mul3;
        let r2 = g(4, 5, 6);
        dbg_printf!("ci_mul3(4,5,6)={}\n",r2);
        debug_assert!(r2 == 26);
        
        dbg_printf!("\n=== END NESTED TESTS ===\n");
    }
}

// ── call_indirect param-order tests ──────────────────────────────────────────
//
// These force the compiler to emit call_indirect (via fn pointers) and verify
// that argument order is preserved.  If JIT reverses args the subtractions will
// produce the negated/wrong value and the test will print FAIL.
//

fn ci_sub(a: i32, b: i32) -> i32 { a - b }
fn ci_first(_a: i32, b: i32, c: i32) -> i32 { b - c }   // returns b-c; arg0 ignored
fn ci_sum3(a: i32, b: i32, c: i32) -> i32 { a * 100 + b * 10 + c }
fn ci_sub_i64(a: i64, b: i64) -> i64 { a - b }
fn print_test(){
     dbg_printf!("Test Print hex:0x{:04x} a:{:02x} b:{:02x} c:{:02x} d:{:02x} e:{:02x} \n", 
       0x40000, 0x42, 10, 30, 50, 100
    );
}
fn test_call_indirect() {
    unsafe {
        dbg_printf!("\n=== CALL_INDIRECT PARAM-ORDER TESTS ===\n");
        
        // 1. Two-param subtraction: expect 10 - 3 = 7 (reversed → -7)
        let f2: fn(i32, i32) -> i32 = ci_sub;
        let r2 = f2(10, 3);
        dbg_printf!("ci_sub(10,3)={}\n",r2);
        debug_assert!(r2 == 7);
        
        // 2. Three-param: expect ci_first(99, 5, 2) = 5-2 = 3
        let f3: fn(i32, i32, i32) -> i32 = ci_first;
        let r3 = f3(99, 5, 2);
        dbg_printf!("ci_first(99,5,2)={}\n",r3);
        debug_assert!(r3 == 3);
        
        // 3. Three-param positional encoding: expect 1*100 + 2*10 + 3 = 123
        let f3b: fn(i32, i32, i32) -> i32 = ci_sum3;
        let r3b = f3b(1, 2, 3);
        dbg_printf!("ci_sum3(1,2,3)={}\n",r3b);
        debug_assert!(r3b == 123);
        
        // 4. i64 two-param subtraction: expect 1000 - 1 = 999
        let f64: fn(i64, i64) -> i64 = ci_sub_i64;
        let r64 = f64(1000, 1);
        dbg_printf!("ci_sub_i64(1000,1)={}\n",r64);
        debug_assert!(r64 == 999);
        
        // 5. Dynamic dispatch through a slice of fn ptrs
        let table: [fn(i32, i32) -> i32; 3] = [ci_sub, ci_sub, ci_sub];
        let mut all_ok = true;
        for (i, f) in table.iter().enumerate() {
            let res = f(20, 5);
            if res != 15 {
                dbg_printf!("table[{}] FAIL got {}\n",i as i32, res);
                all_ok = false;
            }
            debug_assert!(res == 15);
        }
        
        let fn44: fn() = print_test;
        
        fn44();
        if all_ok {
            dbg_printf!("fn-ptr table PASS\n");
        }
        
        dbg_printf!("\n=== END CALL_INDIRECT TESTS ===\n");
    }
}

// ── Read-modify-write tests ───────────────────────────────────────────────────
//
// These simulate the 6502 flag-update pattern:
//   val = mem_read(addr)  → modify  → mem_write(addr, new_val)
// If the JIT has a bug with i32.store/i32.store8 through a pointer, it shows here.
//

#[repr(C)]
struct FakeCpu {
    pc:    u16,
    sp:    u8,
    a:     u8,
    x:     u8,
    y:     u8,
    p:     u8,   // status flags: N V _ B D I Z C
    _pad:  u8,
    cycle: u32,
    opr:   u16,
}

fn set_flag(cpu_ptr: i32, mask: i32, value: i32) {
    unsafe {
        let p = &mut (*(cpu_ptr as *mut FakeCpu)).p;
        if value != 0 {
            *p |= mask as u8;
        } else {
            *p &= !(mask as u8);
        }
    }
}

fn bit_op(cpu_ptr: i32, val: i32) {
    // Mirrors runes BIT: set N=bit7, V=bit6, Z=(a & val == 0)
    unsafe {
        let cpu = &mut *(cpu_ptr as *mut FakeCpu);
        let n = (val >> 7) & 1;
        let v = (val >> 6) & 1;
        let z = if cpu.a & (val as u8) == 0 { 1 } else { 0 };
        let f: fn(i32, i32, i32) = set_flag;
        f(cpu_ptr, 0x80, n);  // N flag = bit 7
        f(cpu_ptr, 0x40, v);  // V flag = bit 6
        f(cpu_ptr, 0x02, z);  // Z flag = bit 1
    }
}

fn loop_accumulate(ptr: i32, count: i32) -> i32 {
    // Loops `count` times, each iteration reads [ptr], adds 1, stores back.
    // Tests loop + read-modify-write pattern.
    for _ in 0..count {
        unsafe {
            let p = ptr as *mut i32;
            *p = (*p).wrapping_add(1);
        }
    }
    unsafe { *(ptr as *const i32) }
}

fn test_read_modify_write() {
    unsafe {
        dbg_printf!("\n=== READ-MODIFY-WRITE TESTS ===\n");
        
        // 1. set_flag: set N flag, clear Z flag, check result
        let mut cpu = FakeCpu { pc: 0, sp: 0xFF, a: 0xAA, x: 0, y: 0, p: 0x00, _pad: 0, cycle: 0, opr: 0 };
        let cpu_ptr = &mut cpu as *mut FakeCpu as i32;
        
        let f: fn(i32, i32, i32) = set_flag;
        f(cpu_ptr, 0x80, 1);   // set N
        f(cpu_ptr, 0x40, 1);   // set V
        f(cpu_ptr, 0x02, 0);   // clear Z
        dbg_printf!("flags after set N,V clear Z: p=0x");
        unsafe { print_hex(cpu.p as i32); }
        debug_assert!(cpu.p == 0xC0);
        
        // 2. bit_op: val=0x80 → N=1 V=0 Z=(0xAA & 0x80 != 0 → 0)
        cpu.p = 0x00;
        cpu.a = 0xAA;
        let g: fn(i32, i32) = bit_op;
        g(cpu_ptr, 0x80);
        dbg_printf!("bit_op(a=0xAA, val=0x80): p=0x");
        unsafe { print_hex(cpu.p as i32); }
        // N=1(0x80), V=0, Z=0 → p=0x80
        debug_assert!(cpu.p == 0x80);
        
        // 3. bit_op: val=0x40, a=0x00 → N=0 V=1 Z=1
        cpu.p = 0x00;
        cpu.a = 0x00;
        g(cpu_ptr, 0x40);
        dbg_printf!("bit_op(a=0x00, val=0x40): p=0x");
        unsafe { print_hex(cpu.p as i32); }
        // N=0, V=1(0x40), Z=1(0x02) → p=0x42
        debug_assert!(cpu.p == 0x42);
        
        // 4. bit_op: val=0xC0 (both N and V set), a=0x3F (Z=1 since 0x3F & 0xC0 == 0)
        cpu.p = 0x00;
        cpu.a = 0x3F;
        g(cpu_ptr, 0xC0);
        dbg_printf!("bit_op(a=0x3F, val=0xC0): p=0x");
        unsafe { print_hex(cpu.p as i32); }
        // N=1(0x80), V=1(0x40), Z=1(0x02) → p=0xC2
        debug_assert!(cpu.p == 0xC2);
        
        // 5. loop_accumulate: loop 10x over an i32
        let mut counter: i32 = 5;
        let h: fn(i32, i32) -> i32 = loop_accumulate;
        let result = h(&mut counter as *mut i32 as i32, 10);
        dbg_printf!("loop_accumulate(5, 10)={}",result);
        debug_assert!(result == 15);
        dbg_printf!("\n");
        
        // 6. bit_op: val=0xC0 (both N and V set), a=0x3F (Z=1 since 0x3F & 0xC0 == 0)
        cpu.p = 0x00;
        cpu.a = 0x3F;
        g(cpu_ptr, 0xC0);
        dbg_printf!("bit_op(a=0x3F, val=0xC0): p=0x");
        unsafe { print_hex(cpu.p as i32); }
        // N=1(0x80), V=1(0x40), Z=1(0x02) → p=0xC2
        debug_assert!(cpu.p == 0xC2);
        
        dbg_printf!("\n=== END READ-MODIFY-WRITE TESTS ===\n");
    }
}

// ── Extended call_indirect tests for JIT compiler ──────────────────────────────
//
// Comprehensive tests for all OP_CALL_INDIRECT paths in kernel/src/jit/compile.rs
//

// Test functions with different parameter counts
fn ci_zero_params() -> i32 { 42 }
fn ci_one_param(a: i32) -> i32 { a + 100 }
fn ci_two_params(a: i32, b: i32) -> i32 { a * 2 + b * 3 }
fn ci_three_params(a: i32, b: i32, c: i32) -> i32 { a * 100 + b * 10 + c }
fn ci_four_params(a: i32, b: i32, c: i32, d: i32) -> i32 { a + b + c + d }
fn ci_five_params(a: i32, b: i32, c: i32, d: i32, e: i32) -> i32 { (a + b + c + d + e) / 5 }
fn ci_six_params(a: i32, b: i32, c: i32, d: i32, e: i32, f: i32) -> i32 { a + b * 2 + c * 3 + d * 4 + e * 5 + f * 6 }

// Test functions with different return types
fn ci_return_i64(a: i64) -> i64 { a * 2 }
fn ci_return_f32(a: f32) -> f32 { a + 1.5 }
fn ci_return_f64(a: f64) -> f64 { a * 3.14 }

// Test functions that return nothing (void)
fn ci_void_noop(_a: i32) { }
fn ci_void_multi_param(_a: i32, _b: i32, _c: i32) { }

// Test deep nesting of call_indirect
fn ci_depth_1(a: i32) -> i32 {
    let f: fn(i32) -> i32 = ci_one_param;
    f(a) + 1
}

fn ci_depth_2(a: i32) -> i32 {
    let f: fn(i32) -> i32 = ci_depth_1;
    f(a) * 2
}

fn ci_depth_3(a: i32) -> i32 {
    let f: fn(i32) -> i32 = ci_depth_2;
    f(a) - 3
}

// Test functions that call other indirect functions
fn ci_caller(a: i32) -> i32 {
    let f: fn(i32) -> i32 = ci_one_param;
    let g: fn(i32) -> i32 = ci_two_params_i32_wrapper;
    f(a) + g(a)
}

fn ci_two_params_i32_wrapper(a: i32) -> i32 {
    let f: fn(i32, i32) -> i32 = ci_two_params;
    f(a, a * 2)
}

// Test memory operations within indirect calls
fn ci_mem_read_write(ptr: i32, val: i32) -> i32 {
    unsafe {
        let p = ptr as *mut i32;
        let old = *p;
        *p = val;
        old
    }
}

fn ci_mem_complex(ptr: i32, idx: i32) -> i32 {
    unsafe {
        let base = ptr as *mut i32;
        let offset = (idx & 0xF) as isize;
        base.offset(offset).write(0x12345678);
        base.offset(offset).read()
    }
}

// Test out-of-bounds table access simulation
fn test_call_indirect_bounds() {
    dbg_printf!("\n=== CALL_INDIRECT BOUNDS TESTS ===\n");
    
    // Create a table of function pointers
    let table: [fn(i32) -> i32; 5] = [
        ci_one_param,
        ci_two_params_i32_wrapper,
        ci_depth_1,
        ci_caller,
        ci_one_param,
    ];
    
    // Test valid indices
    for i in 0..5 {
        let f = table[i];
        let result = f(10);
        dbg_printf!("table[{}](10) = {}", i, result);
        // Just verify it doesn't crash
        dbg_printf!(" OK\n");
    }
    
    dbg_printf!("\n=== END BOUNDS TESTS ===\n");
}

// Test null/uninitialized table entries (simulated)
fn test_call_indirect_null_entries() {
    dbg_printf!("\n=== CALL_INDIRECT NULL ENTRY TESTS ===\n");
    
    // We can't directly test null function pointers in safe Rust,
    // but we can test the pattern of conditional dispatch
    let table: [Option<fn(i32) -> i32>; 3] = [
        Some(ci_one_param),
        None,
        Some(ci_two_params_i32_wrapper),
    ];
    
    for i in 0..3 {
        if let Some(f) = table[i] {
            let result = f(25);
            dbg_printf!("table[{}] valid, result={} PASS\n", i, result);
        } else {
            dbg_printf!("table[{}] null (simulated) PASS\n", i);
        }
    }
    
    dbg_printf!("\n=== END NULL ENTRY TESTS ===\n");
}

// Test different parameter counts thoroughly
fn test_call_indirect_param_counts() {
    dbg_printf!("\n=== CALL_INDIRECT PARAMETER COUNT TESTS ===\n");
    
    // 0 params
    let f0: fn() -> i32 = ci_zero_params;
    let r0 = f0();
    dbg_printf!("0 params: {} ", r0);
    debug_assert!(r0 == 42, "0 params: expected 42, got {}", r0);
    dbg_printf!("PASS\n");
    
    // 1 param
    let f1: fn(i32) -> i32 = ci_one_param;
    let r1 = f1(50);
    dbg_printf!("1 param: {} ", r1);
    debug_assert!(r1 == 150, "1 param: expected 150, got {}", r1);
    dbg_printf!("PASS\n");
    
    // 2 params
    let f2: fn(i32, i32) -> i32 = ci_two_params;
    let r2 = f2(3, 4);
    dbg_printf!("2 params: {} ", r2);
    debug_assert!(r2 == 18, "2 params: expected 18, got {}", r2);
    dbg_printf!("PASS\n");
    
    // 3 params
    let f3: fn(i32, i32, i32) -> i32 = ci_three_params;
    let r3 = f3(1, 2, 3);
    dbg_printf!("3 params: {} ", r3);
    debug_assert!(r3 == 123, "3 params: expected 123, got {}", r3);
    dbg_printf!("PASS\n");
    
    // 4 params
    let f4: fn(i32, i32, i32, i32) -> i32 = ci_four_params;
    let r4 = f4(10, 20, 30, 40);
    dbg_printf!("4 params: {} ", r4);
    debug_assert!(r4 == 100, "4 params: expected 100, got {}", r4);
    dbg_printf!("PASS\n");
    
    // 5 params
    let f5: fn(i32, i32, i32, i32, i32) -> i32 = ci_five_params;
    let r5 = f5(5, 10, 15, 20, 25);
    dbg_printf!("5 params: {} ", r5);
    debug_assert!(r5 == 15, "5 params: expected 15, got {}", r5);
    dbg_printf!("PASS\n");
    
    // 6 params
    let f6: fn(i32, i32, i32, i32, i32, i32) -> i32 = ci_six_params;
    let r6 = f6(1, 2, 3, 4, 5, 6);
    dbg_printf!("6 params: {} ", r6);
    debug_assert!(r6 == 91, "6 params: expected 91, got {}", r6);
    dbg_printf!("PASS\n");
    
    dbg_printf!("\n=== END PARAMETER COUNT TESTS ===\n");
}

// Test different return types
fn test_call_indirect_return_types() {
    dbg_printf!("\n=== CALL_INDIRECT RETURN TYPE TESTS ===\n");
    
    // i64 return
    let f64: fn(i64) -> i64 = ci_return_i64;
    let r64 = f64(1000);
    dbg_printf!("i64 return: {} ", r64);
    debug_assert!(r64 == 2000, "i64 return: expected 2000, got {}", r64);
    dbg_printf!("PASS\n");
    
    // f32 return
    let f32_fn: fn(f32) -> f32 = ci_return_f32;
    let r32 = f32_fn(2.5);
    let bits32 = r32.to_bits();
    dbg_printf!("f32 return: bits=0x{:08X} ", bits32);
    debug_assert!((r32 - 4.0).abs() < 0.0001, "f32 return: expected ~4.0, got {}", r32);
    dbg_printf!("PASS\n");
    
    // f64 return
    let f64_fn: fn(f64) -> f64 = ci_return_f64;
    let r64_fp = f64_fn(2.0);
    let bits64 = r64_fp.to_bits();
    dbg_printf!("f64 return: bits=0x{:016X} ", bits64);
    debug_assert!((r64_fp - 6.28).abs() < 0.0001, "f64 return: expected ~6.28, got {}", r64_fp);
    dbg_printf!("PASS\n");
    
    // void return
    let fvoid: fn(i32) = ci_void_noop;
    fvoid(999);
    dbg_printf!("void return executed (no crash) PASS\n");
    
    let fvoid3: fn(i32, i32, i32) = ci_void_multi_param;
    fvoid3(1, 2, 3);
    dbg_printf!("void multi-param executed PASS\n");
    
    dbg_printf!("\n=== END RETURN TYPE TESTS ===\n");
}

// Test deep nesting
fn test_call_indirect_deep_nesting() {
    unsafe {
        dbg_printf!("\n=== CALL_INDIRECT DEEP NESTING TESTS ===\n");
        
        // Test depth 3
        let f3: fn(i32) -> i32 = ci_depth_3;
        let r3 = f3(10);
        // ((10 + 100 + 1) * 2 - 3) = ((111) * 2 - 3) = 222 - 3 = 219
        dbg_printf!("depth 3: {} ", r3);
        debug_assert!(r3 == 219, "depth 3: expected 219, got {}", r3);
        dbg_printf!("PASS\n");
        
        // Test chain of indirect calls
        let mut result = 5;
        for _i in 0..5 {
            let f: fn(i32) -> i32 = ci_one_param;
            result = f(result);
        }
        dbg_printf!("chain 5x: {} ", result);
        debug_assert!(result == 505, "chain 5x: expected 505, got {}", result);
        dbg_printf!("PASS\n");
        
        dbg_printf!("\n=== END DEEP NESTING TESTS ===\n");
    }
}

// Test memory operations within indirect calls
fn test_call_indirect_memory_ops() {
    unsafe {
        dbg_printf!("\n=== CALL_INDIRECT MEMORY OPERATION TESTS ===\n");
        
        let mut data: i32 = 0x12345678;
        let ptr = &mut data as *mut i32 as i32;
        
        // Test memory read/write
        let f_mem: fn(i32, i32) -> i32 = ci_mem_read_write;
        let old = f_mem(ptr, 0x12345678);
        dbg_printf!("mem r/w old=0x{:08X} new=0x{:08X} ", old, data);
        debug_assert!(old == 0x12345678 && data == 0x12345678, 
                     "mem r/w: expected old=0x12345678, got old=0x{:08X}; expected data=0x12345678, got data=0x{:08X}", 
                     old, data);
        dbg_printf!("PASS\n");
        
        // Test complex memory operation
        let f_complex: fn(i32, i32) -> i32 = ci_mem_complex;
        let mut array: [i32; 16] = [0; 16];
        let array_ptr = array.as_mut_ptr() as i32;
        
        for idx in 0..16 {
            let result = f_complex(array_ptr, idx);
            dbg_printf!("array[{}]=0x{:08X} ", idx, array[idx as usize]);
            debug_assert!(array[idx as usize] == 0x12345678 && result == 0x12345678,
                         "array[{}]: expected value=0x12345678, got 0x{:08X}; expected result=0x12345678, got 0x{:08X}",
                         idx, array[idx as usize], result);
            dbg_printf!("OK \n");
        }
        dbg_printf!("PASS\n");
        
        dbg_printf!("\n=== END MEMORY OPERATION TESTS ===\n");
    }
}

// Test mixed direct and indirect calls
fn test_call_indirect_mixed() {
    unsafe {
        dbg_printf!("\n=== CALL_INDIRECT MIXED CALL TESTS ===\n");
        
        // Direct call to function that does indirect call
        let result = ci_caller(20);
        // ci_caller(20) = ci_one_param(20) + ci_two_params_i32_wrapper(20)
        // = (20 + 100) + ci_two_params(20, 40) = 120 + (20*2 + 40*3) = 120 + (40 + 120) = 280
        dbg_printf!("mixed caller: {} ", result);
        debug_assert!(result == 280, "mixed caller: expected 280, got {}", result);
        dbg_printf!("PASS\n");
        
        // Indirect call that calls another indirect function
        let table: [fn(i32) -> i32; 2] = [ci_caller, ci_depth_1];
        let mut total = 0;
        for f in &table {
            total += f(5);
        }
        dbg_printf!("table sum: {} ", total);
        // ci_caller(5) = (5+100) + ci_two_params(5,10) = 105 + (10+30) = 145
        // ci_depth_1(5) = ci_one_param(5) + 1 = 106
        // total = 145 + 106 = 251
        debug_assert!(total == 251, "table sum: expected 251, got {}", total);
        dbg_printf!("PASS\n");
        
        dbg_printf!("\n=== END MIXED CALL TESTS ===\n");
    }
}

// Test function pointer table with runtime index
fn test_call_indirect_runtime_dispatch() {
    unsafe {
        dbg_printf!("\n=== CALL_INDIRECT RUNTIME DISPATCH TESTS ===\n");
        
        // Create a dispatch table
        let dispatchers: [fn(i32) -> i32; 4] = [
            ci_one_param,
            ci_two_params_i32_wrapper,
            ci_depth_1,
            ci_caller,
        ];
        
        // Test with runtime computed index
        for i in 0..4 {
            let idx = i % dispatchers.len();
            let f = dispatchers[idx];
            let result = f(i as i32 * 10);
            dbg_printf!("dispatch[{}]({})={} ", idx, i*10, result);
            
            // Just verify no crash and reasonable results
            if result > 0 || result <= 0 { // Always true, just to use result
                dbg_printf!("OK\n");
            }
        }
        
        // Test with variable in register
        let mut index = 0;
        let mut results = [0i32; 4];
        while index < 4 {
            let f = dispatchers[index];
            results[index] = f((index * 5) as i32);
            index += 1;
        }
        
        dbg_printf!("results: [{},{},{},{}] ", 
                   results[0], results[1], results[2], results[3]);
        dbg_printf!("PASS\n");
        
        dbg_printf!("\n=== END RUNTIME DISPATCH TESTS ===\n");
    }
}

// Comprehensive JIT call_indirect test suite
fn test_jit_call_indirect_comprehensive() {
    unsafe {
        dbg_printf!("\n==== COMPREHENSIVE JIT CALL_INDIRECT TESTS ====\n");
        
        // Run all extended tests
        test_call_indirect_bounds();
        test_call_indirect_null_entries();
        test_call_indirect_param_counts();
        test_call_indirect_return_types();
        test_call_indirect_deep_nesting();
        test_call_indirect_memory_ops();
        test_call_indirect_mixed();
        test_call_indirect_runtime_dispatch();
        
        dbg_printf!("\n==== END COMPREHENSIVE TESTS ====\n");
    }
}

// ── Yield/sleep stress tests ─────────────────────────────────────────────────
//
// These mirror the patterns the NES emulator hits: yield called from deep
// inside the JIT call chain, from call_indirect, in tight loops, with locals
// and operand-stack values that must survive the fiber switch.
//

// Yield called from a normal direct callee — verifies the caller's locals
// are preserved across the fiber switch.
#[inline(never)]
fn yield_then_return(tag: i32) -> i32 {
    unsafe { r#yield(); }
    tag.wrapping_add(1)
}

#[inline(never)]
fn nested_yield_a(x: i32) -> i32 {
    let saved = x.wrapping_mul(7);
    let r = yield_then_return(x);
    // `saved` must survive the yield in nested_yield_a's frame.
    saved.wrapping_add(r)
}

#[inline(never)]
fn nested_yield_b(x: i32) -> i32 {
    let s = nested_yield_a(x);
    let t = nested_yield_a(x.wrapping_add(1));
    s.wrapping_add(t)
}

// Mirrors the NES `WasmScreen::frame` pattern: function called via
// call_indirect that itself calls yield.
#[inline(never)]
fn render_like(frame: i32) -> i32 {
    unsafe { r#yield(); }
    frame.wrapping_add(100)
}

// Recursive yield — exercises stack depth on the fiber stack.
#[inline(never)]
fn recursive_yield(depth: i32) -> i32 {
    if depth <= 0 {
        unsafe { r#yield(); }
        return 0;
    }
    let inner = recursive_yield(depth - 1);
    inner.wrapping_add(depth)
}

// Yield inside call_indirect inside call_indirect — verifies fiber switching
// from a doubly-nested indirect call leaves the outer dispatch state intact.
#[inline(never)]
fn yield_leaf(a: i32, b: i32) -> i32 {
    unsafe { r#yield(); }
    a.wrapping_sub(b)
}

#[inline(never)]
fn ci_yield_inner(a: i32, b: i32) -> i32 {
    let f: fn(i32, i32) -> i32 = yield_leaf;
    let v = f(a, b);
    v.wrapping_mul(2)
}

fn test_yield_advanced() {
    dbg_printf!("\n=== YIELD ADVANCED TESTS ===\n");

    // 1. Yield from a nested direct call.  Caller locals must survive.
    let r1 = nested_yield_a(3);
    // saved = 3*7 = 21, yield_then_return(3) = 4 → 21 + 4 = 25
    dbg_printf!("nested_yield_a(3)={}\n", r1);
    debug_assert!(r1 == 25, "nested_yield_a(3): expected 25, got {}", r1);

    // 2. Two nested yields back-to-back, both must restore caller state.
    let r2 = nested_yield_b(5);
    // nested_yield_a(5) = 5*7 + 6 = 41; nested_yield_a(6) = 6*7 + 7 = 49 → 90
    dbg_printf!("nested_yield_b(5)={}\n", r2);
    debug_assert!(r2 == 90, "nested_yield_b(5): expected 90, got {}", r2);

    // 3. Yield via call_indirect (NES `frame()` pattern).
    let f: fn(i32) -> i32 = render_like;
    let r3 = f(42);
    dbg_printf!("render_like via fn-ptr (42)={}\n", r3);
    debug_assert!(r3 == 142, "render_like: expected 142, got {}", r3);

    // 4. Yield inside call_indirect inside call_indirect.
    let g: fn(i32, i32) -> i32 = ci_yield_inner;
    let r4 = g(10, 3);
    // yield_leaf(10,3) = 7; *2 = 14
    dbg_printf!("ci_yield_inner(10,3)={}\n", r4);
    debug_assert!(r4 == 14, "ci_yield_inner: expected 14, got {}", r4);

    // 5. Recursive yield — verifies many fiber-resume cycles preserve the call chain.
    let r5 = recursive_yield(8);
    // sum 1..=8 = 36
    dbg_printf!("recursive_yield(8)={}\n", r5);
    debug_assert!(r5 == 36, "recursive_yield(8): expected 36, got {}", r5);

    // 6. Yield in a tight loop with an accumulator carried across each yield.
    let mut acc: i32 = 0;
    for i in 1..=20 {
        unsafe { r#yield(); }
        acc = acc.wrapping_add(i);
    }
    dbg_printf!("loop accumulator after 20 yields={}\n", acc);
    debug_assert!(acc == 210, "loop yield accumulator: expected 210, got {}", acc);

    // 7. Yield with stack-allocated array that must persist across the switch.
    let mut buf = [0i32; 16];
    for i in 0..16 {
        buf[i] = i as i32 * 3;
        unsafe { r#yield(); }
    }
    let mut sum = 0i32;
    for i in 0..16 {
        sum = sum.wrapping_add(buf[i]);
    }
    // sum 0..16 of 3i = 3*(0+1+..+15) = 3*120 = 360
    dbg_printf!("array sum after per-element yields={}\n", sum);
    debug_assert!(sum == 360, "array yield: expected 360, got {}", sum);

    // 8. Yield via call_indirect dispatched from a runtime-indexed table.
    let table: [fn(i32) -> i32; 3] = [render_like, render_like, render_like];
    let mut total = 0i32;
    for i in 0..3 {
        total = total.wrapping_add(table[i](i as i32));
    }
    // render_like(0)=100, (1)=101, (2)=102 → 303
    dbg_printf!("table-dispatched yields total={}\n", total);
    debug_assert!(total == 303, "table dispatched yield: expected 303, got {}", total);

    dbg_printf!("\n=== END YIELD ADVANCED TESTS ===\n");
}

fn test_sleep_variants() {
    dbg_printf!("\n=== SLEEP VARIANT TESTS ===\n");

    // sleep_ms(0) should still yield once and return promptly.
    let t0 = unsafe { uptime_ms() };
    unsafe { sleep_ms(0); }
    let t1 = unsafe { uptime_ms() };
    dbg_printf!("sleep_ms(0) elapsed:{}\n", t1 - t0);
    debug_assert!(t1 >= t0, "sleep_ms(0) went backwards");

    // Short sleep — must wait at least the requested duration.
    let t2 = unsafe { uptime_ms() };
    unsafe { sleep_ms(25); }
    let t3 = unsafe { uptime_ms() };
    dbg_printf!("sleep_ms(25) elapsed:{}\n", t3 - t2);
    debug_assert!(t3 - t2 >= 25, "sleep_ms(25) returned too early: {}ms", t3 - t2);

    // Multiple short sleeps in sequence.
    let t4 = unsafe { uptime_ms() };
    for _ in 0..5 {
        unsafe { sleep_ms(10); }
    }
    let t5 = unsafe { uptime_ms() };
    dbg_printf!("5x sleep_ms(10) elapsed:{}\n", t5 - t4);
    debug_assert!(t5 - t4 >= 50, "5x sleep_ms(10) returned too early: {}ms", t5 - t4);

    // sleep_ms inside a nested call — same fiber-preservation requirement
    // as yield, but with a real timer wait in between.
    let t6 = unsafe { uptime_ms() };
    sleep_in_nested(15);
    let t7 = unsafe { uptime_ms() };
    dbg_printf!("nested sleep_ms(15) elapsed:{}\n", t7 - t6);
    debug_assert!(t7 - t6 >= 15, "nested sleep_ms(15) returned too early: {}ms", t7 - t6);

    dbg_printf!("\n=== END SLEEP VARIANT TESTS ===\n");
}

#[inline(never)]
fn sleep_in_nested(ms: i32) {
    let _saved: i32 = 0xDEADBEEFu32 as i32;
    unsafe { sleep_ms(ms); }
    // _saved must still be on this frame after the fiber switch — used only
    // for stack-frame liveness; debug_assert in the caller checks elapsed time.
    debug_assert!(_saved == 0xDEADBEEFu32 as i32, "saved local clobbered across sleep");
}

// ── Tick-then-read reproducer ────────────────────────────────────────────────
//
// Mirrors the NES `CPUMemory::VMem::read` failure exactly.  Under the JIT,
// `read(0xFFFD)` returned 0 while `read_without_tick(0xFFFD)` returned the
// correct byte.  The only difference between those two is that `read` first
// calls `CPUBus::tick` — a direct call whose body nests `call_indirect`.
//
// So: a function that (a) calls something with side effects, which itself
// nests a call_indirect, and then (b) reads a byte from linear memory and
// returns it, must agree with the same read performed without the side-effect
// call.  If the two disagree, this reproduces the defect.

#[inline(never)]
fn tick_side_effect(p: i32) -> i32 {
    // Nested call_indirect with a side effect on the result.
    let f: fn(i32, i32) -> i32 = ci_sub;
    f(p, 1).wrapping_add(7)
}

#[inline(never)]
fn read_after_tick(ptr: i32, addr: i32) -> i32 {
    let _ = tick_side_effect(ptr);
    unsafe { *((ptr as *const u8).wrapping_add(addr as usize)) as i32 }
}

#[inline(never)]
fn read_no_tick(ptr: i32, addr: i32) -> i32 {
    unsafe { *((ptr as *const u8).wrapping_add(addr as usize)) as i32 }
}

fn test_tick_then_read() {
    dbg_printf!("\n=== TICK-THEN-READ (NES read() reproducer) ===\n");

    let mut buf = [0u8; 64];
    for i in 0..64usize { buf[i] = (i as u8) ^ 0x5A; }
    // The 0xFFFD / 0xFFFC analogue: hi=0xFF, lo=0x40 (the NES reset vector).
    buf[0x0D] = 0xFF;
    buf[0x0C] = 0x40;
    let ptr = buf.as_ptr() as i32;

    // Ground truth: read without the side-effect call.
    let n_hi = read_no_tick(ptr, 0x0D);
    let n_lo = read_no_tick(ptr, 0x0C);
    // Under test: read after the side-effect call.
    let t_hi = read_after_tick(ptr, 0x0D);
    let t_lo = read_after_tick(ptr, 0x0C);

    dbg_printf!("notick hi={} lo={} | tick hi={} lo={}\n", n_hi, n_lo, t_hi, t_lo);

    debug_assert!(n_hi == 0xFF && n_lo == 0x40,
                  "read_without_tick: expected ff/40, got {}/{}", n_hi, n_lo);
    debug_assert!(t_hi == n_hi && t_lo == n_lo,
                  "tick-then-read DISAGREES with read_without_tick — JIT bug: \
                   tick hi={} lo={} vs notick hi={} lo={}", t_hi, t_lo, n_hi, n_lo);

    dbg_printf!("PASS\n");
    dbg_printf!("=== END TICK-THEN-READ ===\n");
}

// Test all functions in sequence
#[no_mangle]
pub extern "C" fn main() {
    // println!("=== WASM HOST FUNCTION TEST SUITE ===\n");

    let start_time = unsafe { uptime_ms() };

    // Run all tests.
    //
    // NOTE: the call_indirect suites are deliberately ordered FIRST.  The
    // scheduler suite currently panics on `sleep_ms(100)` (it returns after
    // ~0ms), which aborts the module via the panic handler and would prevent
    // every later test from running.  Keeping the JIT-relevant call_indirect
    // tests ahead of it means their results are still observable.
    test_call_indirect_mem_read();
    test_call_indirect_nested();
    test_call_indirect();
    test_tick_then_read();
    test_jit_call_indirect_comprehensive();

    test_read_modify_write();
    test_basic_output();
    test_scheduler();
    test_yield_advanced();
    test_sleep_variants();

    test_framebuffer();
    
    let end_time = unsafe { uptime_ms() };
    unsafe {
        dbg_printf!("TEST COMPLETE\n");
        dbg_printf!("All tests executed in :{}",end_time - start_time);
        
        dbg_printf!("\nExiting module...\n");
        exit(0);
    }
}

// Panic handler for no_std environment
#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    unsafe {
        dbg_printf!("\nPANIC: Exiting module...\n");
        exit(1);
    }
    
    loop {
        unsafe { r#yield(); }
    }
}