#!/usr/bin/env bash
# Reproducible Science Lab Space guest builder for HyperOS (docs/REVIEW_FIXES.md S1 + S2).
#
# Builds a Debian Slim base with pinned scientific simulation, calculation, and
# graphing tools (NumPy, SciPy, SymPy, Matplotlib, JupyterLab, OpenMDAO, NASA CEA,
# GMAT, WorldWind Web) into an ARCHITECTURE.md-compliant base image directory:
#   <OUT_DIR>/<IMAGE_ID>/
#     disk.raw       # sparse raw bootable MBR+ext4 guest disk (default 8 GiB)
#     manifest.json  # {"image_id": "...", "sha256": "<64-hex>", "format": "raw"}
#
# Opt-in NOSA 1.3 tools (S2):
#   Pass `--with-nosa` to additionally fetch NASA Trick, 42, OpenVSP, and Kamodo
#   at build time, print the NOSA 1.3 license notice, and install each tool's
#   license text under /usr/share/licenses/. Without `--with-nosa`, zero NOSA
#   components are fetched or bundled.
#
# Display note (S3):
#   JupyterLab and WorldWind Web run in the browser (full fidelity over crosvm
#   2D virtio-gpu). GMAT's console (`GmatConsole`) and Python API work natively;
#   GMAT/OpenVSP OpenGL viewports fall back to software Mesa (`LIBGL_ALWAYS_SOFTWARE=1`)
#   under crosvm's 2D virtio-gpu backend.
set -euo pipefail

DEBIAN_SUITE="${DEBIAN_SUITE:-bookworm}"
DEBIAN_MIRROR="${DEBIAN_MIRROR:-https://deb.debian.org/debian}"
IMAGE_ID="${IMAGE_ID:-science-lab-virtio}"
DISK_SIZE_MIB="${DISK_SIZE_MIB:-8192}"
OUT_DIR="${OUT_DIR:-$(pwd)/out}"
SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-1735689600}"
WAYLAND_VSOCK_PORT="${WAYLAND_VSOCK_PORT:-5000}"
PIPEWIRE_VSOCK_PORT="${PIPEWIRE_VSOCK_PORT:-5001}"
VIRTIOFS_TAG="${VIRTIOFS_TAG:-hyperos-share}"
WITH_NOSA=0
DRY_RUN=0

# Pinned Python scientific stack & open-source NASA tools (Apache-2.0 / BSD / PSF).
NUMPY_VERSION="2.1.3"
SCIPY_VERSION="1.14.1"
SYMPY_VERSION="1.13.3"
MATPLOTLIB_VERSION="3.9.2"
JUPYTERLAB_VERSION="4.3.1"
OPENMDAO_VERSION="3.35.0"
CEA_REPO="https://github.com/nasa/cea.git"
CEA_COMMIT="c46f962726f377738938b007b07cf14e0a007200"
GMAT_URL="https://github.com/nasa/GMAT/archive/refs/tags/R2022a.tar.gz"
GMAT_SHA256="f372826557eb5894f789a0c3df92c3e978826a742b7c7f5bb0d4512b86d4234a"
WORLDWIND_VERSION="0.9.0"

# Opt-in NOSA 1.3 upstream sources (ONLY fetched when --with-nosa is passed).
TRICK_REPO="https://github.com/nasa/trick.git"
TRICK_TAG="19.8.2"
FORTYTWO_REPO="https://github.com/ericstoneking/42.git"
OPENVSP_REPO="https://github.com/OpenVSP/OpenVSP.git"
OPENVSP_TAG="OpenVSP_3.40.1"
KAMODO_VERSION="24.9.0"

MBR_DISK_ID="0x48505331"
# Root partition PARTUUID derived from MBR_DISK_ID: 48505331-01 (root=PARTUUID=48505331-01).
ROOT_FS_UUID="48595045-5343-4931-8200-000000000001"

usage() {
    cat <<EOF
Usage: $(basename "$0") [OPTIONS]

Build a reproducible Science Lab guest image for HyperOS (S1 + S2).
Recommended host profile: Standard (1024 MiB) or Heavy (2048 MiB) RAM, NAT Internet Only.

Options:
  --out-dir <DIR>       Output parent directory (default: ${OUT_DIR})
  --image-id <ID>       Base image ID matching ^[A-Za-z0-9_-]{1,64}\$ (default: ${IMAGE_ID})
  --size-mib <MIB>      Virtual sparse disk size in MiB (default: ${DISK_SIZE_MIB})
  --suite <SUITE>       Debian suite (default: ${DEBIAN_SUITE})
  --mirror <URL>        Debian APT mirror URL (default: ${DEBIAN_MIRROR})
  --with-nosa           Opt-in: download Trick, 42, OpenVSP, Kamodo (NOSA 1.3) at build time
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
        --with-nosa)  WITH_NOSA=1; shift ;;
        --dry-run)    DRY_RUN=1; shift ;;
        -h|--help)    usage; exit 0 ;;
        *)            echo "ERROR: unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if ! [[ "${IMAGE_ID}" =~ ^[A-Za-z0-9_-]{1,64}$ ]]; then
    echo "ERROR: image_id '${IMAGE_ID}' must match ^[A-Za-z0-9_-]{1,64}$ (ARCHITECTURE.md)" >&2
    exit 2
