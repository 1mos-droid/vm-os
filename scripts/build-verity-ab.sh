#!/usr/bin/env bash
# Build a dm-verity A/B verified boot HyperOS hybrid disk image and update bundle (B5).
#
# Takes Buildroot image outputs (`bzImage`, `initramfs.cpio.zst`, `rootfs.erofs`,
# `BOOTX64.EFI`, `boot-hybrid.img`, `grub-hybrid.img`, `data.btrfs`) and produces:
#   - `<out-dir>/hyperos-ab.img`: hybrid GPT/MBR disk with:
#       Partition 1: 128 MiB FAT32 ESP (HYPEROS_EFI) with slot-a/b kernels & A/B GRUB state
#       Partition 2: 512 MiB root slot A (EROFS + dm-verity hash tree, PARTUUID ...0002)
#       Partition 3: 512 MiB root slot B (standby slot, PARTUUID ...0004)
#       Partition 4: 512 MiB Btrfs data (HYPEROS_DATA, PARTUUID ...0003, auto-expands)
#   - `<out-dir>/update-bundle/`: signed/checksummed A/B update bundle for `hyperos-update apply`
set -euo pipefail

IMAGES_DIR="output/images"
OUT_DIR="output/ab-release"
VERSION="0.2.0"
SECURITY_VERSION="1"
BUNDLE_SIGN_KEY=""
SIGN_KEY=""
SIGN_CERT=""
BUILD_UKI=0
EFI_STUB="/usr/lib/systemd/boot/efi/linuxx64.efi.stub"
DRY_RUN=0

SLOT_A_PARTUUID="48595045-0000-4000-8000-000000000002"
SLOT_B_PARTUUID="48595045-0000-4000-8000-000000000004"
DATA_PARTUUID="48595045-0000-4000-8000-000000000003"
ESP_PARTUUID="48595045-0000-4000-8000-000000000001"

write_grubenv_1024() {
    local dest="$1"
    shift
    {
        printf '# GRUB Environment Block\n'
        for kv in "$@"; do
            printf '%s\n' "$kv"
        done
        head -c 1024 /dev/zero | tr '\0' '#'
    } | head -c 1024 > "$dest"
    [ "$(wc -c < "$dest")" -eq 1024 ] || { echo "ERROR: grubenv size != 1024" >&2; exit 1; }
}

usage() {
    cat <<EOF
Usage: $(basename "$0") [OPTIONS]

Build a dm-verity verified A/B HyperOS disk image and update bundle (VERIFIED_BOOT.md).

Options:
  --images-dir <DIR>          Buildroot output/images directory (default: ${IMAGES_DIR})
  --out-dir <DIR>             Destination directory (default: ${OUT_DIR})
  --version <VER>             Release version written to update-manifest.json (default: ${VERSION})
  --security-version <INT>    Monotonic anti-rollback epoch >= 1 (default: ${SECURITY_VERSION})
  --bundle-signing-key <PEM>  Optional Ed25519 private key to sign update-manifest.json.sig
  --sign-key <PEM>            Optional UEFI Secure Boot private key for sbsign (never stored in repo)
  --sign-cert <CRT>           Optional UEFI Secure Boot certificate for sbsign
  --build-uki                 Build a UEFI Unified Kernel Image (EFI/Linux/hyperos-slot-a.efi)
  --efi-stub <PATH>           Path to systemd-boot x86_64 EFI stub (default: ${EFI_STUB})
  --dry-run                   Validate arguments and print A/B build plan without writing disks
  -h, --help                  Show this help message
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --images-dir)         IMAGES_DIR=$2; shift 2 ;;
        --out-dir)            OUT_DIR=$2; shift 2 ;;
        --version)            VERSION=$2; shift 2 ;;
        --security-version)   SECURITY_VERSION=$2; shift 2 ;;
        --bundle-signing-key) BUNDLE_SIGN_KEY=$2; shift 2 ;;
        --sign-key)           SIGN_KEY=$2; shift 2 ;;
        --sign-cert)          SIGN_CERT=$2; shift 2 ;;
        --build-uki)          BUILD_UKI=1; shift ;;
        --efi-stub)           EFI_STUB=$2; shift 2 ;;
        --dry-run)            DRY_RUN=1; shift ;;
        -h|--help)            usage; exit 0 ;;
        *)                    echo "ERROR: unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

