<p align="center">
  <img src="docs/assets/banner.svg" alt="HyperOS: a malware and research lab OS built for 4 GB machines" width="100%">
</p>

<p align="center">
  <a href="https://github.com/1mos-droid/vm-os/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/1mos-droid/vm-os?include_prereleases&style=for-the-badge&color=22d3ee&labelColor=0b1020"></a>
  <a href="https://github.com/1mos-droid/vm-os/actions/workflows/build-os.yml"><img alt="Image build" src="https://img.shields.io/github/actions/workflow/status/1mos-droid/vm-os/build-os.yml?branch=main&label=image%20build&style=for-the-badge&labelColor=0b1020"></a>
  <a href="https://github.com/1mos-droid/vm-os/actions/workflows/vmm-daemon-ci.yml"><img alt="Daemon CI" src="https://img.shields.io/github/actions/workflow/status/1mos-droid/vm-os/vmm-daemon-ci.yml?branch=main&label=daemon%20CI&style=for-the-badge&labelColor=0b1020"></a>
  <img alt="License" src="https://img.shields.io/badge/license-MIT%20%7C%20Apache--2.0-a78bfa?style=for-the-badge&labelColor=0b1020">
</p>

<p align="center">
  <b>Open a suspicious file in a VM that can't see your network, then throw the VM away.</b><br>
  HyperOS boots from a USB stick and runs every task in its own hardware-isolated <a href="https://crosvm.dev">crosvm</a> VM.
</p>

<p align="center">
  <a href="https://github.com/1mos-droid/vm-os/wiki"><b>📖 Wiki</b></a> ·
  <a href="#-quick-start"><b>🚀 Quick start</b></a> ·
  <a href="ARCHITECTURE.md"><b>📐 Architecture</b></a> ·
  <a href="https://github.com/1mos-droid/vm-os/releases"><b>📦 Releases</b></a>
</p>

---

## 🖥️ See it

<table>
  <tr>
    <td width="50%"><img src="docs/assets/shell-desktop.png" alt="HyperOS desktop: top bar, Space windows with coloured origin edges, and the dock"></td>
    <td width="50%"><img src="docs/assets/vm-studio-spaces.png" alt="VM Studio listing Spaces with state, network and disposable badges"></td>
  </tr>
  <tr>
    <td align="center"><sub><b>Desktop:</b> every window is edged in its Space's colour, drawn by the host</sub></td>
    <td align="center"><sub><b>VM Studio:</b> start, stop, snapshot and capture without a terminal</sub></td>
  </tr>
</table>

<details>
<summary>🔍 More: search launcher, new-Space flow, light theme</summary>
<br>
<img src="docs/assets/shell-action-deck.png" alt="Search launcher opened with the Super key">
<br><br>
<img src="docs/assets/vm-studio-create.png" alt="Creating a disposable, internet-only Space">
<br><br>
<img src="docs/assets/vm-studio-settings-light.png" alt="VM Studio settings in the light theme">
</details>

<sub>Rendered from the real UI code in mock mode. The look comes from <a href="ui-kit/README.md">Strata</a>, HyperOS's design system, inspired by macOS, GNOME, elementary OS and Windows 11.</sub>

## ✨ What you get

<table>
  <tr>
    <td width="33%" valign="top">
      <h3>🗑️ Disposable VMs</h3>
      Every change is thrown away when the VM stops or crashes. Next boot is factory fresh.
    </td>
    <td width="33%" valign="top">
      <h3>⏪ Snapshot rollback</h3>
      Snapshot a clean VM, detonate something, restore in one atomic step.
    </td>
    <td width="33%" valign="top">
      <h3>📡 Packet capture</h3>
      Record a VM's traffic to a <code>.pcap</code> straight from the UI. Opens in Wireshark.
    </td>
  </tr>
  <tr>
    <td valign="top">
      <h3>🛡️ LAN-blocked NAT</h3>
      Guests reach the internet, never your router, your other devices or each other.
    </td>
    <td valign="top">
      <h3>🔒 Immutable host</h3>
      Read-only compressed root, RAM overlay, no kernel modules, crosvm jail + seccomp.
    </td>
    <td valign="top">
      <h3>🪶 Built for 4 GB</h3>
      ZRAM swap, memory ballooning and copy-on-write disks keep the host small.
    </td>
  </tr>
