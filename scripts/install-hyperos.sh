#!/usr/bin/env bash
# Safe standalone USB/disk installer for HyperOS.
#
# Flashes `hyperos.img` (or `hyperos-ab.img`) to a target removable/internal
# block device, refuses to overwrite the currently mounted root disk, verifies
# the written bytes against the source SHA-256, and optionally pre-imports one
# or more guest base images into HYPEROS_DATA before finishing.
set -euo pipefail

REPO_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
IMAGE="output/images/hyperos.img"
TARGET=""
GUEST_DIRS=()
FORCE=0
DRY_RUN=0

usage() {
    cat <<EOF
Usage: sudo $(basename "$0") --target <DEVICE> [OPTIONS]

Write a HyperOS standalone disk image to a USB stick or target drive.

Options:
  --image <PATH>        HyperOS disk image to install (default: ${IMAGE})
  --target <DEVICE>     Target block device (e.g. /dev/sdb, /dev/nvme1n1)
  --import-guest <DIR>  Optional guest-images/ output directory to pre-import (repeatable)
  --yes                 Skip interactive confirmation prompt
  --dry-run             Validate arguments and print install plan without writing
  -h, --help            Show this help message
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --image)        IMAGE=$2; shift 2 ;;
        --target)       TARGET=$2; shift 2 ;;
        --import-guest) GUEST_DIRS+=("$2"); shift 2 ;;
        --yes)          FORCE=1; shift ;;
        --dry-run)      DRY_RUN=1; shift ;;
        -h|--help)      usage; exit 0 ;;
        *)              echo "ERROR: unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

[ -n "$TARGET" ] || { echo "ERROR: --target <DEVICE> is required" >&2; usage >&2; exit 2; }

if [ "$DRY_RUN" -eq 1 ]; then
    cat <<EOF
[dry-run] HyperOS standalone installation plan:
  source_image:   ${IMAGE}
  target_device:  ${TARGET}
  verify_sha256:  yes (read-back exact byte length)
  import_guests:  ${#GUEST_DIRS[@]} (${GUEST_DIRS[*]:-none})
  first_boot:     HYPEROS_DATA automatically expands into remaining free space
EOF
    exit 0
fi

[ "$(id -u)" -eq 0 ] || { echo "ERROR: run with sudo to write block devices" >&2; exit 1; }
[ -s "$IMAGE" ] || { echo "ERROR: source image not found: $IMAGE" >&2; exit 1; }
[ -b "$TARGET" ] || { echo "ERROR: target is not a block device: $TARGET" >&2; exit 1; }

# Refuse to overwrite the host's currently mounted root disk.
ROOT_SRC=$(findmnt -n -o SOURCE / 2>/dev/null || true)
ROOT_PK=$(lsblk -no PKNAME "$ROOT_SRC" 2>/dev/null | head -n 1 || true)
TARGET_REAL=$(readlink -f "$TARGET")
if [ -n "$ROOT_PK" ] && [ "$TARGET_REAL" = "/dev/$ROOT_PK" ]; then
    echo "ERROR: refusing to overwrite the currently booted root disk ($TARGET_REAL)" >&2
    exit 1
fi

# Refuse if any partition on target is mounted.
if lsblk -no MOUNTPOINT "$TARGET_REAL" 2>/dev/null | grep -q '[^[:space:]]'; then
    echo "ERROR: $TARGET_REAL has mounted partitions; unmount them first" >&2
    exit 1
fi

IMG_BYTES=$(wc -c < "$IMAGE")
TARGET_BYTES=$(blockdev --getsize64 "$TARGET_REAL")
if [ "$TARGET_BYTES" -lt "$IMG_BYTES" ]; then
    echo "ERROR: target $TARGET_REAL ($TARGET_BYTES B) is smaller than image ($IMG_BYTES B)" >&2
    exit 1
fi

if [ "$FORCE" -ne 1 ]; then
    echo "WARNING: ALL DATA ON $TARGET_REAL ($(lsblk -dn -o SIZE,MODEL "$TARGET_REAL" 2>/dev/null || echo unknown)) WILL BE ERASED."
    printf 'Type YES to continue: '
    read -r answer
    [ "$answer" = "YES" ] || { echo "Aborted."; exit 1; }
fi

echo "==> Computing source image SHA-256..."
SRC_SHA=$(sha256sum "$IMAGE" | awk '{print $1}')

echo "==> Writing $IMAGE ($IMG_BYTES bytes) to $TARGET_REAL..."
dd if="$IMAGE" of="$TARGET_REAL" bs=4M conv=fsync status=progress
sync

echo "==> Verifying written bytes on $TARGET_REAL..."
DST_SHA=$(head -c "$IMG_BYTES" "$TARGET_REAL" | sha256sum | awk '{print $1}')
if [ "$SRC_SHA" != "$DST_SHA" ]; then
    echo "ERROR: SHA-256 verification mismatch (expected $SRC_SHA, got $DST_SHA)" >&2
    exit 1
fi

partprobe "$TARGET_REAL" 2>/dev/null || true
sync

if [ "${#GUEST_DIRS[@]}" -gt 0 ]; then
    for gdir in "${GUEST_DIRS[@]}"; do
        echo "==> Importing guest image from $gdir..."
        "$REPO_DIR/scripts/import-guest-image.py" "$gdir" "$TARGET_REAL"
    done
    sync
fi

echo "PASS: HyperOS installed and verified on $TARGET_REAL (sha256: $SRC_SHA)"
echo "Boot from $TARGET_REAL via UEFI or Legacy BIOS. HYPEROS_DATA will auto-expand on first boot."
