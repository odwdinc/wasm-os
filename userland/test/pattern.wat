;; E6 epic regression: the desktop-pattern host fn.  `env.fb_pattern(x, y, w, h,
;; fg, bg)` fills a 2x2 checkerboard — pixel (x, y) is `bg` when
;; ((x>>1) ^ (y>>1)) & 1 == 0, else `fg` (kernel/src/vga.rs fill_pattern).
;; High-contrast colors so the parity is unambiguous, read back with fb_pixel;
;; prints PATTERN PASS / PATTERN FAIL on serial.  Run: `run pattern.wasm`.
(module
  (import "env" "fb_pattern" (func $fb_pattern (param i32 i32 i32 i32 i32 i32)))
  (import "env" "fb_pixel" (func $fb_pixel (param i32 i32) (result i32)))
  (import "env" "print" (func $print (param i32 i32)))
  (memory 1)
  (data (i32.const 0) "PATTERN PASS\n")
  (data (i32.const 16) "PATTERN FAIL\n")

  (func (export "main") (local $ok i32)
    (call $fb_pattern
      (i32.const 100) (i32.const 100) (i32.const 8) (i32.const 8)
      (i32.const 0xFFFFFF) (i32.const 0x000000))
    ;; (100,100): (50^50)&1 = 0 -> bg.  (102,100): (51^50)&1 = 1 -> fg.
    ;; (100,102): (50^51)&1 = 1 -> fg.  (101,101): (50^50)&1 = 0 -> bg.
    (local.set $ok (i32.eq (call $fb_pixel (i32.const 100) (i32.const 100)) (i32.const 0x000000)))
    (local.set $ok (i32.and (local.get $ok)
      (i32.eq (call $fb_pixel (i32.const 102) (i32.const 100)) (i32.const 0xFFFFFF))))
    (local.set $ok (i32.and (local.get $ok)
      (i32.eq (call $fb_pixel (i32.const 100) (i32.const 102)) (i32.const 0xFFFFFF))))
    (local.set $ok (i32.and (local.get $ok)
      (i32.eq (call $fb_pixel (i32.const 101) (i32.const 101)) (i32.const 0x000000))))
    (if (local.get $ok)
      (then (call $print (i32.const 0) (i32.const 13)))
      (else (call $print (i32.const 16) (i32.const 13)))))
)