</table>

## 🧭 How it works

```mermaid
flowchart LR
    subgraph host["🔒 HyperOS host · read-only root"]
        ui["🖥️ Desktop &amp;<br/>VM Studio"]
        daemon["⚙️ vmm‑daemon"]
        disk[("💾 Disks · snapshots<br/>captures")]
        ui -- "socket" --> daemon
        daemon --- disk
    end

    subgraph spaces["Spaces · one VM each"]
        iso["🔇 Offline"]
        nat["🌍 Internet only"]
        disp["🗑️ Disposable"]
    end

    daemon --> iso & nat & disp
    nat --> fw{{"🧱 Firewall"}}
    fw -- "allowed" --> net(["🌐 Internet"])
    fw -. "blocked" .-x lan(["🏠 Your LAN"])

    classDef hostNode fill:#20242e,stroke:#7b8cff,color:#f3f5f9
    classDef space fill:#181b23,stroke:#3ccf91,color:#f3f5f9
    classDef guard fill:#181b23,stroke:#f5b74e,color:#f3f5f9
    classDef good fill:#123326,stroke:#3ccf91,color:#f3f5f9
    classDef bad fill:#3a1618,stroke:#ff6b6b,color:#f3f5f9
    class ui,daemon,disk hostNode
    class iso,nat,disp space
    class fw guard
    class net good
    class lan bad
    style host fill:#12151c,stroke:#7b8cff,color:#f3f5f9
    style spaces fill:#12151c,stroke:#3ccf91,color:#f3f5f9
    linkStyle default stroke:#8b93a7,stroke-width:1.5px
```

## 📊 Status

| | |
| --- | --- |
| ✅ **Works in code and tests** | VM lifecycle · disposable VMs · snapshots · packet capture · LAN-blocked NAT · non-root GUI access · unprivileged per-VM crosvm (`61000`–`61254`) · FRET/Ogma runtime assurance + UI · Z3 + Kind 2 Lustre realizability (`host.lus`) · read-only telemetry export · verified boot / A/B updater (`dm-verity`, 1024B `grubenv` fallback, UEFI UKI builder + isolated release signing CI, Ed25519 bundle sigs, hardware TPM 2.0 NV monotonic counter `hyperos-tpm-nv` + PCR anti-rollback) · Ed25519 signed release catalog · multi-monitor DRM/KMS hotplug (`extend`/`mirror`) · host wired Ethernet + default-drop firewall · standalone desktop defconfig · Science Lab & Analysis Space guest builders · CI QEMU boot test + IKOS analysis |
| 🚧 **Built, pending real-hardware test** | Bare-metal UEFI Secure Boot PK/KEK/db enrollment · hardware TPM 2.0 NV counter provisioning (`hyperos-update tpm-nv-init`) · dual-monitor bare-metal hotplug validation · end-to-end KVM guest launch & graphical KMS idle-RAM measurement on 4 GB hardware |
| 🗺️ **Next** | Wi-Fi / `wpa_supplicant` standalone networking · GPU-accelerated (`virtio-gpu` Venus / EGL) guest display forwarding · signed bare-metal v1.0 release |

Full plan and progress: [`docs/REVIEW_FIXES.md`](docs/REVIEW_FIXES.md)

## 🚀 Quick start

> [!WARNING]
> Writing `hyperos.img` to a drive **erases it**. Use a spare USB stick or a scratch disk image.

**1. Check the repo** (no root, no downloads)
```sh
scripts/validate-configs.sh
python3 scripts/test-image-tools.py
```

**2. Build the image** (Buildroot 2025.02.1 · Linux 6.12.20 · Rust with the musl target)

