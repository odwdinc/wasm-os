#!/usr/bin/env bash
# E1 Sprint 4 (item 1.10): the shadow-mode cross-check gate.
#
# Builds the kernel with the `jit_shadow` feature — every JIT-compiled *callee*
# call that the interpreter dispatches runs through the interpreter as well,
# and a disagreement prints `[jit_shadow] MISMATCH func N: jit=.. interp=..` —
# boots it headless, drives a small fixture set over serial, and fails if any
# MISMATCH appears or a fixture's expected output is missing.
#
# The cross-check lives in the interpreter's OP_CALL JIT fast path, so it only
# fires when the *interpreter* is executing.  Since the JIT epic's Sprint 6 the
# entry function is JIT-compiled too, so a fully-compiled module never enters
# the interpreter and the check is dormant.  `userland/test/shadow.wat` forces
# the interesting shape: its `main` uses `f32.min` (JIT-rejected), so the entry
# is interpreted and every helper call is dual-run and compared.  hello/f32 are
# sanity checks that the shadow kernel (extra snapshot BSS + restore logic)
# runs ordinary modules untroubled.
#
# The entry function is deliberately *not* shadow-checked (it is the hot path;
# nes-wasm's golden frame checksum covers it end-to-end) — this gate is the
# callee-side cross-check, which is exactly what the feature implements.
#
# Usage: tools/shadow_check.sh
#
# TCG is fine here: the gate asserts correctness, not timing, so it is the one
# place a shell-launched QEMU is acceptable (the MCP-only rule exists because
# sandboxed QEMU never sees /dev/kvm and silently drops to TCG, which makes
# *timing* claims meaningless — this gate makes none).  The shadow kernel builds
# into target-shadow/ so the normal debug image under
# target/x86_64-unknown-none/debug/ is left untouched.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$ROOT"

SHADOW_DIR="$ROOT/target-shadow"
LOG="$SHADOW_DIR/shadow_check.log"
DONE_FLAG="$SHADOW_DIR/shadow_check.done"
FAIL_FLAG="$SHADOW_DIR/shadow_check.fail"

mkdir -p "$SHADOW_DIR"
rm -f "$LOG" "$DONE_FLAG" "$FAIL_FLAG"

QEMU_PID=""
trap 'kill "${QEMU_PID:-}" 2>/dev/null || true' EXIT

# ── 1. Build ───────────────────────────────────────────────────────────────────
# build-image.sh refreshes userland (.wat → .wasm, incl. shadow.wasm) and
# repacks disk.img when those change (hash-guarded), so the gate is
# self-contained; it also builds the ordinary kernel, which CI needs anyway.
echo "[1/3] building userland + disk.img, then the shadow kernel..."
"$SCRIPT_DIR/build-image.sh" debug

CARGO_TARGET_DIR="$SHADOW_DIR" cargo build --package kernel --features jit_shadow
HOST=$(rustc -vV 2>/dev/null | grep '^host:' | sed 's/host: //')
cargo run --manifest-path runner/Cargo.toml --target "$HOST" --quiet -- \
    "$SHADOW_DIR/x86_64-unknown-none/debug/kernel"
IMG="$SHADOW_DIR/x86_64-unknown-none/debug/kernel-bios.img"
[ -f "$IMG" ] || { echo "error: boot image not found at $IMG"; exit 1; }

# ── 2. Boot headless and drive the fixtures ────────────────────────────────────
ACCEL="tcg"
if [ -r /dev/kvm ] || [ -w /dev/kvm ]; then
    ACCEL="kvm"
fi
# The JIT emits SSE4.1 `roundss`/`roundsd` for f32/f64 ceil/floor/trunc/nearest
# and the kernel never CPUID-checks SSE4.1/4.2 — the same unchecked capability
# assumption as the popcnt #UD (E1 finding #1).  KVM passes the host CPU through
# (it has SSE4.x); TCG's base `qemu64` model does not, so f32.wasm's rounding
# ops #UD there.  `-cpu max` gives TCG every feature it emulates, matching the
# CPU the JIT actually assumes.  (shadow.wasm itself is SSE2-only and runs on
# the base model — this is about the f32.wasm sanity check.)
CPU_ARG=""
if [ "$ACCEL" = "tcg" ]; then
    CPU_ARG="-cpu max"
