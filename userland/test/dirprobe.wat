(module
  ;; dirprobe — E9 folder-support regression fixture (Sprint 1).
  ;;
  ;; The boot loader registers files from FAT subdirectories under their
  ;; path-qualified names ("apps/hello.wasm"), so fs_read, fs_size and
  ;; task_spawn reach any depth with no path parsing of their own.  This
  ;; probe asserts the whole chain against the packed `apps/` folder:
  ;;   1. fs_list contains the path-qualified entry "apps/hello.wasm"
  ;;   2. fs_read("apps/hello.wasm") returns > 0 bytes
  ;;   3. fs_read of a missing path returns -1
  ;;   4. task_spawn("apps/fib") succeeds (handle >= 0); kill it after
  ;; Prints DIRPROBE PASS / DIRPROBE FAIL on serial.
  (import "env" "fs_list"    (func $fs_list    (param i32 i32) (result i32)))
  (import "env" "fs_read"    (func $fs_read    (param i32 i32 i32 i32) (result i32)))
  (import "env" "task_spawn" (func $task_spawn (param i32 i32 i32 i32 i32) (result i32)))
  (import "env" "task_kill"  (func $task_kill  (param i32) (result i32)))
  (import "env" "print"      (func $print      (param i32 i32)))
  (import "env" "print_int"  (func $print_int  (param i32)))

  (memory 1)

  (global $ok (mut i32) (i32.const 1))
  (func $fail (global.set $ok (i32.const 0)))

  ;; Memory map:
  ;;   0..2560    fs_list scratch (64 records x 40 bytes)
  ;;   4096..8192 fs_read destination
  (data (i32.const 8192) "apps/hello.wasm")  ;; 15 bytes
  (data (i32.const 8224) "apps/nope.wasm")   ;; 14 bytes
  (data (i32.const 8256) "apps/fib")         ;; 8 bytes  (spawn re-appends .wasm)
  (data (i32.const 8288) "\n")
  (data (i32.const 8320) "DIRPROBE PASS\n")  ;; 14 bytes
  (data (i32.const 8352) "DIRPROBE FAIL\n")  ;; 14 bytes
  (data (i32.const 9000) "fs_list n = ")
  (data (i32.const 9032) "fs_read hello = ")
  (data (i32.const 9064) "fs_read missing = ")
  (data (i32.const 9096) "spawn h = ")

  ;; 1 if record `$i` of the fs_list buffer is named "apps/hello.wasm".
  (func $rec_is_hello (param $i i32) (result i32)
    (local $j i32)
    (loop $l
      (if (i32.ne
            (i32.load8_u (i32.add (i32.mul (local.get $i) (i32.const 40))
                                  (local.get $j)))
            (i32.load8_u (i32.add (i32.const 8192) (local.get $j))))
        (then (return (i32.const 0))))
      (local.set $j (i32.add (local.get $j) (i32.const 1)))
      (br_if $l (i32.lt_u (local.get $j) (i32.const 15))))
    (i32.const 1))

  (func (export "main")
    (local $n i32)
    (local $i i32)
    (local $found i32)
    (local $rd i32)
    (local $h i32)

    ;; ── 1. fs_list contains the path-qualified entry ──────────────────────────
    (local.set $n (call $fs_list (i32.const 0) (i32.const 64)))
    (call $print (i32.const 9000) (i32.const 12))
    (call $print_int (local.get $n))
    (call $print (i32.const 8288) (i32.const 1))
    (block $done
      (loop $lw
        (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
        (if (call $rec_is_hello (local.get $i))
          (then
            (local.set $found (i32.const 1))
            (br $done)))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $lw)))
    (if (i32.eqz (local.get $found)) (then (call $fail)))

    ;; ── 2. fs_read from the subdirectory ──────────────────────────────────────
    (local.set $rd
      (call $fs_read (i32.const 8192) (i32.const 15)
                     (i32.const 4096) (i32.const 4096)))
    (call $print (i32.const 9032) (i32.const 16))
    (call $print_int (local.get $rd))
    (call $print (i32.const 8288) (i32.const 1))
    (if (i32.le_s (local.get $rd) (i32.const 0)) (then (call $fail)))

    ;; ── 3. a missing path reads -1 (fail loud, no silent zero) ────────────────
    (local.set $rd
      (call $fs_read (i32.const 8224) (i32.const 14)
                     (i32.const 4096) (i32.const 16)))
    (call $print (i32.const 9064) (i32.const 18))
    (call $print_int (local.get $rd))
    (call $print (i32.const 8288) (i32.const 1))
    (if (i32.ne (local.get $rd) (i32.const -1)) (then (call $fail)))

    ;; ── 4. task_spawn from the subdirectory ───────────────────────────────────
    (local.set $h
      (call $task_spawn (i32.const 8256) (i32.const 8)
                        (i32.const 0) (i32.const 0) (i32.const 0)))
    (call $print (i32.const 9096) (i32.const 10))
    (call $print_int (local.get $h))
    (call $print (i32.const 8288) (i32.const 1))
    (if (i32.lt_s (local.get $h) (i32.const 0)) (then (call $fail)))
    (drop (call $task_kill (local.get $h)))

    ;; ── verdict ───────────────────────────────────────────────────────────────
    (if (global.get $ok)
      (then (call $print (i32.const 8320) (i32.const 14)))
      (else (call $print (i32.const 8352) (i32.const 14)))))
)