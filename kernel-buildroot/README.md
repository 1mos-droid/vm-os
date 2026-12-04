# HyperOS image work

The default headless image builds crosvm and minijail from pinned upstream
commits with checked SHA-256 source archives, and installs the x86_64 seccomp
policies. It enables balloon, 2D GPU and TAP networking to match the daemon.
The daemon argument builder uses upstream `--pivot-root` and
`--seccomp-policy-dir`; balloon support is on by default in this crosvm build.
No sandbox-disabling fallback is installed.

Build with the existing Buildroot 2025.02.1 instructions. In addition to the
usual Buildroot prerequisites, install Cargo/Rust with the
`x86_64-unknown-linux-musl` standard library, Python 3, clang/libclang and
pkg-config on the build host. CI installs these and builds crosvm as part of
the image. The crosvm binary uses the target musl loader and libcap/Wayland
libraries, all installed by its Buildroot dependencies; the daemon stays static.
Full crosvm/image compilation and hardware boot remain required acceptance,
not implied by passing configuration checks.

KSM stays built into the kernel but its runit service writes `0`, preserving
the daemon readiness marker. The image supplies `hyperos` GID 970, `kvm` GID 78,
and a locked `desktop` account UID 1000 in `hyperos` and `video`. Per-VM UIDs
61000–61254 are reserved for the daemon; they are not persistent login users.
`/dev/kvm` is `root:kvm 0660` at boot and under udev.

## Import and boot

Only import into an offline image; never into one attached to a running VM.

```sh
sudo guest-images/build-alpine-guest.sh --out-dir out
sudo scripts/import-guest-image.py out/alpine-3-21-virtio output/images/hyperos.img
# Inside a booted HyperOS image, as root or a member of hyperos:
hyperos-vm alpine-3-21-virtio
```

Or perform the full build/import/scratch-host/guest boot flow on a nested-KVM
machine in one command:

```sh
sudo scripts/test-v1-release.sh --image output/images/hyperos.img
```

The runner needs QEMU, accessible `/dev/kvm`, mtools, Python 3, util-linux,
Btrfs mounting support and the Alpine builder's prerequisites. It preserves the
input image, retains serial logs and removes the large scratch disk. Use
`--guest-dir out/alpine-3-21-virtio` to reuse a guest, `--uefi --ovmf PATH` for
OVMF, or `--dry-run` without root/KVM. It checks headless host RAM before VM
creation, KSM off, daemon start success and a guest userspace vsock marker.
Existing images built before the marker was added must be rebuilt for this test.
The vsock listener exists only when the scratch GRUB command line explicitly
requests `hyperos.boot_image=<image_id>`; ordinary host boot starts no VM.

The runner does not test guest persistence across host reboot. It does not
measure graphical idle RAM. No measured RAM numbers are published until real
hardware acceptance produces them.

## UI packaging (B4)

`BR2_PACKAGE_DESKTOP_SHELL` builds the shell with
`--no-default-features --features kms`: Antigravity's C1 DRM/KMS backend with a
software framebuffer, libinput and seatd, and no winit, Mesa, EGL or GBM.
`BR2_PACKAGE_VM_CONTROL_UI` builds VM Studio with
`--no-default-features --features wayland`. Both use locked crate dependencies,
the musl target, and select fontconfig, FreeType and DejaVu fonts for Slint's
software text rendering. They stay off in the default defconfig because the
graphical session has not yet been booted on real hardware.

To build the full standalone graphical desktop image, use the `hyperos_x86_64_desktop_defconfig` profile (which enables eudev, `seatd`, `desktop-shell`, `vm-control-ui`, `cryptsetup`, and `lvm2`):

```sh
make -C buildroot O="$PWD/output" BR2_EXTERNAL="$PWD/kernel-buildroot" hyperos_x86_64_desktop_defconfig
```

When those packages are installed, runit starts `udev`, `seatd`, `network` (wired/USB DHCP + default-drop host firewall, or loopback-only under `hyperos.offline=1`), and `boot-health`, and launches the shell under UID 1000 (`desktop:hyperos:video`). `/usr/bin/hyperos-net` manages uplink status and firewall rules, and `/usr/bin/hyperos-vm` provides full standalone CLI VM/snapshot/capture/assurance/telemetry management. Membership in `hyperos` grants access to `/run/hyperos/vmm.sock` (A3), `/run/hyperos/vsock-cids.json`, and `/var/lib/hyperos/{captures,apps}/`.

## Verified boot, A/B updates, installer & app bundles (B5, F12)

- **Verified boot & A/B image (`B5`):** [VERIFIED_BOOT.md](VERIFIED_BOOT.md) specifies the architecture; `scripts/build-verity-ab.sh` converts a `hyperos.img` build into a 4-partition `hyperos-ab.img` (`ROOT_A`, `ROOT_B`, dual dm-verity hash trees, and `grubenv` A/B selection), and `initramfs/init` enforces fail-closed `dm-verity` root verification when `hyperos.verity_root_hash` is set.
- **Updates & health confirmation:** `/usr/sbin/hyperos-update` stages verified updates into the inactive slot, and `/etc/sv/boot-health/run` confirms healthy boots to prevent fallback on reboot.
- **Bare-metal USB / disk installer:** `scripts/install-hyperos.sh --target /dev/sdX` flashes and SHA-256-verifies any `hyperos*.img` safely.
- **Declarative App Manifests (`F12`):** `scripts/install-app-manifest.py` validates and installs sample `app-manifest.json` bundles (`guest-images/apps/*`) into `/var/lib/hyperos/apps/`.

## Local checks

```sh
scripts/validate-configs.sh
python3 scripts/test-image-tools.py
scripts/test-v1-release.sh --dry-run
```

CI validates resolved Buildroot/kernel configs, Z3 requirement realizability, disk partition structure, installed crosvm/policies, target loader/CLI availability, packaged daemon RPC, IKOS static analysis on minijail, UI crates, and the QEMU `boot-test` job. Real bare-metal KVM + GPU/input hardware acceptance remains a separate manual verification gate.