case "$SECURITY_VERSION" in
    ''|*[!0-9]*|0) echo "ERROR: --security-version must be a positive integer (got ${SECURITY_VERSION})" >&2; exit 2 ;;
esac

if [ -n "$SIGN_KEY" ] || [ -n "$SIGN_CERT" ]; then
    if [ -z "$SIGN_KEY" ] || [ -z "$SIGN_CERT" ]; then
        echo "ERROR: --sign-key and --sign-cert must be provided together" >&2
        exit 2
    fi
fi

if [ "$DRY_RUN" -eq 1 ]; then
    DRY_RUN_OUTPUTS="${OUT_DIR}/hyperos-ab.img, ${OUT_DIR}/update-bundle/update-manifest.json"
    if [ "$BUILD_UKI" -eq 1 ]; then
        DRY_RUN_OUTPUTS="${DRY_RUN_OUTPUTS}, ${OUT_DIR}/update-bundle/hyperos-slot-a.efi"
    fi
    cat <<EOF
[dry-run] HyperOS verified boot & A/B release plan (B5):
  images_dir:       ${IMAGES_DIR}
  out_dir:          ${OUT_DIR}
  version:          ${VERSION}
  security_version: ${SECURITY_VERSION}
  esp_partuuid:     ${ESP_PARTUUID} (128 MiB FAT32, HYPEROS_EFI, 1024-byte grubenv)
  slot_a_partuuid:  ${SLOT_A_PARTUUID} (512 MiB EROFS + dm-verity hash tree)
  slot_b_partuuid:  ${SLOT_B_PARTUUID} (512 MiB standby root slot)
  data_partuuid:    ${DATA_PARTUUID} (512 MiB expandable Btrfs, HYPEROS_DATA)
  uki_build:        $([ "$BUILD_UKI" -eq 1 ] && echo "enabled (stub=${EFI_STUB})" || echo "disabled")
  uefi_signing:     $([ -n "$SIGN_KEY" ] && echo "enabled (sbsign + sbverify)" || echo "unsigned development build")
  bundle_signing:   $([ -n "$BUNDLE_SIGN_KEY" ] && echo "enabled (Ed25519)" || echo "unsigned development bundle")
  outputs:          ${DRY_RUN_OUTPUTS}
EOF
    exit 0
fi

for tool in veritysetup genimage mkfs.vfat mcopy sha256sum truncate dd jq; do
    command -v "$tool" >/dev/null 2>&1 || { echo "ERROR: missing required tool: $tool" >&2; exit 1; }
done
if [ -n "$SIGN_KEY" ]; then
    command -v sbsign >/dev/null 2>&1 || { echo "ERROR: sbsign required when --sign-key is set" >&2; exit 1; }
    command -v sbverify >/dev/null 2>&1 || { echo "ERROR: sbverify required when --sign-key is set" >&2; exit 1; }
fi
if [ "$BUILD_UKI" -eq 1 ]; then
    command -v objcopy >/dev/null 2>&1 || { echo "ERROR: objcopy required when --build-uki is set" >&2; exit 1; }
    [ -r "$EFI_STUB" ] || { echo "ERROR: unreadable EFI stub: $EFI_STUB" >&2; exit 1; }
fi
if [ -n "$BUNDLE_SIGN_KEY" ]; then
    command -v openssl >/dev/null 2>&1 || { echo "ERROR: openssl required when --bundle-signing-key is set" >&2; exit 1; }
    [ -r "$BUNDLE_SIGN_KEY" ] || { echo "ERROR: unreadable bundle signing key: $BUNDLE_SIGN_KEY" >&2; exit 1; }
fi

for f in bzImage initramfs.cpio.zst rootfs.erofs data.btrfs boot-hybrid.img grub-hybrid.img efi-part/EFI/BOOT/BOOTX64.EFI; do
    [ -s "${IMAGES_DIR}/${f}" ] || { echo "ERROR: missing build artifact ${IMAGES_DIR}/${f}" >&2; exit 1; }
done

