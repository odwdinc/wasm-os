(module
  ;; term — E9 terminal-like app (Sprint 2).
  ;;
  ;; A console task: the WM spawns icon-clicked apps with console capture on
  ;; and focuses them, so typed keys arrive via env.input_next (the kbdtest
  ;; path) and everything printed lands in the WM's terminal-style window.
  ;; Line editing: printable 32-126 append + echo, backspace (keycode 8)
  ;; deletes + echoes "\b \b", Enter (13) executes.
  ;;
  ;; Commands:
  ;;   help        — the list above
  ;;   ls          — fs_list, one name per line.  Names are path-qualified
  ;;                 (E9), so folders show up as "apps/" prefixes.
  ;;   run <app>   — task_spawn(<app>, no args, no capture); prints the pool
  ;;                 handle.  The spawned task runs, but the WM does not open
  ;;                 windows for task-spawned tasks (a known E4 gap), so its
  ;;                 output goes to serial, not a window.
  ;;
  ;; Runs until its window closes (kernel kill).  Event packing is the
  ;; kernel's: (kind << 32) | (a << 16) | b.
  (import "env" "print"      (func $print      (param i32 i32)))
  (import "env" "print_char" (func $print_char (param i32)))
  (import "env" "print_int"  (func $print_int  (param i32)))
  (import "env" "input_next" (func $input_next (result i64)))
  (import "env" "yield"      (func $yield))
  (import "env" "fs_list"    (func $fs_list    (param i32 i32) (result i32)))
  (import "env" "task_spawn" (func $task_spawn (param i32 i32 i32 i32 i32) (result i32)))

  (memory 1)

  ;; 0..512      line buffer (cap 250 chars)
  ;; 600..3160   fs_list scratch (64 records x 40 bytes)
  (data (i32.const 4096) "term: type 'help' for commands\n")   ;; 31
  (data (i32.const 4160) "> ")                                  ;; 2
  (data (i32.const 4200) "commands: help  ls  run <app>\n")    ;; 30
  (data (i32.const 4256) "term: unknown command\n")            ;; 22
  (data (i32.const 4320) "\n")                                  ;; 1
  (data (i32.const 4352) "spawned handle ")                    ;; 15
  (data (i32.const 4400) "run: failed\n")                      ;; 12
  (data (i32.const 4448) "\08 \08")                            ;; backspace echo, 3
  (data (i32.const 4512) "help")                               ;; 4
  (data (i32.const 4544) "ls")                                 ;; 2
  (data (i32.const 4576) "run")                                ;; 3
  (data (i32.const 4640) "run: missing name\n")                ;; 18

  ;; $eq(a, b, n) → 1 if the first n bytes at a and b are equal.
  (func $eq (param $a i32) (param $b i32) (param $n i32) (result i32)
    (local $i i32)
    (loop $l
      (if (i32.ne (i32.load8_u (i32.add (local.get $a) (local.get $i)))
                  (i32.load8_u (i32.add (local.get $b) (local.get $i))))
        (then (return (i32.const 0))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $l (i32.lt_u (local.get $i) (local.get $n))))
    (i32.const 1))

  (func $prompt (call $print (i32.const 4160) (i32.const 2)))
  (func $nl     (call $print (i32.const 4320) (i32.const 1)))

  ;; ls: every fs_list record's name (NUL-padded to 32), one per line.
  (func $do_ls
    (local $n i32)
    (local $i i32)
    (local $j i32)
    (local.set $n (call $fs_list (i32.const 600) (i32.const 64)))
    (block $done
      (loop $lw
        (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
        ;; name length = position of the first NUL (capped at 32)
        (local.set $j (i32.const 0))
        (block $nul
          (loop $ln
            (br_if $nul (i32.ge_u (local.get $j) (i32.const 32)))
            (br_if $nul (i32.eqz (i32.load8_u
              (i32.add (i32.add (i32.const 600)
                                (i32.mul (local.get $i) (i32.const 40)))
                       (local.get $j)))))
            (local.set $j (i32.add (local.get $j) (i32.const 1)))
            (br $ln)))
        (call $print
          (i32.add (i32.const 600) (i32.mul (local.get $i) (i32.const 40)))
          (local.get $j))
        (call $nl)
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $lw))))

  ;; run <name>: spawn with no args and no capture; report the handle.
  (func $do_run (param $p i32) (param $n i32)
    (local $h i32)
    (local.set $h (call $task_spawn (local.get $p) (local.get $n)
                                    (i32.const 0) (i32.const 0) (i32.const 0)))
    (if (i32.lt_s (local.get $h) (i32.const 0))
      (then (call $print (i32.const 4400) (i32.const 12)))
      (else
        (call $print (i32.const 4352) (i32.const 15))
        (call $print_int (local.get $h))
        (call $nl))))

  ;; Execute one line: exact command match (length + bytes), "run" prefix.
  (func $execute (param $p i32) (param $n i32)
    (local $q i32)
    (local $m i32)
    (if (i32.eqz (local.get $n))
      (then (call $prompt) (return)))
    (if (i32.and (i32.eq (local.get $n) (i32.const 4))
                 (call $eq (local.get $p) (i32.const 4512) (i32.const 4)))
      (then
        (call $print (i32.const 4200) (i32.const 30))
        (call $prompt)
        (return)))
    (if (i32.and (i32.eq (local.get $n) (i32.const 2))
                 (call $eq (local.get $p) (i32.const 4544) (i32.const 2)))
      (then
        (call $do_ls)
        (call $prompt)
        (return)))
    (if (i32.and (i32.ge_u (local.get $n) (i32.const 4))
                 (call $eq (local.get $p) (i32.const 4576) (i32.const 3)))
      (then
        ;; name = the rest after "run", skipping leading spaces
        (local.set $q (i32.add (local.get $p) (i32.const 3)))
        (local.set $m (i32.sub (local.get $n) (i32.const 3)))
        (block $ns
          (loop $sp
            (br_if $ns (i32.eqz (local.get $m)))
            (br_if $ns (i32.ne (i32.load8_u (local.get $q)) (i32.const 32)))
            (local.set $q (i32.add (local.get $q) (i32.const 1)))
            (local.set $m (i32.sub (local.get $m) (i32.const 1)))
            (br $sp)))
        (if (i32.eqz (local.get $m))
          (then (call $print (i32.const 4640) (i32.const 18)))
          (else (call $do_run (local.get $q) (local.get $m))))
        (call $prompt)
        (return)))
    (call $print (i32.const 4256) (i32.const 22))
    (call $prompt))

  (func (export "main")
    (local $ev i64)
    (local $kind i32)
    (local $a i32)
    (local $b i32)
    (local $len i32)
    (call $print (i32.const 4096) (i32.const 31))   ;; banner
    (call $prompt)
    (loop $loop
      (call $yield)
      ;; 0 = queue empty → keep polling.
      (local.set $ev (call $input_next))
      (br_if $loop (i64.eqz (local.get $ev)))
      (local.set $kind
        (i32.and
          (i32.wrap_i64 (i64.shr_u (local.get $ev) (i64.const 32)))
          (i32.const 0xFFFF)))
      (local.set $a
        (i32.and
          (i32.wrap_i64 (i64.shr_u (local.get $ev) (i64.const 16)))
          (i32.const 0xFFFF)))
      (local.set $b
        (i32.and (i32.wrap_i64 (local.get $ev)) (i32.const 0xFFFF)))

      ;; kind 1 = key; mouse events (2/3) are ignored — a terminal has no
      ;; pointer.  Key *releases* (bit 15 of the modifiers word) are ignored
      ;; too: the kernel queues release edges to the focused task so held
      ;; bindings can see them, and a terminal must not echo them as presses.
      (if (i32.and (i32.eq (local.get $kind) (i32.const 1))
                   (i32.eqz (i32.and (local.get $b) (i32.const 0x8000))))
        (then
          (if (i32.and (i32.ge_u (local.get $a) (i32.const 32))
                       (i32.le_u (local.get $a) (i32.const 126)))
            (then
              ;; printable: append + echo (line cap 250)
              (if (i32.lt_u (local.get $len) (i32.const 250))
                (then
                  (i32.store8 (local.get $len) (local.get $a))
                  (local.set $len (i32.add (local.get $len) (i32.const 1)))
                  (call $print_char (local.get $a)))))
            (else
              (if (i32.eq (local.get $a) (i32.const 8))       ;; backspace
                (then
                  (if (i32.gt_u (local.get $len) (i32.const 0))
                    (then
                      (local.set $len (i32.sub (local.get $len) (i32.const 1)))
                      (call $print (i32.const 4448) (i32.const 3)))))
                (else
                  (if (i32.eq (local.get $a) (i32.const 13))  ;; Enter
                    (then
                      (call $nl)
                      (call $execute (i32.const 0) (local.get $len))
                      (local.set $len (i32.const 0))))))))))
      (br $loop)))
)