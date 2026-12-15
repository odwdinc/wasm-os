#!/usr/bin/env bash
# Build pipeline step 2 of 3: compile the kernel and produce a bootable BIOS
# disk image.  Automatically runs wasm-pack.sh first so .wasm bytes are fresh.
#
# Usage: build-image.sh [debug|release]
set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$ROOT"

PROFILE="${1:-debug}"
CARGO_FLAGS=()
if [ "$PROFILE" = "release" ]; then
    CARGO_FLAGS+=(--release)
fi

# 1. Compile userland .wat → .wasm.
echo "[1/4] compiling userland modules..."
"$SCRIPT_DIR/wasm-pack.sh"

STAMP_FILE="$ROOT/.fs_hash"

echo "[2/4] checking filesystem inputs..."

# mapfile -d '' WASM_FILES < <(find "$ROOT/userland" -name "*.wasm" -print0 | sort -z)
mapfile -d '' WASM_FILES < <(
    find "./userland" -mindepth 2 -maxdepth 2 -name "*.wasm" -print0 ! -path "./userland/*/target/*" | sort -z
)

# Also include any Data files placed in data/ at the repo root.
DATA_FILES=()
if [ -d "$ROOT/data" ]; then
    mapfile -d '' DATA_FILES < <(find "$ROOT/data" -type f -name "*.*" -print0 | sort -z)
fi

# E9: folder-support fixtures — packed under a subdirectory on disk with the
# `DEST=SRC` syntax pack-fs.sh understands.  Copies of the root fixtures: the
# root names stay put (shell paths, docs and tests all reference them).
# `desktop.list` (E9 icon registration) packs to the root as a bare argument.
EXTRA_FS_FILES=(
    "apps/hello.wasm=userland/hello/hello.wasm"
    "apps/fib.wasm=userland/fib/fib.wasm"
    "desktop.list"
)

ALL_FS_FILES=("${WASM_FILES[@]}" "${DATA_FILES[@]}")

# Compute combined hash — DEST=SRC entries contribute their SRC path.
HASH_FILES=("${ALL_FS_FILES[@]}")
for e in "${EXTRA_FS_FILES[@]}"; do HASH_FILES+=("${e#*=}"); done
NEW_HASH=$(printf '%s\0' "${HASH_FILES[@]}" | xargs -0 sha256sum 2>/dev/null | sha256sum | cut -d ' ' -f1)

OLD_HASH=""
[ -f "$STAMP_FILE" ] && OLD_HASH=$(cat "$STAMP_FILE")

if [[ "$NEW_HASH" == "$OLD_HASH" ]]; then
    echo "Filesystem unchanged, skipping build."
else
    echo "Changes detected, rebuilding disk.img..."
    "$SCRIPT_DIR/pack-fs.sh" "${ALL_FS_FILES[@]}" "${EXTRA_FS_FILES[@]}"
    echo "$NEW_HASH" > "$STAMP_FILE"
fi

# 3. Build the kernel for x86_64-unknown-none.
echo "[3/4] building kernel (profile: $PROFILE)..."
cargo build --package kernel "${CARGO_FLAGS[@]}"

KERNEL="target/x86_64-unknown-none/$PROFILE/kernel"
if [ ! -f "$KERNEL" ]; then
    echo "error: kernel ELF not found at $KERNEL"
    exit 1
fi

# 4. Run the host-side runner to wrap the ELF into a BIOS disk image.
echo "[4/4] creating disk image..."
HOST=$(rustc -vV 2>/dev/null | grep '^host:' | sed 's/host: //')
cargo run \
    --manifest-path runner/Cargo.toml \
    --target "$HOST" \
    --quiet \
    -- "$KERNEL"

echo "done."
echo "  boot image : target/x86_64-unknown-none/$PROFILE/kernel-bios.img"
echo "  fs image   : disk.img"
