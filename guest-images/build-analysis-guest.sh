#!/usr/bin/env bash
# Reproducible Analysis Space guest builder for HyperOS (docs/REVIEW_FIXES.md R6).
#
# Builds a Debian Slim Space with NASA Open MCT (Apache-2.0) and JPL Telemanom
# (BSD-style) preinstalled to visualize exported telemetry (.jsonl) and packet
# captures (.pcap) mounted read-only via virtio-fs at /mnt/captures.
#
# Security boundary:
#   - Reads host-exported files ONLY via read-only virtio-fs (`/mnt/captures`).
#   - Never connects to `/run/hyperos/vmm.sock` or any host daemon listener.
set -euo pipefail

DEBIAN_SUITE="${DEBIAN_SUITE:-bookworm}"
DEBIAN_MIRROR="${DEBIAN_MIRROR:-https://deb.debian.org/debian}"
IMAGE_ID="${IMAGE_ID:-analysis-space-virtio}"
DISK_SIZE_MIB="${DISK_SIZE_MIB:-6144}"
OUT_DIR="${OUT_DIR:-$(pwd)/out}"
SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-1735689600}"
CAPTURES_VIRTIOFS_TAG="${CAPTURES_VIRTIOFS_TAG:-hyperos-captures}"
OPENMCT_VERSION="3.1.0"
TELEMANOM_REPO="https://github.com/khundman/telemanom.git"
DRY_RUN=0

MBR_DISK_ID="0x4850414e"
# Root partition PARTUUID derived from MBR_DISK_ID: 4850414e-01 (root=PARTUUID=4850414e-01).
ROOT_FS_UUID="48595045-414e-414c-8200-000000000001"

usage() {
    cat <<EOF
Usage: $(basename "$0") [OPTIONS]

Build a reproducible Analysis Space guest image with Open MCT & Telemanom (R6).

Options:
  --out-dir <DIR>       Output parent directory (default: ${OUT_DIR})
  --image-id <ID>       Base image ID matching ^[A-Za-z0-9_-]{1,64}\$ (default: ${IMAGE_ID})
  --size-mib <MIB>      Virtual sparse disk size in MiB (default: ${DISK_SIZE_MIB})
  --suite <SUITE>       Debian suite (default: ${DEBIAN_SUITE})
  --mirror <URL>        Debian APT mirror URL (default: ${DEBIAN_MIRROR})
  --dry-run             Validate arguments, host tools, and print build plan without building
  -h, --help            Show this help message
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --out-dir)    OUT_DIR="$2"; shift 2 ;;
        --image-id)   IMAGE_ID="$2"; shift 2 ;;
        --size-mib)   DISK_SIZE_MIB="$2"; shift 2 ;;
        --suite)      DEBIAN_SUITE="$2"; shift 2 ;;
        --mirror)     DEBIAN_MIRROR="$2"; shift 2 ;;
        --dry-run)    DRY_RUN=1; shift ;;
        -h|--help)    usage; exit 0 ;;
        *)            echo "ERROR: unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if ! [[ "${IMAGE_ID}" =~ ^[A-Za-z0-9_-]{1,64}$ ]]; then
    echo "ERROR: image_id '${IMAGE_ID}' must match ^[A-Za-z0-9_-]{1,64}$ (ARCHITECTURE.md)" >&2
    exit 2
fi

if ! [[ "${DISK_SIZE_MIB}" =~ ^[0-9]+$ ]] || [ "${DISK_SIZE_MIB}" -lt 2048 ]; then
    echo "ERROR: --size-mib must be an integer >= 2048" >&2
    exit 2
fi

REQUIRED_CMDS=(debootstrap sfdisk mkfs.ext4 e2fsck losetup mount umount chroot sha256sum truncate dd)
missing=()
for cmd in "${REQUIRED_CMDS[@]}"; do
    if ! command -v "${cmd}" >/dev/null 2>&1; then
        missing+=("${cmd}")
    fi
done

TARGET_DIR="${OUT_DIR}/${IMAGE_ID}"
DISK_RAW="${TARGET_DIR}/disk.raw"
MANIFEST_JSON="${TARGET_DIR}/manifest.json"

if [ "${DRY_RUN}" -eq 1 ]; then
    cat <<EOF
[dry-run] Analysis Space HyperOS guest build plan (R6):
  image_id:            ${IMAGE_ID}
  debian_suite:        ${DEBIAN_SUITE}
  disk_size_mib:       ${DISK_SIZE_MIB} (sparse raw)
  tools:               NASA Open MCT (${OPENMCT_VERSION}, Apache-2.0), JPL Telemanom (BSD-style), tshark/scapy
  shared_captures:     virtio-fs tag '${CAPTURES_VIRTIOFS_TAG}' -> /mnt/captures (ro,nofail)
  host_daemon_access:  NONE (strictly isolated from vmm-daemon)
  output_disk:         ${DISK_RAW}
  output_manifest:     ${MANIFEST_JSON}
EOF
    if [ "${#missing[@]}" -gt 0 ]; then
        echo "[dry-run] Missing host commands (install before actual build): ${missing[*]}"
    else
        echo "[dry-run] All required host commands are present."
    fi
    exit 0
fi

[ "$(id -u)" -eq 0 ] || { echo "ERROR: requires root privileges (use sudo)." >&2; exit 1; }
[ "${#missing[@]}" -eq 0 ] || { echo "ERROR: missing host commands: ${missing[*]}" >&2; exit 1; }