WORK=$(mktemp -d "${TMPDIR:-/tmp}/hyperos-ab.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$OUT_DIR/update-bundle"

# 1. Align rootfs.erofs to 4096-byte boundary and append dm-verity hash tree.
DATA_BYTES=$(wc -c < "${IMAGES_DIR}/rootfs.erofs")
ALIGNED_DATA=$(( (DATA_BYTES + 4095) / 4096 * 4096 ))
cp "${IMAGES_DIR}/rootfs.erofs" "${WORK}/rootfs-verity.img"
truncate -s "$ALIGNED_DATA" "${WORK}/rootfs-verity.img"

VERITY_OUT=$(veritysetup format \
    --data-block-size=4096 \
    --hash-block-size=4096 \
    --hash=sha256 \
    --hash-offset="$ALIGNED_DATA" \
    "${WORK}/rootfs-verity.img" \
    "${WORK}/rootfs-verity.img")

ROOT_HASH=$(printf '%s\n' "$VERITY_OUT" | awk '/^Root hash:/ {print $3}')
[ -n "$ROOT_HASH" ] || { echo "ERROR: failed to parse dm-verity root hash" >&2; exit 1; }

VERITY_TOTAL=$(wc -c < "${WORK}/rootfs-verity.img")
[ "$VERITY_TOTAL" -le $((512 * 1024 * 1024)) ] \
    || { echo "ERROR: rootfs + verity tree (${VERITY_TOTAL} B) exceeds 512 MiB slot" >&2; exit 1; }

# 2. Prepare signed or development UEFI bootloader, optional UKI, and A/B GRUB configuration + 1024B grubenv.
mkdir -p "${WORK}/esp/EFI/BOOT" "${WORK}/esp/EFI/Linux" "${WORK}/esp/boot/grub" "${WORK}/esp/boot/slot-a" "${WORK}/esp/boot/slot-b"
if [ -n "$SIGN_KEY" ]; then
    sbsign --key "$SIGN_KEY" --cert "$SIGN_CERT" \
        --output "${WORK}/esp/EFI/BOOT/BOOTX64.EFI" \
        "${IMAGES_DIR}/efi-part/EFI/BOOT/BOOTX64.EFI"
    sbverify --cert "$SIGN_CERT" "${WORK}/esp/EFI/BOOT/BOOTX64.EFI" >/dev/null
else
    cp "${IMAGES_DIR}/efi-part/EFI/BOOT/BOOTX64.EFI" "${WORK}/esp/EFI/BOOT/BOOTX64.EFI"
fi
cp "${IMAGES_DIR}/bzImage" "${WORK}/esp/boot/slot-a/bzImage"
cp "${IMAGES_DIR}/initramfs.cpio.zst" "${WORK}/esp/boot/slot-a/initramfs.cpio.zst"

UKI_GENIMAGE_LINE=""
UKI_SHA=""
if [ "$BUILD_UKI" -eq 1 ]; then
    cat > "${WORK}/os-release.txt" <<EOF
NAME="HyperOS"
ID=hyperos
VERSION_ID="${VERSION}"
PRETTY_NAME="HyperOS ${VERSION} (Verified Slot A)"
EOF
    printf '%s' \
        "hyperos.mode=persistent hyperos.slot=a hyperos.root_partuuid=${SLOT_A_PARTUUID} hyperos.verity_root_hash=${ROOT_HASH} hyperos.verity_hash_offset=${ALIGNED_DATA} hyperos.data_label=HYPEROS_DATA rootwait console=tty0 console=ttyS0,115200" \
        > "${WORK}/uki-cmdline.txt"
    LINUX_VMA=$((0x2000000))
    BZ_SIZE=$(wc -c < "${IMAGES_DIR}/bzImage")
    INITRD_VMA=$(( (LINUX_VMA + BZ_SIZE + 0xFFFFF) / 0x100000 * 0x100000 ))
    objcopy \
        --add-section .osrel="${WORK}/os-release.txt" --change-section-vma .osrel=0x20000 \
        --add-section .cmdline="${WORK}/uki-cmdline.txt" --change-section-vma .cmdline=0x30000 \
        --add-section .linux="${IMAGES_DIR}/bzImage" --change-section-vma .linux="$(printf '0x%x' "$LINUX_VMA")" \
        --add-section .initrd="${IMAGES_DIR}/initramfs.cpio.zst" --change-section-vma .initrd="$(printf '0x%x' "$INITRD_VMA")" \
        "$EFI_STUB" "${WORK}/hyperos-slot-a.unsigned.efi"
    if [ -n "$SIGN_KEY" ]; then
        sbsign --key "$SIGN_KEY" --cert "$SIGN_CERT" \
            --output "${WORK}/esp/EFI/Linux/hyperos-slot-a.efi" \
            "${WORK}/hyperos-slot-a.unsigned.efi"
        sbverify --cert "$SIGN_CERT" "${WORK}/esp/EFI/Linux/hyperos-slot-a.efi" >/dev/null
    else
        cp "${WORK}/hyperos-slot-a.unsigned.efi" "${WORK}/esp/EFI/Linux/hyperos-slot-a.efi"
    fi
    cp "${WORK}/esp/EFI/Linux/hyperos-slot-a.efi" "${OUT_DIR}/update-bundle/hyperos-slot-a.efi"
    UKI_SHA=$(sha256sum "${OUT_DIR}/update-bundle/hyperos-slot-a.efi" | awk '{print $1}')
    UKI_GENIMAGE_LINE='        file EFI/Linux/hyperos-slot-a.efi { image = "esp/EFI/Linux/hyperos-slot-a.efi" }'
fi

write_grubenv_1024 "${WORK}/esp/EFI/BOOT/grubenv" \
    "active_slot=a" \
    "pending_slot=" \
    "tries_left=0" \
    "last_good_slot=a" \
    "verity_hash_a=${ROOT_HASH}" \
    "verity_hash_b=" \
    "verity_offset_a=${ALIGNED_DATA}" \
    "verity_offset_b=0" \
    "security_version_a=${SECURITY_VERSION}" \
    "security_version_b=0" \
    "min_security_version=${SECURITY_VERSION}"

cat > "${WORK}/esp/EFI/BOOT/hyperos-ab.env" <<EOF
active_slot=a
pending_slot=
tries_left=0
last_good_slot=a
verity_hash_a=${ROOT_HASH}
verity_hash_b=
verity_offset_a=${ALIGNED_DATA}
verity_offset_b=0
security_version_a=${SECURITY_VERSION}
security_version_b=0
min_security_version=${SECURITY_VERSION}
EOF

cat > "${WORK}/esp/boot/grub/grub.cfg" <<EOF
set default=0
set timeout=3

if serial --unit=0 --speed=115200; then
    terminal_input console serial
    terminal_output console serial
fi

search --no-floppy --label --set=root HYPEROS_EFI

set active_slot=a
set pending_slot=""
set tries_left=0
set last_good_slot=a
set verity_hash_a="${ROOT_HASH}"
set verity_hash_b=""
set verity_offset_a="${ALIGNED_DATA}"
set verity_offset_b="0"

if [ -f /EFI/BOOT/grubenv ]; then
    load_env -f /EFI/BOOT/grubenv
elif [ -f /EFI/BOOT/hyperos-ab.env ]; then
    source /EFI/BOOT/hyperos-ab.env
fi

set boot_slot="\${active_slot}"
if [ -n "\${pending_slot}" ]; then
    if [ "\${tries_left}" = "3" ]; then
        set boot_slot="\${pending_slot}"
        set tries_left=2
        save_env -f /EFI/BOOT/grubenv tries_left
    elif [ "\${tries_left}" = "2" ]; then
        set boot_slot="\${pending_slot}"
        set tries_left=1
        save_env -f /EFI/BOOT/grubenv tries_left
    elif [ "\${tries_left}" = "1" ]; then
        set boot_slot="\${pending_slot}"
        set tries_left=0
        save_env -f /EFI/BOOT/grubenv tries_left
    else
        set boot_slot="\${last_good_slot}"
        set active_slot="\${last_good_slot}"
        set pending_slot=""
        set tries_left=0
        save_env -f /EFI/BOOT/grubenv active_slot pending_slot tries_left
    fi
fi

if [ "\${boot_slot}" = "b" ]; then
    set slot_partuuid="${SLOT_B_PARTUUID}"
    set slot_hash="\${verity_hash_b}"
    set slot_offset="\${verity_offset_b}"
else
    set boot_slot="a"
    set slot_partuuid="${SLOT_A_PARTUUID}"
    set slot_hash="\${verity_hash_a}"
    set slot_offset="\${verity_offset_a}"
fi

menuentry "HyperOS Verified A/B - Persistent Mode (Slot \${boot_slot})" {
    linux /boot/slot-\${boot_slot}/bzImage hyperos.mode=persistent hyperos.slot=\${boot_slot} hyperos.root_partuuid=\${slot_partuuid} hyperos.verity_root_hash=\${slot_hash} hyperos.verity_hash_offset=\${slot_offset} hyperos.data_label=HYPEROS_DATA rootwait console=tty0 console=ttyS0,115200
    initrd /boot/slot-\${boot_slot}/initramfs.cpio.zst
}

menuentry "HyperOS Verified A/B - Stateless RAM-Only Mode (Slot \${boot_slot})" {
    linux /boot/slot-\${boot_slot}/bzImage hyperos.mode=stateless hyperos.slot=\${boot_slot} hyperos.root_partuuid=\${slot_partuuid} hyperos.verity_root_hash=\${slot_hash} hyperos.verity_hash_offset=\${slot_offset} hyperos.data_label=HYPEROS_DATA rootwait console=tty0 console=ttyS0,115200
    initrd /boot/slot-\${boot_slot}/initramfs.cpio.zst
}

menuentry "HyperOS Verified A/B - Air-Gapped Offline Mode (Slot \${boot_slot})" {
    linux /boot/slot-\${boot_slot}/bzImage hyperos.mode=persistent hyperos.offline=1 hyperos.slot=\${boot_slot} hyperos.root_partuuid=\${slot_partuuid} hyperos.verity_root_hash=\${slot_hash} hyperos.verity_hash_offset=\${slot_offset} hyperos.data_label=HYPEROS_DATA rootwait console=tty0 console=ttyS0,115200
    initrd /boot/slot-\${boot_slot}/initramfs.cpio.zst
}
EOF
cp "${WORK}/esp/boot/grub/grub.cfg" "${WORK}/esp/EFI/BOOT/grub.cfg"

# 3. Assemble update bundle & manifest for `hyperos-update apply`.
cp "${WORK}/rootfs-verity.img" "${OUT_DIR}/update-bundle/rootfs-verity.img"
cp "${IMAGES_DIR}/bzImage" "${OUT_DIR}/update-bundle/bzImage"
cp "${IMAGES_DIR}/initramfs.cpio.zst" "${OUT_DIR}/update-bundle/initramfs.cpio.zst"

ROOT_SHA=$(sha256sum "${OUT_DIR}/update-bundle/rootfs-verity.img" | awk '{print $1}')
KERNEL_SHA=$(sha256sum "${OUT_DIR}/update-bundle/bzImage" | awk '{print $1}')
INITRD_SHA=$(sha256sum "${OUT_DIR}/update-bundle/initramfs.cpio.zst" | awk '{print $1}')

jq -n \
    --arg ver "$VERSION" \
    --argjson sec_ver "$SECURITY_VERSION" \
    --arg root_sha "$ROOT_SHA" \
    --argjson root_size "$VERITY_TOTAL" \
    --arg verity_hash "$ROOT_HASH" \
    --argjson hash_offset "$ALIGNED_DATA" \
    --arg kernel_sha "$KERNEL_SHA" \
    --arg initrd_sha "$INITRD_SHA" \
    --arg uki_sha "$UKI_SHA" \
    '{
        version: $ver,
        security_version: $sec_ver,
        arch: "x86_64",
        root_image: { file: "rootfs-verity.img", sha256: $root_sha, size_bytes: $root_size },
        verity: { algorithm: "sha256", root_hash: $verity_hash, hash_offset: $hash_offset },
        kernel: { file: "bzImage", sha256: $kernel_sha },
        initramfs: { file: "initramfs.cpio.zst", sha256: $initrd_sha }
    } + (if $uki_sha != "" then { uki: { file: "hyperos-slot-a.efi", sha256: $uki_sha } } else {} end)' \
    > "${OUT_DIR}/update-bundle/update-manifest.json"

