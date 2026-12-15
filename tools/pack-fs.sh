#!/usr/bin/env bash
# tools/pack-fs.sh — Create FAT filesystem images
#
# Usage:  pack-fs.sh [--disk-size SIZE] [file ...]
#
# Creates image in $REPO_ROOT:
#
#
#   disk.img — FAT virtio-blk disk at SIZE (default: 32M).  mkfs.fat
#               auto-selects FAT12/16/32 based on the size you choose.
#               Any size ≥ 2M is accepted.
#
#
# Requires: mkfs.fat (dosfstools), mcopy (mtools)
set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

DISKIMG="$ROOT/disk.img"

# ── Argument parsing ──────────────────────────────────────────────────────────

DISK_SIZE="32M"
FILES=()

while [[ $# -gt 0 ]]; do
    case "$1" in
        --disk-size)
            DISK_SIZE="$2"; shift 2 ;;
        --disk-size=*)
            DISK_SIZE="${1#--disk-size=}"; shift ;;
        -*)
            echo "error: unknown option: $1"
            echo "usage: pack-fs.sh [--disk-size SIZE] [file ...]"
            exit 1 ;;
        *)
            FILES+=("$1"); shift ;;
    esac
done

# ── Parse human-readable size (e.g. 32M, 128M, 1G) into bytes ────────────────

parse_size() {
    local s="$1"
    local num="${s%%[KkMmGg]*}"
    local unit="${s#"$num"}"
    case "$unit" in
        K|k) echo $((num * 1024)) ;;
        M|m) echo $((num * 1024 * 1024)) ;;
        G|g) echo $((num * 1024 * 1024 * 1024)) ;;
        "")  echo "$num" ;;
        *)
            echo "error: unrecognised size suffix in '$s' (use K, M or G)"
            exit 1 ;;
    esac
}

DISK_BYTES=$(parse_size "$DISK_SIZE")
DISK_SECTORS=$((DISK_BYTES / 512))

# Minimum: must be bigger than the embedded fallback (2 MiB).
MIN_DISK_BYTES=$((2 * 1024 * 1024))
if (( DISK_BYTES < MIN_DISK_BYTES )); then
    echo "error: --disk-size must be at least 2M (got $DISK_SIZE)"
    exit 1
fi

# ── Tool detection ────────────────────────────────────────────────────────────

MKFSFAT=""
for candidate in mkfs.fat mkdosfs /sbin/mkfs.fat /usr/sbin/mkfs.fat \
                 /sbin/mkdosfs /usr/sbin/mkdosfs; do
    if command -v "$candidate" &>/dev/null 2>&1 || [ -x "$candidate" ]; then
        MKFSFAT="$candidate"
        break
    fi
done
if [ -z "$MKFSFAT" ]; then
    echo "error: mkfs.fat / mkdosfs not found — install dosfstools"
    echo "  Ubuntu/Debian: sudo apt install dosfstools mtools"
    exit 1
fi

if ! command -v mcopy &>/dev/null; then
    echo "error: mcopy not found — install mtools"
    echo "  Ubuntu/Debian: sudo apt install mtools"
    exit 1
fi

# ── Build disk.img — configurable virtio-blk disk ────────────────────────────

dd if=/dev/zero of="$DISKIMG" bs=512 count="$DISK_SECTORS" status=none
# Let mkfs.fat pick FAT12/16/32 based on size.
"$MKFSFAT" -n "KERNELDISK" "$DISKIMG" >/dev/null

# ── Copy files into image ───────────────────────────────────────────────

export MTOOLS_SKIP_CHECK=1
COUNT=0

for f in "${FILES[@]}"; do
    # E9: `DEST=SRC` packs SRC at the disk-relative path DEST (e.g.
    # `apps/hello.wasm=userland/hello/hello.wasm`); a bare argument keeps the
    # old behaviour — its **basename** into the disk root, never its source
    # path (source paths contain `/`, which would mkdir the tree on disk).
    if [[ "$f" == *=* ]]; then
        dest="${f%%=*}"
        src="${f#*=}"
    else
        src="$f"
        dest="$(basename "$src")"
    fi
    name="$(basename "$dest")"
    size="$(wc -c < "$src")"
    dir_on_disk="$(dirname "$dest")"
    if [[ "$dir_on_disk" == "." || "$dir_on_disk" == "/" ]]; then
        mcopy -o -i "$DISKIMG" "$src" "::/$name"
        echo "  packed: $name ($size bytes)"
    else
        # mmd creates one level at a time; ignore "already exists".
        path="::"
        IFS='/' read -ra parts <<< "$dir_on_disk"
        for part in "${parts[@]}"; do
            path="$path/$part"
            mmd -i "$DISKIMG" "$path" 2>/dev/null || true
        done
        mcopy -o -i "$DISKIMG" "$src" "$path/$name"
        echo "  packed: ${dir_on_disk#./}/$name ($size bytes)"
    fi
    COUNT=$((COUNT + 1))
done

echo "disk.img: FAT,   ${DISK_BYTES} bytes, $COUNT file(s)  [virtio-blk, --disk-size $DISK_SIZE]"
