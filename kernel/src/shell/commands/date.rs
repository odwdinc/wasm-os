// date — print the CMOS wall clock (E6 epic).
//
// The same driver the settings window's Date & Time row reads through
// `sys.now`; this command exists so the RTC path is checkable from the shell
// (and assertable in the QEMU test suite) without a GUI.

pub fn run() {
    let t = crate::drivers::rtc::read();
    if !t.valid {
        crate::println!("rtc: no valid date (dead battery / no RTC)");
        return;
    }
    crate::println!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.year, t.mon, t.mday, t.hour, t.min, t.sec
    );
}