fi
echo "[2/3] booting shadow kernel ($ACCEL) and feeding fixtures..."

# wait_marker MARKER TIMEOUT — block until MARKER appears in the log (fixed
# string).  On timeout, record it in FAIL_FLAG so the parent can report it.
wait_marker() {
    local marker="$1" timeout="$2" waited=0
    while [ "$waited" -lt "$timeout" ]; do
        if grep -qF "$marker" "$LOG" 2>/dev/null; then
            return 0
        fi
        sleep 1
        waited=$((waited + 1))
    done
    echo "feeder timed out after ${timeout}s waiting for: $marker" > "$FAIL_FLAG"
    return 1
}

# The feeder runs in the pipeline's stdin side.  Serial RX is interrupt-driven
# into a 256-byte ring from boot, so a command typed before the shell is at the
# prompt is buffered, not lost; the completion markers still gate each step so
# a slow boot or a hung fixture fails at the right marker instead of timing out
# somewhere opaque.
(
    wait_marker "virtio-blk: FAT volume mounted" 300 || exit 1
    printf 'run shadow.wasm\n'
    wait_marker "SHADOW SELFTEST" 240 || exit 1
    printf 'run f32.wasm\n'
    wait_marker "F32 END" 240 || exit 1
    printf 'run hello.wasm\n'
    wait_marker "Hello from WASM!" 120 || exit 1
    touch "$DONE_FLAG"
) | qemu-system-x86_64 \
    -machine accel=$ACCEL,type=q35 \
    $CPU_ARG \
    -drive format=raw,file="$IMG" \
    -drive format=raw,file="$ROOT/disk.img",id=fs0,if=none \
    -device virtio-blk-pci,drive=fs0,disable-modern=on \
    -m 1G \
    -serial mon:stdio \
    -display none \
    -no-reboot -no-shutdown \
    -d guest_errors \
    > "$LOG" 2>&1 &
QEMU_PID=$!

# Wait for the feeder to finish (or fail, or QEMU to die), then stop QEMU.
for _ in $(seq 1 1200); do
    [ -f "$DONE_FLAG" ] && break
    [ -f "$FAIL_FLAG" ] && break
    kill -0 "$QEMU_PID" 2>/dev/null || break
    sleep 1
done
sleep 2   # let the last serial bytes land
kill "$QEMU_PID" 2>/dev/null || true
wait "$QEMU_PID" 2>/dev/null || true

# ── 3. Assert ──────────────────────────────────────────────────────────────────
echo "[3/3] checking $LOG..."
FAIL=0
if [ -f "$FAIL_FLAG" ]; then
    echo "FAIL: $(cat "$FAIL_FLAG")"
    FAIL=1
fi
if [ ! -f "$DONE_FLAG" ]; then
    echo "FAIL: the feeder did not complete (see $LOG)"
    FAIL=1
fi
if grep -qF "[jit_shadow] MISMATCH" "$LOG"; then
    echo "FAIL: shadow cross-check found mismatches:"
    grep -nF "[jit_shadow] MISMATCH" "$LOG" | head -20
    FAIL=1
fi
for want in "SHADOW SELFTEST PASS" "F32 END" "Hello from WASM!"; do
    if ! grep -qF "$want" "$LOG"; then
        echo "FAIL: expected output missing: $want"
        FAIL=1
    fi
done

if [ "$FAIL" = 0 ]; then
    echo "SHADOW CHECK PASS: no mismatches; fixtures completed."
else
    echo "---- log tail ----"
    tail -40 "$LOG" || true
    echo "------------------"
    echo "SHADOW CHECK FAIL — see $LOG"
    exit 1
fi