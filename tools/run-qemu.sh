#!/usr/bin/env bash
# Build pipeline step 3 of 3: build everything, then boot in QEMU.
#
# Usage: run-qemu.sh [debug|release|headless|gdb]
#
#   debug    (default) — build debug, show VGA window, serial → stdio
#   release            — build release, show VGA window, serial → stdio
#   headless           — build debug, no VGA window (serial only, good for CI)
#   gdb                — like headless, but wait for GDB on tcp::1234 (-s -S)
#                        and keep serial output in a log file (not stdio)
#
# The serial port (COM1) is always connected to stdio via the QEMU monitor
# multiplexer (-serial mon:stdio).  In headless mode that is the only UI.
#   Ctrl-C     kill the running guest task (works even if it hangs — the
#              kernel's PIT watchdog force-suspends non-yielding tasks, so
#              the shell always regains control and services the request)
#   Ctrl-A X   quit QEMU itself from the serial console
set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$ROOT"

ARG="${1:-debug}"

case "$ARG" in
    headless)
        PROFILE="debug"
        DISPLAY_ARGS="-display none"
        GDB_ARGS=""
        SERIAL_ARGS="-serial mon:stdio"
        ;;
    gdb)
        PROFILE="debug"
        DISPLAY_ARGS="-display none"
        # Halt at reset so GDB can connect before anything runs.
        GDB_ARGS="-s -S"
        # Serial goes to a log file so GDB gets the terminal; use
        # `tail -f serial.log` to watch kernel output.
        SERIAL_ARGS="-serial file:$ROOT/target/x86_64-unknown-none/debug/serial.log -monitor unix:$ROOT/target/x86_64-unknown-none/debug/qemu-monitor.sock,server,nowait"
        ;;
    release)
        PROFILE="release"
        DISPLAY_ARGS=""
        GDB_ARGS=""
        SERIAL_ARGS="-serial mon:stdio"
        ;;
    debug|"")
        PROFILE="debug"
        DISPLAY_ARGS=""
        GDB_ARGS=""
        SERIAL_ARGS="-serial mon:stdio"
        ;;
    *)
        echo "usage: run-qemu.sh [debug|release|headless|gdb]"
        exit 1
        ;;
esac

# 1. Run the full build pipeline (wasm-pack → kernel → disk image).
"$SCRIPT_DIR/build-image.sh" "$PROFILE"

# 2. Boot the disk image in QEMU.
IMG="target/x86_64-unknown-none/$PROFILE/kernel-bios.img"
if [ ! -f "$IMG" ]; then
    echo "error: disk image not found at $IMG"
    exit 1
fi

if ! command -v qemu-system-x86_64 &>/dev/null; then
    echo "error: qemu-system-x86_64 not found."
    echo "  Install QEMU:"
    echo "    Ubuntu/Debian : sudo apt install qemu-system-x86"
    echo "    Arch          : sudo pacman -S qemu-system-x86"
    echo "    macOS         : brew install qemu"
    exit 1
fi

FS_DEVICE=""
if [ -f "$ROOT/disk.img" ]; then
    FS_DEVICE="-drive format=raw,file=$ROOT/disk.img,id=fs0,if=none -device virtio-blk-pci,drive=fs0,disable-modern=on"
fi

# Accelerator: KVM when available, TCG otherwise.  Without /dev/kvm QEMU
# aborts with "Could not access KVM kernel module"; TCG boots the same image,
# just much slower (expect minutes for WASM spawn/JIT-heavy workloads).
ACCEL="kvm"
if [ ! -r /dev/kvm ] && [ ! -w /dev/kvm ]; then
    ACCEL="tcg"
    echo "note: /dev/kvm not available — booting with TCG (slow)" >&2
fi

echo "booting $IMG  [profile=$PROFILE, accel=$ACCEL${DISPLAY_ARGS:+, headless}]..."
# shellcheck disable=SC2086
qemu-system-x86_64 \
    -machine accel=$ACCEL,type=q35 \
    -drive format=raw,file="$IMG" \
    $FS_DEVICE \
    -m 512M \
    -netdev user,id=net0,hostfwd=tcp::8080-:8080 \
    -device virtio-net-pci,netdev=net0 \
    $SERIAL_ARGS \
    $GDB_ARGS \
    -no-reboot \
    -no-shutdown \
    -d guest_errors \
    $DISPLAY_ARGS