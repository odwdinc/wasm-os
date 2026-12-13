(module
  ;; ── E3-epic Sprint 1 probe: the audio host API ─────────────────────────────
  ;; Exercises every new host function from a live task and self-checks the
  ;; results, printing `AUDIO_PROBE PASS` / `AUDIO_PROBE FAIL` on serial:
  ;;
  ;;   audio_probe  (shell command → task-run audio_probe.wasm)
  ;;
  ;;   1. audio.tone(440, 0)  — a valid frequency returns a positive divisor
  ;;   2. audio.tone(0, 0)    — invalid (0) returns -1
  ;;   3. audio.tone(99999, 0)— invalid (> 20 kHz) returns -1
  ;;   4. audio.tone(440, 1)  — a timed tone returns a positive divisor
  ;;   5. audio.active()      — 1 while a tone is on
  ;;   6. audio.mute()        — 0; after mute, active() is 0
  ;;   7. audio.volume(50)    — 0 (accepted)
  ;;   8. audio.volume(200)   — 0 (clamped, still accepted)
  ;;   9. audio.play(...)     — queues samples; pcm_len grows
  ;;  10. audio.play OOB      — a bad pointer returns -1
  ;;  11. audio.pcm_len()     — reflects the ring
  ;;
  ;; Every check bumps a failure counter; the final line is the verdict.
  ;; The probe leaves the speaker gated off (mute) and the ring drained, so a
  ;; later golden check is unaffected.

  (import "env" "print"       (func $print       (param i32 i32)))
  (import "env" "print_int"   (func $print_int   (param i32)))
  (import "audio" "tone"      (func $tone        (param i32 i32) (result i32)))
  (import "audio" "play"      (func $play        (param i32 i32 i32) (result i32)))
  (import "audio" "volume"    (func $volume      (param i32) (result i32)))
  (import "audio" "mute"      (func $mute        (result i32)))
  (import "audio" "active"    (func $active      (result i32)))
  (import "audio" "pcm_len"   (func $pcm_len     (result i32)))

  (memory 1)

  (global $fails (mut i32) (i32.const 0))

  ;; ── Memory layout ───────────────────────────────────────────────────────────
  ;; 0   : label strings (one concatenated blob, offsets below)
  ;; 240 : PCM sample buffer (16 i16 samples = 32 bytes) — a rising ramp

  ;; Labels, laid out contiguously; each check passes the exact offset+length.
  (data (i32.const 0)
    "tone(440,0) divisor > 0"        ;; 0  (23)
    "tone(0,0) == -1"                ;; 23 (15)
    "tone(99999,0) == -1"            ;; 38 (19)
    "tone(440,1) divisor > 0"        ;; 57 (23)
    "active() == 1"                  ;; 80 (13)
    "mute() == 0"                    ;; 93 (11)
    "after mute active()==0"         ;; 104 (22)
    "volume(50) == 0"                ;; 126 (15)
    "volume(200) == 0"               ;; 141 (16)
    "play queued == 16"              ;; 157 (17)
    "pcm_len == 16"                  ;; 174 (13)
    "play OOB == -1"                 ;; 187 (14)
    "AUDIO_PROBE PASS\n"             ;; 201 (17)
    "AUDIO_PROBE FAIL\n")            ;; 218 (17)

  ;; A small PCM buffer: a rising ramp of 16 i16 samples (32 bytes).  Enough to
  ;; prove the copy-into-ring path without being audible on its own.
  (data (i32.const 240)
    "\00\00\01\00\02\00\03\00\04\00\05\00\06\00\07\00\08\00\09\00\0a\00\0b\00\0c\00\0d\00\0e\00\0f\00")

  (func $bump (global.set $fails (i32.add (global.get $fails) (i32.const 1))))

  ;; expect(cond, label_ptr, label_len) — bump $fails when cond is false.
  (func $expect (param $cond i32) (param $lp i32) (param $ll i32)
    (if (i32.eqz (local.get $cond))
      (then
        (call $print (local.get $lp) (local.get $ll))
        (call $bump))))

  (func $expect_i32 (param $got i32) (param $want i32) (param $lp i32) (param $ll i32)
    (call $expect (i32.eq (local.get $got) (local.get $want)) (local.get $lp) (local.get $ll)))

  (func $expect_pos (param $got i32) (param $lp i32) (param $ll i32)
    (call $expect (i32.gt_s (local.get $got) (i32.const 0)) (local.get $lp) (local.get $ll)))

  (func $expect_neg (param $got i32) (param $lp i32) (param $ll i32)
    (call $expect (i32.lt_s (local.get $got) (i32.const 0)) (local.get $lp) (local.get $ll)))

  (func (export "main")
    ;; 1. a valid frequency returns a positive divisor.
    (call $expect_pos (call $tone (i32.const 440) (i32.const 0))
      (i32.const 0) (i32.const 23))

    ;; 2. frequency 0 is invalid → -1.
    (call $expect_neg (call $tone (i32.const 0) (i32.const 0))
      (i32.const 23) (i32.const 15))

    ;; 3. frequency over 20 kHz is invalid → -1.
    (call $expect_neg (call $tone (i32.const 99999) (i32.const 0))
      (i32.const 38) (i32.const 19))

    ;; 4. a timed tone returns a positive divisor.
    (call $expect_pos (call $tone (i32.const 440) (i32.const 1))
      (i32.const 57) (i32.const 23))

    ;; 5. active() is 1 while a tone is on.
    (call $expect_i32 (call $active) (i32.const 1)
      (i32.const 80) (i32.const 13))

    ;; 6. mute() returns 0; after it, active() is 0.
    (call $expect_i32 (call $mute) (i32.const 0)
      (i32.const 93) (i32.const 11))
    (call $expect_i32 (call $active) (i32.const 0)
      (i32.const 104) (i32.const 22))

    ;; 7/8. volume accepts in-range and out-of-range levels.
    (call $expect_i32 (call $volume (i32.const 50)) (i32.const 0)
      (i32.const 126) (i32.const 15))
    (call $expect_i32 (call $volume (i32.const 200)) (i32.const 0)
      (i32.const 141) (i32.const 16))

    ;; 9. play queues samples; pcm_len reflects them.
    ;;    16 samples at rate 44100 → queued == 16, pcm_len == 16.
    (call $expect_i32 (call $play (i32.const 240) (i32.const 16) (i32.const 44100))
      (i32.const 16)
      (i32.const 157) (i32.const 17))
    (call $expect_i32 (call $pcm_len) (i32.const 16)
      (i32.const 174) (i32.const 13))

    ;; 10. a bad pointer returns -1.
    (call $expect_neg (call $play (i32.const 0x7FFFFFFF) (i32.const 4) (i32.const 44100))
      (i32.const 187) (i32.const 14))

    ;; 11. verdict.
    (if (i32.eqz (global.get $fails))
      (then (call $print (i32.const 201) (i32.const 17)))
      (else (call $print (i32.const 218) (i32.const 17))))
  )
)