if [ -n "$BUNDLE_SIGN_KEY" ]; then
    openssl pkeyutl -sign -inkey "$BUNDLE_SIGN_KEY" -rawin \
        -in "${OUT_DIR}/update-bundle/update-manifest.json" \
        -out "${WORK}/manifest.sig.bin"
    openssl base64 -A -in "${WORK}/manifest.sig.bin" > "${OUT_DIR}/update-bundle/update-manifest.json.sig"
    printf '\n' >> "${OUT_DIR}/update-bundle/update-manifest.json.sig"
fi

# 4. Generate 4-partition hybrid A/B disk image using genimage.
cp "${IMAGES_DIR}/boot-hybrid.img" "${WORK}/boot-hybrid.img"
cp "${IMAGES_DIR}/grub-hybrid.img" "${WORK}/grub-hybrid.img"
cp "${IMAGES_DIR}/data.btrfs" "${WORK}/data.btrfs"
truncate -s 512M "${WORK}/root-slot-b.empty"

cat > "${WORK}/genimage-ab.cfg" <<EOF
image efi-ab.vfat {
    vfat {
        label = "HYPEROS_EFI"
        extraargs = "-F 32"
        file EFI/BOOT/BOOTX64.EFI { image = "esp/EFI/BOOT/BOOTX64.EFI" }
        file EFI/BOOT/grub.cfg { image = "esp/EFI/BOOT/grub.cfg" }
        file EFI/BOOT/grubenv { image = "esp/EFI/BOOT/grubenv" }
        file EFI/BOOT/hyperos-ab.env { image = "esp/EFI/BOOT/hyperos-ab.env" }
        file boot/grub/grub.cfg { image = "esp/boot/grub/grub.cfg" }
        file boot/slot-a/bzImage { image = "esp/boot/slot-a/bzImage" }
        file boot/slot-a/initramfs.cpio.zst { image = "esp/boot/slot-a/initramfs.cpio.zst" }
${UKI_GENIMAGE_LINE}
    }
    size = 128M
}

