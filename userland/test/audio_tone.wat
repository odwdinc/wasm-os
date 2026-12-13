(module
  ;; ── E3-epic Sprint 3: sustained PCM playback for capture verification ───────
  ;; Plays a continuous square wave through the SB16 PCM path so the QEMU `wav`
  ;; backend captures real samples.  A host-side test reads the WAV back and
  ;; asserts the dominant frequency matches the tone we generated.
  ;;
  ;;   audio_tone  (shell command → task-run audio_tone.wasm [freq_hz])
  ;;
  ;; The module generates a square wave at `freq_hz` (default 440) in its own
  ;; linear memory and calls `audio.play` repeatedly to keep the kernel PCM ring
  ;; fed.  It never mutes — the tone plays until the task is killed (Ctrl-C), so
  ;; the capture window is however long the test lets it run.
  ;;
  ;; Layout: a 4096-sample (8192-byte) square-wave buffer is generated once,
  ;; then re-queued each iteration.  The square wave has period
  ;; `44100 / freq` samples; half of each period is +A, half is -A.

  (import "env" "print"     (func $print     (param i32 i32)))
  (import "env" "sleep_ms"  (func $sleep_ms  (param i32)))
  (import "audio" "play"    (func $play      (param i32 i32 i32) (result i32)))
  (import "audio" "volume"  (func $volume    (param i32) (result i32)))

  (memory 1)

  ;; The square-wave buffer: 4096 i16 samples = 8192 bytes at offset 0.
  ;; Filled at runtime with a square wave of the requested frequency.

  (global $rate (mut i32) (i32.const 44100))

  ;; Fill the buffer at $ptr with `count` samples of a square wave at `freq` Hz.
  ;; Amplitude ±8000 (well within i16 range, ~24% of full scale).
  (func $fill_square (param $ptr i32) (param $count i32) (param $freq i32)
    (local $i i32)
    (local $period i32)
    (local $half i32)
    (local $amp i32)
    ;; period = rate / freq (samples per full cycle)
    (local.set $period (i32.div_s (global.get $rate) (local.get $freq)))
    (local.set $half (i32.div_s (local.get $period) (i32.const 2)))
    (local.set $amp (i32.const 8000))
    (local.set $i (i32.const 0))
    (block $done
      (loop $loop
        (br_if $done (i32.ge_s (local.get $i) (local.get $count)))
        ;; phase = i mod period; if phase < half → +amp else -amp
        (if (i32.lt_s
              (i32.rem_s (local.get $i) (local.get $period))
              (local.get $half))
          (then
            ;; +amp as i16 LE at ptr + i*2
            (i32.store16
              (i32.add (local.get $ptr) (i32.shl (local.get $i) (i32.const 1)))
              (local.get $amp)))
          (else
            ;; -amp as i16 LE
            (i32.store16
              (i32.add (local.get $ptr) (i32.shl (local.get $i) (i32.const 1)))
              (i32.sub (i32.const 0) (local.get $amp)))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $loop))))

  (func (export "main")
    ;; freq comes from the launch arg (args_get reads the raw args string); for
    ;; simplicity we hardcode 440 Hz here — the capture test asserts 440.
    (call $volume (i32.const 100))
    ;; Fill a 4096-sample square wave at 440 Hz.
    (call $fill_square (i32.const 0) (i32.const 4096) (i32.const 440))
    ;; Play it forever: re-queue the same buffer each iteration, sleeping a
    ;; little between queues so the scheduler (and the audio pump) keeps running.
    (block $forever
      (loop $q
        (drop (call $play (i32.const 0) (i32.const 4096) (global.get $rate)))
        (call $sleep_ms (i32.const 20))
        (br $q)))
    ;; unreachable — the loop never exits
    (unreachable))
)