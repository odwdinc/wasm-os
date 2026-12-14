(module
  ;; ── E4-epic Sprint 2 probe (docs/E4_Window_server_protocol.md) ─────────────
  ;; Exercises the window protocol's *declare* plane from a live task and
  ;; self-checks the results, printing `WIN_PROBE PASS` / `WIN_PROBE FAIL`:
  ;;
  ;;   win_probe   (shell command → task-run win_probe.wasm)
  ;;
  ;; Run under `task-run` with NO window server, which is the configuration
  ;; that matters most: it is the path `task-run nes.wasm` takes, and the one
  ;; a wrong `win_open` would silently break (frames redirected into a surface
  ;; nobody composites → nothing on screen at all).
  ;;
  ;;   1. win_present  — 0, no task holds GUI mode
  ;;   2. win_open     — **-1**, refused with no window server  ← the guard
  ;;   3. win_open     — -1 for zero dims and for oversized dims
  ;;   4. win_attach   — a live self-attach succeeds (the WM-initiated path)
  ;;   5. win_attach   — -1 for an out-of-range handle
  ;;   6. win_list     — 1 record, and it names this task, its surface and size
  ;;   7. win_attach   — **-1 against a dead handle** (the liveness guard E4
  ;;                     Sprint 2 added; before it, a dead slot took a surface
  ;;                     that would never be composited nor detached)
  ;;
  ;; Every check bumps a failure counter; the final line is the verdict.

  (import "env" "print"        (func $print       (param i32 i32)))
  (import "env" "print_int"    (func $print_int   (param i32)))
  (import "env" "sleep_ms"     (func $sleep_ms    (param i32)))
  (import "env" "task_spawn"   (func $task_spawn  (param i32 i32 i32 i32 i32) (result i32)))
  (import "env" "task_kill"    (func $task_kill   (param i32) (result i32)))
  (import "env" "task_self"    (func $task_self   (result i32)))
  (import "env" "win_present"  (func $win_present (result i32)))
  (import "env" "win_open"     (func $win_open    (param i32 i32) (result i32)))
  (import "env" "win_list"     (func $win_list    (param i32 i32) (result i32)))
  (import "env" "win_attach"   (func $win_attach  (param i32 i32 i32) (result i32)))

  (memory 1)

  (global $fails (mut i32) (i32.const 0))

  ;; ── Memory layout ───────────────────────────────────────────────────────────
  ;;  2048..2304   win_list scratch (16 entries × 16 bytes)
  ;;  4096..4608   NUL-terminated output labels (32-byte stride)
  ;;  6144         "hello.wasm" (NUL-terminated)

  (data (i32.const 6144) "hello.wasm\00")

  (data (i32.const 4096) "WIN_PROBE present = \00")
  (data (i32.const 4128) "WIN_PROBE open_nowm = \00")
  (data (i32.const 4160) "WIN_PROBE open_zerodims = \00")
  (data (i32.const 4192) "WIN_PROBE open_huge = \00")
  (data (i32.const 4224) "WIN_PROBE self = \00")
  (data (i32.const 4256) "WIN_PROBE attach_self = \00")
  (data (i32.const 4288) "WIN_PROBE attach_oob = \00")
  (data (i32.const 4320) "WIN_PROBE list_count = \00")
  (data (i32.const 4352) "WIN_PROBE rec_handle = \00")
  (data (i32.const 4384) "WIN_PROBE rec_surf = \00")
  (data (i32.const 4416) "WIN_PROBE rec_w = \00")
  (data (i32.const 4448) "WIN_PROBE rec_h = \00")
  (data (i32.const 4480) "WIN_PROBE attach_dead = \00")
  (data (i32.const 4512) "WIN_PROBE list_after_kill = \00")
  (data (i32.const 4544) "WIN_PROBE PASS\00")
  (data (i32.const 4576) "WIN_PROBE FAIL\00")
  (data (i32.const 4608) " failures = \00")

  ;; ── Helpers ─────────────────────────────────────────────────────────────────

  ;; Length of the NUL-terminated string at $p.
  (func $zlen (param $p i32) (result i32) (local $n i32)
    (block $done
      (loop $l
        (if (i32.eqz (i32.load8_u (i32.add (local.get $p) (local.get $n))))
          (then (br $done)))
        (local.set $n (i32.add (local.get $n) (i32.const 1)))
        (br $l)))
    (local.get $n))

  ;; Print the NUL-terminated label, then $val as decimal + newline.
  (func $emit (param $label i32) (param $val i32)
    (call $print (local.get $label) (call $zlen (local.get $label)))
    (call $print_int (local.get $val)))

  ;; Bump the failure counter (every check calls this on mismatch).
  (func $bump
    (global.set $fails (i32.add (global.get $fails) (i32.const 1))))

  (func $check (param $got i32) (param $want i32)
    (if (i32.ne (local.get $got) (local.get $want)) (then (call $bump))))

  (func $check_ge (param $got i32) (param $min i32)
    (if (i32.lt_s (local.get $got) (local.get $min)) (then (call $bump))))

  ;; ── Main ────────────────────────────────────────────────────────────────────

  (func (export "main")
    (local $p i32)        ;; a host-fn result
    (local $self i32)     ;; own pool handle
    (local $n i32)        ;; win_list count
    (local $surf i32)     ;; surface index from the self-attach
    (local $h i32)        ;; spawned-then-killed handle
    (local $tries i32)

    ;; ── 1. No window server is present under a plain `task-run` ──────────────
    (local.set $p (call $win_present))
    (call $emit (i32.const 4096) (local.get $p))
    (call $check (local.get $p) (i32.const 0))

    ;; ── 2. THE GUARD: win_open must refuse when there is no desktop ──────────
    ;; If this ever returned a surface index, an app that self-attached would
    ;; have its fb_blit redirected into a surface nobody composites — and
    ;; `task-run nes.wasm` would render nothing at all.
    (local.set $p (call $win_open (i32.const 64) (i32.const 48)))
    (call $emit (i32.const 4128) (local.get $p))
    (call $check (local.get $p) (i32.const -1))

    ;; ── 3. Bad dimensions are refused too ────────────────────────────────────
    (local.set $p (call $win_open (i32.const 0) (i32.const 0)))
    (call $emit (i32.const 4160) (local.get $p))
    (call $check (local.get $p) (i32.const -1))
    (local.set $p (call $win_open (i32.const 4096) (i32.const 48)))
    (call $emit (i32.const 4192) (local.get $p))
    (call $check (local.get $p) (i32.const -1))

    ;; ── 4. A live self-attach still works (the WM-initiated path) ────────────
    (local.set $self (call $task_self))
    (call $emit (i32.const 4224) (local.get $self))
    (call $check_ge (local.get $self) (i32.const 0))
    (local.set $surf (call $win_attach (local.get $self) (i32.const 64) (i32.const 48)))
    (call $emit (i32.const 4256) (local.get $surf))
    (call $check_ge (local.get $surf) (i32.const 0))

    ;; ── 5. An out-of-range handle is refused ─────────────────────────────────
    (local.set $p (call $win_attach (i32.const 999) (i32.const 64) (i32.const 48)))
    (call $emit (i32.const 4288) (local.get $p))
    (call $check (local.get $p) (i32.const -1))

    ;; ── 6. win_list names this task, its surface and its size ────────────────
    ;; Record: handle u32 | surf u32 | native_w u16 | native_h u16 (16 B).
    (local.set $n (call $win_list (i32.const 2048) (i32.const 16)))
    (call $emit (i32.const 4320) (local.get $n))
    (call $check (local.get $n) (i32.const 1))
    (if (i32.gt_s (local.get $n) (i32.const 0))
      (then
        (local.set $p (i32.load (i32.const 2048)))
        (call $emit (i32.const 4352) (local.get $p))
        (call $check (local.get $p) (local.get $self))
        (local.set $p (i32.load (i32.const 2052)))
        (call $emit (i32.const 4384) (local.get $p))
        (call $check (local.get $p) (local.get $surf))
        (local.set $p (i32.load16_u (i32.const 2056)))
        (call $emit (i32.const 4416) (local.get $p))
        (call $check (local.get $p) (i32.const 64))
        (local.set $p (i32.load16_u (i32.const 2058)))
        (call $emit (i32.const 4448) (local.get $p))
        (call $check (local.get $p) (i32.const 48))))

    ;; ── 7. THE LIVENESS GUARD: a dead handle takes no surface ────────────────
    ;; Spawn a task, kill it, then try to attach to the handle it left behind.
    ;; Before E4 Sprint 2 `win_attach` only range-checked, so this would have
    ;; claimed a surface slot that is never composited and never detached.
    (local.set $h (call $task_spawn (i32.const 6144) (i32.const 10)
                                    (i32.const 0) (i32.const 0) (i32.const 0)))
    (if (i32.ge_s (local.get $h) (i32.const 0))
      (then
        (drop (call $task_kill (local.get $h)))
        ;; Wait for the destroy funnel to finish before probing the slot.
        (local.set $tries (i32.const 0))
        (block $done
          (loop $lw
            (local.set $p (call $win_attach (local.get $h) (i32.const 64) (i32.const 48)))
            (br_if $done (i32.eq (local.get $p) (i32.const -1)))
            (call $sleep_ms (i32.const 10))
            (local.set $tries (i32.add (local.get $tries) (i32.const 1)))
            (br_if $lw (i32.lt_s (local.get $tries) (i32.const 50)))))
        (call $emit (i32.const 4480) (local.get $p))
        (call $check (local.get $p) (i32.const -1))))

    ;; The killed task never owned a surface, so the list is unchanged.
    (local.set $n (call $win_list (i32.const 2048) (i32.const 16)))
    (call $emit (i32.const 4512) (local.get $n))
    (call $check (local.get $n) (i32.const 1))

    ;; ── Verdict ───────────────────────────────────────────────────────────────
    (if (i32.eqz (global.get $fails))
      (then (call $print (i32.const 4544) (i32.const 15)))
      (else
        (call $print (i32.const 4576) (i32.const 15))
        (call $emit (i32.const 4608) (global.get $fails))))))