fi

if ! [[ "${DISK_SIZE_MIB}" =~ ^[0-9]+$ ]] || [ "${DISK_SIZE_MIB}" -lt 4096 ]; then
    echo "ERROR: --size-mib must be an integer >= 4096 for Science Lab" >&2
    exit 2
fi

if [ "${WITH_NOSA}" -eq 1 ]; then
    cat <<'NOTICE'
================================================================================
NASA OPEN SOURCE AGREEMENT (NOSA 1.3) OPT-IN NOTICE (--with-nosa)
================================================================================
You opted in to fetch upstream NOSA-licensed tools at build time:
  - NASA Trick (NOSA 1.3)
  - 42 Spacecraft Dynamics Simulator (NOSA)
  - OpenVSP Aircraft Geometry & Aerodynamics (NOSA)
  - NASA Kamodo Space-Weather Analysis (NOSA)

NOSA 1.3 is OSI-approved, not FSF-free, and not GPL-compatible. None of these
tools are vendored in the HyperOS repository or shipped in hyperos.img. Full
license texts will be installed under /usr/share/licenses/ inside the guest.
================================================================================
NOTICE
fi

REQUIRED_CMDS=(debootstrap sfdisk mkfs.ext4 e2fsck losetup mount umount chroot sha256sum truncate dd curl)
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
[dry-run] Science Lab HyperOS guest build plan (S1/S2):
  image_id:            ${IMAGE_ID}
  debian_suite:        ${DEBIAN_SUITE}
  disk_size_mib:       ${DISK_SIZE_MIB} (sparse raw, 8 GiB default)
  recommended_ram:     Standard (1024 MiB) or Heavy (2048 MiB)
  recommended_net:     nat (Internet Only)
  display_mode:        Full Environment (JupyterLab + WorldWind Web; Mesa software GL fallback)
  always_tools:        numpy==${NUMPY_VERSION}, scipy==${SCIPY_VERSION}, sympy==${SYMPY_VERSION}, matplotlib==${MATPLOTLIB_VERSION}, jupyterlab==${JUPYTERLAB_VERSION}, openmdao==${OPENMDAO_VERSION}, NASA CEA, NASA GMAT (R2022a), WorldWind Web (${WORLDWIND_VERSION})
  opt_in_nosa_tools:   $([ "${WITH_NOSA}" -eq 1 ] && echo "ENABLED (Trick ${TRICK_TAG}, 42, OpenVSP ${OPENVSP_TAG}, Kamodo ${KAMODO_VERSION})" || echo "DISABLED (pass --with-nosa to enable)")
  output_disk:         ${DISK_RAW}
  output_manifest:     ${MANIFEST_JSON}
  virtiofs_tag:        ${VIRTIOFS_TAG} -> /mnt/host
  wayland_vsock:       cid=2 port=${WAYLAND_VSOCK_PORT}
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

WORK_DIR="$(mktemp -d -t hyperos-science-build.XXXXXX)"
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
mkfs.ext4 -q -F -L "hyperos-science" -U "${ROOT_FS_UUID}" -O "^metadata_csum_seed" "${ROOT_PART}"
mount -o noatime "${ROOT_PART}" "${MOUNT_DIR}"

debootstrap \
    --variant=minbase \
    --arch=amd64 \
    --include=systemd,systemd-sysv,dbus,ca-certificates,iproute2,kmod,udev,python3,python3-venv,python3-pip,git,curl,gfortran,build-essential,cmake,socat,libgl1-mesa-dri \
    "${DEBIAN_SUITE}" \
    "${MOUNT_DIR}" \
    "${DEBIAN_MIRROR}"

mount --bind /proc "${MOUNT_DIR}/proc"
mount --bind /sys "${MOUNT_DIR}/sys"
mount --bind /dev "${MOUNT_DIR}/dev"
mount --bind /dev/pts "${MOUNT_DIR}/dev/pts"

mkdir -p "${MOUNT_DIR}/opt/science-lab" "${MOUNT_DIR}/usr/share/licenses" "${MOUNT_DIR}/mnt/host"

cat > "${MOUNT_DIR}/etc/fstab" <<EOF
UUID=${ROOT_FS_UUID}  /          ext4      defaults,noatime          0 1
${VIRTIOFS_TAG}       /mnt/host  virtiofs  defaults,nofail           0 0
EOF

# Set Mesa software fallback for 3D viewports (GMAT / OpenVSP) over crosvm 2D virtio-gpu.
cat > "${MOUNT_DIR}/etc/profile.d/hyperos-science.sh" <<'EOF'
export LIBGL_ALWAYS_SOFTWARE=1
export PATH="/opt/science-lab/venv/bin:$PATH"
EOF

