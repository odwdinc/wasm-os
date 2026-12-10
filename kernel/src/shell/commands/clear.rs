pub fn run() {
    crate::print!("{}{}", crate::vga::CLEAR_SCREEN, crate::vga::CURSOR_POSITION);
}