image hyperos-ab.img {
    hdimage {
        partition-table-type = "hybrid"
        align = 1M
        fill = true
        disk-signature = 0x48595045
        disk-uuid = "48595045-0000-4000-8000-000000000000"
    }
    partition boot {
        in-partition-table = "no"
        image = "boot-hybrid.img"
        offset = 0
        size = 512
        holes = {"(440; 512)"}
    }
    partition bios-boot {
        in-partition-table = "no"
        image = "grub-hybrid.img"
        offset = 1M
    }
    partition efi {
        partition-type = 0xef
        partition-type-uuid = U
        partition-uuid = "${ESP_PARTUUID}"
        offset = 2M
        size = 128M
        bootable = "true"
        image = "efi-ab.vfat"
    }
    partition root-a {
        partition-type = 0x83
        partition-type-uuid = L
        partition-uuid = "${SLOT_A_PARTUUID}"
        size = 512M
        image = "rootfs-verity.img"
    }
    partition root-b {
        partition-type = 0x83
        partition-type-uuid = L
        partition-uuid = "${SLOT_B_PARTUUID}"
        size = 512M
        image = "root-slot-b.empty"
    }
    partition data {
        partition-type = 0x83
        partition-type-uuid = L
        partition-uuid = "${DATA_PARTUUID}"
        size = 512M
        image = "data.btrfs"
    }
}
EOF

mkdir -p "${WORK}/gen-root" "${WORK}/gen-tmp"
genimage \
    --rootpath "${WORK}/gen-root" \
    --tmppath "${WORK}/gen-tmp" \
    --inputpath "${WORK}" \
    --outputpath "${OUT_DIR}" \
    --config "${WORK}/genimage-ab.cfg"

echo "Built verified A/B image: ${OUT_DIR}/hyperos-ab.img"
echo "  dm-verity root hash:    ${ROOT_HASH}"
echo "  update bundle:          ${OUT_DIR}/update-bundle/"
if [ "$BUILD_UKI" -eq 1 ]; then
    echo "  UEFI UKI:               ${OUT_DIR}/update-bundle/hyperos-slot-a.efi (sha256=${UKI_SHA})"
fi
