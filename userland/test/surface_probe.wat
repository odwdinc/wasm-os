(module
  ;; ── DE-epic Sprint 3 probe: GUI window surfaces (docs/DE_Agile_plan.md) ─────
  ;; Exercises the new surface host functions from a live task and self-checks
  ;; the results, printing `SURFACE_PROBE PASS` / `FAIL` on serial:
  ;;
  ;;   surface_probe  (shell command → task-run surface_probe.wasm)
  ;;
  ;;   1. task_self     — the probe's own pool handle
  ;;   2. win_attach    — attach a 2×2 surface to it (expect a slot ≥ 0)
  ;;   3. win_version   — a fresh surface reads version 0
  ;;   4. fb_blit       — the probe's own blit is REDIRECTED into the surface
  ;;                      (the version must bump; the global FB is untouched)
  ;;   5. win_blit      — composite the surface into the FB, scaled 2×2 → 4×4
  ;;   6. fb_pixel      — nearest-neighbour: each source pixel lands as a 2×2
  ;;                       block (red/green/blue/white corners asserted)
  ;;   7. error matrix  — bad size / over-max size → -1, invalid surface blit →
  ;;                      -1, out-of-range version → 0
  ;;
  ;; Every check bumps a failure counter; the final line is the verdict.

  (import "env" "print"        (func $print       (param i32 i32)))
  (import "env" "print_int"    (func $print_int   (param i32)))
  (import "env" "task_self"    (func $task_self   (result i32)))
  (import "env" "win_attach"   (func $win_attach  (param i32 i32 i32) (result i32)))
  (import "env" "win_blit"     (func $win_blit    (param i32 i32 i32 i32 i32) (result i32)))
  (import "env" "win_version"  (func $win_version (param i32) (result i32)))
  (import "env" "fb_blit"      (func $fb_blit     (param i32 i32 i32)))
  (import "env" "fb_pixel"     (func $fb_pixel    (param i32 i32) (result i32)))

  (memory 1)

  (global $fails (mut i32) (i32.const 0))

  ;; ── Memory layout ───────────────────────────────────────────────────────────
  ;;  6000..6016   the 2×2 test frame (u32 LE 0x00RRGGBB = the fb_blit layout)
  ;;  6400+        NUL-terminated output labels (32 B apart)

  (data (i32.const 6400) "SURFACE_PROBE self = \00")
  (data (i32.const 6432) "SURFACE_PROBE attach = \00")
  (data (i32.const 6464) "SURFACE_PROBE v0 = \00")
  (data (i32.const 6496) "SURFACE_PROBE v1 = \00")
  (data (i32.const 6528) "SURFACE_PROBE blit = \00")
  (data (i32.const 6560) "SURFACE_PROBE px_red = \00")
  (data (i32.const 6592) "SURFACE_PROBE px_green = \00")
  (data (i32.const 6624) "SURFACE_PROBE px_blue = \00")
  (data (i32.const 6656) "SURFACE_PROBE px_white = \00")
  (data (i32.const 6688) "SURFACE_PROBE badsize = \00")
  (data (i32.const 6720) "SURFACE_PROBE oversize = \00")
  (data (i32.const 6752) "SURFACE_PROBE badblit = \00")
  (data (i32.const 6784) "SURFACE_PROBE badver = \00")
  (data (i32.const 6816) "SURFACE_PROBE PASS\00")
  (data (i32.const 6848) "SURFACE_PROBE FAIL\00")
  (data (i32.const 6880) "SURFACE_PROBE fails = \00")

  ;; ── Helpers (same idiom as de_probe.wat) ────────────────────────────────────

  (func $zlen (param $p i32) (result i32) (local $n i32)
    (block $done
      (loop $l
        (if (i32.eqz (i32.load8_u (i32.add (local.get $p) (local.get $n))))
          (then (br $done)))
        (local.set $n (i32.add (local.get $n) (i32.const 1)))
        (br $l)))
    (local.get $n))

  ;; Print the NUL-terminated label, then $val as decimal.
  (func $emit (param $label i32) (param $val i32)
    (call $print (local.get $label) (call $zlen (local.get $label)))
    (call $print_int (local.get $val)))

  (func $bump
    (global.set $fails (i32.add (global.get $fails) (i32.const 1))))

  (func $check (param $got i32) (param $want i32)
    (if (i32.ne (local.get $got) (local.get $want)) (then (call $bump))))

  (func $check_ge (param $got i32) (param $min i32)
    (if (i32.lt_s (local.get $got) (local.get $min)) (then (call $bump))))

  ;; ── Main ────────────────────────────────────────────────────────────────────

  (func (export "main")
    (local $handle i32)   ;; own pool handle
    (local $surf i32)     ;; attached surface index
    (local $v i32)        ;; version readings
    (local $r i32)        ;; host-fn results
    (local $px i32)       ;; fb_pixel readings

    ;; Build the 2×2 test frame at 6000.  A wasm i32.store writes little-endian,
    ;; so storing 0x00RRGGBB yields exactly the [B,G,R,0] byte layout fb_blit
    ;; expects — no byte-escape gymnastics needed.
    (i32.store (i32.const 6000) (i32.const 0x00FF0000))  ;; (0,0) red
    (i32.store (i32.const 6004) (i32.const 0x0000FF00))  ;; (1,0) green
    (i32.store (i32.const 6008) (i32.const 0x000000FF))  ;; (0,1) blue
    (i32.store (i32.const 6012) (i32.const 0x00FFFFFF))  ;; (1,1) white

    ;; 1. own handle
    (local.set $handle (call $task_self))
    (call $emit (i32.const 6400) (local.get $handle))

    ;; 2. attach a 2×2 surface to our own slot
    (local.set $surf (call $win_attach (local.get $handle) (i32.const 2) (i32.const 2)))
    (call $emit (i32.const 6432) (local.get $surf))
    (call $check_ge (local.get $surf) (i32.const 0))

    ;; 3. a fresh surface reads version 0
    (local.set $v (call $win_version (local.get $surf)))
    (call $emit (i32.const 6464) (local.get $v))
    (call $check (local.get $v) (i32.const 0))

    ;; 4. our own fb_blit is redirected into the surface — the version bumps.
    ;;    (If redirection were broken the blit would hit the global FB and the
    ;;    version would stay 0, which step 5 catches.)
    (call $fb_blit (i32.const 6000) (i32.const 2) (i32.const 2))
    (local.set $v (call $win_version (local.get $surf)))
    (call $emit (i32.const 6496) (local.get $v))
    (call $check_ge (local.get $v) (i32.const 1))

    ;; 5. composite the surface into the FB, scaled 2×2 → 4×4 at (100,100)
    (local.set $r (call $win_blit (local.get $surf)
                      (i32.const 100) (i32.const 100) (i32.const 4) (i32.const 4)))
    (call $emit (i32.const 6528) (local.get $r))
    (call $check (local.get $r) (i32.const 0))

    ;; 6. nearest-neighbour: src pixel (x,y) → dst block.  Sample one pixel from
    ;;    each 2×2 quadrant of the 4×4 destination.
    (local.set $px (call $fb_pixel (i32.const 100) (i32.const 100)))
    (call $emit (i32.const 6560) (local.get $px))
    (call $check (local.get $px) (i32.const 0x00FF0000))       ;; red   (top-left)

    (local.set $px (call $fb_pixel (i32.const 102) (i32.const 100)))
    (call $emit (i32.const 6592) (local.get $px))
    (call $check (local.get $px) (i32.const 0x0000FF00))       ;; green (top-right)

    (local.set $px (call $fb_pixel (i32.const 100) (i32.const 102)))
    (call $emit (i32.const 6624) (local.get $px))
    (call $check (local.get $px) (i32.const 0x000000FF))       ;; blue  (bottom-left)

    (local.set $px (call $fb_pixel (i32.const 102) (i32.const 102)))
    (call $emit (i32.const 6656) (local.get $px))
    (call $check (local.get $px) (i32.const 0x00FFFFFF))       ;; white (bottom-right)

    ;; 7. error matrix
    (local.set $r (call $win_attach (local.get $handle) (i32.const 0) (i32.const 5)))
    (call $emit (i32.const 6688) (local.get $r))
    (call $check (local.get $r) (i32.const -1))                ;; zero width

    (local.set $r (call $win_attach (local.get $handle) (i32.const 9999) (i32.const 5)))
    (call $emit (i32.const 6720) (local.get $r))
    (call $check (local.get $r) (i32.const -1))                ;; over max

    (local.set $r (call $win_blit (i32.const 99)
                      (i32.const 0) (i32.const 0) (i32.const 4) (i32.const 4)))
    (call $emit (i32.const 6752) (local.get $r))
    (call $check (local.get $r) (i32.const -1))                ;; invalid surface

    (local.set $r (call $win_version (i32.const 99)))
    (call $emit (i32.const 6784) (local.get $r))
    (call $check (local.get $r) (i32.const 0))                 ;; out of range

    ;; ── Verdict ───────────────────────────────────────────────────────────────
    (if (i32.eqz (global.get $fails))
      (then (call $print (i32.const 6816) (i32.const 18)))     ;; "SURFACE_PROBE PASS"
      (else (call $print (i32.const 6848) (i32.const 18))))    ;; "SURFACE_PROBE FAIL"
    (call $print (i32.const 6880) (i32.const 20))              ;; "SURFACE_PROBE fails = "
    (call $print_int (global.get $fails))
  )
)