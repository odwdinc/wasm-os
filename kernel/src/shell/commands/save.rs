// save — rewrite every file in the in-memory table to the FAT volume.
//
// `write`, `edit` (:w), and the `fs_write` host function already persist
// their changes immediately; `save` flushes the whole table in one pass.

pub fn run() {
    let n = crate::fs::save_to_fat();
    crate::println!("saved {} file(s) to FAT volume", n);
}