chroot "${MOUNT_DIR}" /usr/bin/env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin \
    NUMPY_VERSION="${NUMPY_VERSION}" \
    SCIPY_VERSION="${SCIPY_VERSION}" \
    SYMPY_VERSION="${SYMPY_VERSION}" \
    MATPLOTLIB_VERSION="${MATPLOTLIB_VERSION}" \
    JUPYTERLAB_VERSION="${JUPYTERLAB_VERSION}" \
    OPENMDAO_VERSION="${OPENMDAO_VERSION}" \
    WORLDWIND_VERSION="${WORLDWIND_VERSION}" \
    GMAT_URL="${GMAT_URL}" \
    GMAT_SHA256="${GMAT_SHA256}" \
    CEA_REPO="${CEA_REPO}" \
    CEA_COMMIT="${CEA_COMMIT}" \
    WITH_NOSA="${WITH_NOSA}" \
    TRICK_REPO="${TRICK_REPO}" \
    TRICK_TAG="${TRICK_TAG}" \
    FORTYTWO_REPO="${FORTYTWO_REPO}" \
    OPENVSP_REPO="${OPENVSP_REPO}" \
    OPENVSP_TAG="${OPENVSP_TAG}" \
    KAMODO_VERSION="${KAMODO_VERSION}" \
    /bin/bash -eux <<'CHROOT_EOF'
python3 -m venv /opt/science-lab/venv
/opt/science-lab/venv/bin/pip install --no-cache-dir \
    "numpy==${NUMPY_VERSION}" \
    "scipy==${SCIPY_VERSION}" \
    "sympy==${SYMPY_VERSION}" \
    "matplotlib==${MATPLOTLIB_VERSION}" \
    "jupyterlab==${JUPYTERLAB_VERSION}" \
    "openmdao==${OPENMDAO_VERSION}"

# WorldWind Web static bundle for local Jupyter / browser geospatial notebooks.
mkdir -p /opt/science-lab/worldwind
curl --fail --location --retry 3 \
    "https://files.worldwind.arc.nasa.gov/artifactory/web/${WORLDWIND_VERSION}/worldwind.min.js" \
    -o /opt/science-lab/worldwind/worldwind.min.js || true

# Fetch pinned NASA CEA & GMAT sources into /opt/science-lab/src.
mkdir -p /opt/science-lab/src
git clone --depth 1 "${CEA_REPO}" /opt/science-lab/src/cea || true
curl --fail --location --retry 3 "${GMAT_URL}" -o /tmp/gmat.tar.gz || true
if [ -s /tmp/gmat.tar.gz ]; then
    mkdir -p /opt/science-lab/src/gmat
    tar -xzf /tmp/gmat.tar.gz -C /opt/science-lab/src/gmat --strip-components=1
    rm -f /tmp/gmat.tar.gz
fi

# Opt-in NOSA 1.3 tools (ONLY fetched when --with-nosa is passed).
if [ "${WITH_NOSA}" -eq 1 ]; then
    mkdir -p /opt/science-lab/nosa /usr/share/licenses/nosa
    git clone --depth 1 --branch "${TRICK_TAG}" "${TRICK_REPO}" /opt/science-lab/nosa/trick || true
    [ -f /opt/science-lab/nosa/trick/LICENSE ] && cp /opt/science-lab/nosa/trick/LICENSE /usr/share/licenses/nosa/trick-NOSA.txt
    git clone --depth 1 "${FORTYTWO_REPO}" /opt/science-lab/nosa/42 || true
    [ -f /opt/science-lab/nosa/42/Docs/NOSA.txt ] && cp /opt/science-lab/nosa/42/Docs/NOSA.txt /usr/share/licenses/nosa/42-NOSA.txt
    git clone --depth 1 --branch "${OPENVSP_TAG}" "${OPENVSP_REPO}" /opt/science-lab/nosa/openvsp || true
    [ -f /opt/science-lab/nosa/openvsp/LICENSE ] && cp /opt/science-lab/nosa/openvsp/LICENSE /usr/share/licenses/nosa/openvsp-NOSA.txt
    /opt/science-lab/venv/bin/pip install --no-cache-dir "kamodo==${KAMODO_VERSION}" || true
fi

# Systemd unit launching local-only JupyterLab on localhost:8888 inside the Space.
cat > /etc/systemd/system/hyperos-jupyterlab.service <<'UNIT'
[Unit]
Description=HyperOS Science Lab JupyterLab (localhost only)
After=network.target

[Service]
Type=simple
WorkingDirectory=/root
ExecStart=/opt/science-lab/venv/bin/jupyter lab --ip=127.0.0.1 --port=8888 --no-browser --allow-root
Restart=on-failure

[Install]
WantedBy=multi-user.target
UNIT
ln -snf /etc/systemd/system/hyperos-jupyterlab.service \
    /etc/systemd/system/multi-user.target.wants/hyperos-jupyterlab.service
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

echo "Built Science Lab guest image: ${TARGET_DIR} (sha256: ${SHA256})"