<details>
<summary>Show the build commands (headless or full standalone desktop)</summary>

```sh
curl --fail --location --retry 3 \
  "https://buildroot.org/downloads/buildroot-2025.02.1.tar.xz" -o buildroot.tar.xz
echo 'a3216907e7ce1bbd38413e20b0861641b160ecc40dd7b598febb7f12984b3206  buildroot.tar.xz' | sha256sum -c -
mkdir -p buildroot && tar -xf buildroot.tar.xz -C buildroot --strip-components=1

export HOSTCC="$PWD/scripts/host-gcc-gnu17"
export BR2_CMAKE_CANDIDATES=""
# Use hyperos_x86_64_defconfig (headless) or hyperos_x86_64_desktop_defconfig (full Wayland desktop + VM Studio):
make -C buildroot O="$PWD/output" BR2_EXTERNAL="$PWD/kernel-buildroot" hyperos_x86_64_desktop_defconfig
make -C buildroot O="$PWD/output" -j"$(nproc)"
scripts/validate-configs.sh --image output/images/hyperos.img

# Optional: build dm-verity verified A/B image + update bundle:
scripts/build-verity-ab.sh --images-dir output/images --out-dir output/ab-release
```
</details>

**3. Flash to a USB stick or drive (with optional guest pre-import)**
```sh
sudo guest-images/build-alpine-guest.sh --out-dir out
sudo scripts/install-hyperos.sh --image output/images/hyperos.img --target /dev/sdX --import-guest out/alpine-3-21-virtio
# inside the booted HyperOS:
hyperos-vm status
hyperos-vm alpine-3-21-virtio
```

**Or test everything in QEMU with one command** (needs `/dev/kvm`):
```sh
sudo scripts/test-v1-release.sh --image output/images/hyperos.img
```

More detail: [Getting started on the wiki](https://github.com/1mos-droid/vm-os/wiki/Getting-Started) · [Cloud / nested-KVM testing](docs/CLOUD_TESTING.md)

## 📚 Learn more

| I want to… | Go to |
| --- | --- |
| Understand the design | [Wiki: Architecture](https://github.com/1mos-droid/vm-os/wiki/Architecture) · [`ARCHITECTURE.md`](ARCHITECTURE.md) |
| Drive VMs from code | [Wiki: VM API](https://github.com/1mos-droid/vm-os/wiki/VM-API) |
| Know what's isolated from what | [Wiki: Security model](https://github.com/1mos-droid/vm-os/wiki/Security-Model) · [`SECURITY.md`](SECURITY.md) |
| Hack on the code | [Wiki: Development](https://github.com/1mos-droid/vm-os/wiki/Development) · [`CONTRIBUTING.md`](CONTRIBUTING.md) |

<details>
<summary>📁 Repository layout</summary>

```text
kernel-buildroot/   Buildroot tree: kernel, initramfs, boot, packages, services
vmm-daemon/         Rust daemon that runs crosvm VMs over a Unix-socket API
desktop-shell/      Wayland compositor (Smithay + Slint), DRM/KMS backend
vm-control-ui/      VM Studio GUI (Slint)
ui-kit/             Strata design system shared by both UIs (components, Inter font)
guest-images/       Reproducible Alpine & Debian guest builders
scripts/            Validator, guest import, end-to-end release runner
docs/               Plan, testing guide, proposals, images
```
</details>

## 🤝 Contributing · 🔐 Security · ⚖️ License

- **Contributing:** read [`CONTRIBUTING.md`](CONTRIBUTING.md) and the [Code of Conduct](CODE_OF_CONDUCT.md).
- **Security:** report vulnerabilities privately; see [`SECURITY.md`](SECURITY.md).
- **License:** dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. Upstream components (Linux, Buildroot, GRUB2, runit, nftables, iproute2, crosvm) keep their own licenses; the bundled Inter font is under the SIL Open Font License (`ui-kit/fonts/OFL.txt`).