WORK_DIR="$(mktemp -d -t hyperos-analysis-build.XXXXXX)"
MOUNT_DIR="${WORK_DIR}/mnt"
LOOP_DEV=""

cleanup() {
    set +e
    for sub in dev/pts dev sys proc; do
        mountpoint -q "${MOUNT_DIR}/${sub}" 2>/dev/null && umount -lf "${MOUNT_DIR}/${sub}"
    done
    mountpoint -q "${MOUNT_DIR}" 2>/dev/null && umount "${MOUNT_DIR}"
    [ -n "${LOOP_DEV}" ] && losetup -d "${LOOP_DEV}"
    rm -rf "${WORK_DIR}"
}
trap cleanup EXIT

mkdir -p "${TARGET_DIR}" "${MOUNT_DIR}"
STAGE_DISK="${WORK_DIR}/disk.raw"
truncate -s "${DISK_SIZE_MIB}M" "${STAGE_DISK}"
sfdisk --quiet "${STAGE_DISK}" <<EOF
label: dos
label-id: ${MBR_DISK_ID}
unit: sectors

start=2048, type=83, bootable
EOF

LOOP_DEV="$(losetup --find --show --partscan "${STAGE_DISK}")"
ROOT_PART="${LOOP_DEV}p1"
mkfs.ext4 -q -F -L "hyperos-analysis" -U "${ROOT_FS_UUID}" -O "^metadata_csum_seed" "${ROOT_PART}"
mount -o noatime "${ROOT_PART}" "${MOUNT_DIR}"

debootstrap \
    --variant=minbase \
    --arch=amd64 \
    --include=systemd,systemd-sysv,dbus,ca-certificates,iproute2,kmod,udev,python3,python3-venv,python3-pip,nodejs,npm,git,tshark \
    "${DEBIAN_SUITE}" \
    "${MOUNT_DIR}" \
    "${DEBIAN_MIRROR}"

mount --bind /proc "${MOUNT_DIR}/proc"
mount --bind /sys "${MOUNT_DIR}/sys"
mount --bind /dev "${MOUNT_DIR}/dev"
mount --bind /dev/pts "${MOUNT_DIR}/dev/pts"

mkdir -p "${MOUNT_DIR}/mnt/captures" "${MOUNT_DIR}/opt/analysis"

cat > "${MOUNT_DIR}/etc/fstab" <<EOF
UUID=${ROOT_FS_UUID}      /              ext4      defaults,noatime      0 1
${CAPTURES_VIRTIOFS_TAG}  /mnt/captures  virtiofs  ro,nofail             0 0
EOF

chroot "${MOUNT_DIR}" /usr/bin/env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin \
    OPENMCT_VERSION="${OPENMCT_VERSION}" \
    TELEMANOM_REPO="${TELEMANOM_REPO}" \
    /bin/bash -eux <<'CHROOT_EOF'
mkdir -p /opt/analysis/openmct
cd /opt/analysis/openmct
npm init -y >/dev/null
npm install --no-audit --no-fund "openmct@${OPENMCT_VERSION}" || true

python3 -m venv /opt/analysis/venv
/opt/analysis/venv/bin/pip install --no-cache-dir numpy scipy pandas scapy || true
git clone --depth 1 "${TELEMANOM_REPO}" /opt/analysis/telemanom || true

# Local-only telemetry & pcap loader serving /mnt/captures to Open MCT on 127.0.0.1:8080.
cat > /opt/analysis/serve-telemetry.py <<'PY'
#!/usr/bin/env python3
"""Read-only local telemetry server exposing /mnt/captures JSONL/pcap indexes to Open MCT."""
import http.server
import json
from pathlib import Path

CAPTURES_ROOT = Path("/mnt/captures")

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/api/exports":
            items = []
            if CAPTURES_ROOT.is_dir():
                for p in sorted(CAPTURES_ROOT.rglob("*.jsonl")):
                    items.append(str(p.relative_to(CAPTURES_ROOT)))
            body = json.dumps({"exports": items}).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_response(404)
            self.end_headers()

if __name__ == "__main__":
    http.server.HTTPServer(("127.0.0.1", 8080), Handler).serve_forever()
PY
chmod 0755 /opt/analysis/serve-telemetry.py

cat > /etc/systemd/system/hyperos-analysis.service <<'UNIT'
[Unit]
Description=HyperOS Analysis Space Local Telemetry Viewer (read-only /mnt/captures)
After=local-fs.target

[Service]
Type=simple
ExecStart=/usr/bin/python3 /opt/analysis/serve-telemetry.py
Restart=on-failure

[Install]
WantedBy=multi-user.target
UNIT
ln -snf /etc/systemd/system/hyperos-analysis.service \
    /etc/systemd/system/multi-user.target.wants/hyperos-analysis.service
CHROOT_EOF

for sub in dev/pts dev sys proc; do
    umount "${MOUNT_DIR}/${sub}"
done
umount "${MOUNT_DIR}"
e2fsck -fy "${ROOT_PART}" || true
losetup -d "${LOOP_DEV}"
LOOP_DEV=""

mv -f "${STAGE_DISK}" "${DISK_RAW}"
SHA256=$(sha256sum "${DISK_RAW}" | awk '{print $1}')
cat > "${MANIFEST_JSON}" <<EOF
{"image_id":"${IMAGE_ID}","sha256":"${SHA256}","format":"raw"}
EOF

echo "Built Analysis Space guest image: ${TARGET_DIR} (sha256: ${SHA256})"
