# Verified boot and A/B update design (B5)

Status: design specification and active software implementation (`scripts/build-verity-ab.sh`, `initramfs/init`, `usr/sbin/hyperos-update`, `etc/sv/boot-health/run`, `scripts/release-catalog.py`). The single-root `hyperos.img` image remains the default CI disk layout; verified A/B images (`hyperos-ab.img`) and signed update bundles are built via `scripts/build-verity-ab.sh`.

## Boot chain and trust

Release images use UEFI Secure Boot with an enrolled release certificate and
signed unified kernel images (UKIs). Each UKI contains the kernel, initramfs,
fixed command line, slot identity, and the SHA-256 dm-verity root hash. No
external command line may override the embedded verity parameters. Signing
keys stay outside the repository and ordinary image CI; an isolated signing
job signs a verified build artifact. Test keys are explicitly development-only.

Keep EROFS read-only, but mount it through dm-verity before constructing the
existing volatile OverlayFS. Generate the verity tree from the final EROFS
bytes, after all target hooks. Include the data block count, hash offset, salt,
and root hash in the UKI. Enable built-in device mapper, dm-verity, SHA-256,
and the required signature facilities. Stage `veritysetup` and its libraries in
the initramfs using its existing dependency copier. A missing or invalid tree
must fail closed, without the current interactive root-shell recovery path.
Writable Btrfs guest data is separate and is not authenticated by dm-verity.

BIOS remains a clearly labeled development/recovery path: it can check EROFS
integrity through verity, but cannot authenticate a root hash on mutable boot
media. It cannot provide the UEFI trust guarantee. TPM PCR measurement can
record UKI identity later; it is optional and is not an authentication bypass.

## Slots and activation

Use an ESP, fixed root A and root B partitions (each carrying EROFS plus its
verity tree), then the existing final expandable Btrfs data partition. Give
all partitions distinct stable PARTUUIDs. Each root slot has its matching UKI
in a separate ESP file. Retain the previous complete UKI and root pair until
the new pair has passed boot health checks.

GRUB stores `active_slot`, `pending_slot`, `tries_left` and `last_good_slot`
in a fixed-size environment block on the ESP. A pending slot gets three
attempts. Persist the decremented counter before transferring control; if
that write fails, boot the last-good slot. With zero attempts left, clear the
pending selection and fall back. Only permit selection among signed UKIs;
GRUB must not expose an unsigned kernel, initramfs, editable command line or
unrestricted command shell in the Secure Boot path. Validate GRUB lockdown,
UKI signature enforcement, and environment writes on the supported firmware
before choosing this implementation over direct firmware UKI boot management.

The updater runs locally as root, holds one exclusive update lock, rejects
stateless mode, and resolves the running slot from the authenticated boot
metadata. It verifies a signed release manifest covering version, architecture,
sizes, UKIs, root images and verity parameters before opening any partition
for writing. Never trust a user-supplied device path or write the active slot.
Check target sizes, free ESP space, release compatibility and all digests.

Write and flush the inactive root; verify it by reading back. Write the UKI
to a temporary ESP file, flush and atomically rename it. Only then update and
flush the GRUB pending state. A power loss before activation must leave the
last-good pair bootable. Never reformat, resize or migrate guest data in the
ordinary update transaction. Failures retain the previous pair and produce
an actionable error, without silently marking the update healthy.

An early runit health service checks dm-verity status, mounted data, KSM off,
storage readiness and the daemon socket, then marks the slot good. Graphical
images additionally require a working shell session. A watchdog resets a hung
boot so the attempt counter can reach fallback. Keep manual rollback available
to the last signed, compatible slot; do not claim anti-rollback security without
a reviewed TPM-backed version policy.

## Migration and acceptance

The present disk has one root and data as partition 3. Adding a root slot shifts
data and cannot be an ordinary in-place update. The first A/B release therefore
requires backup, installation on new media, verified guest-data restore and a
documented recovery path. Do not silently repartition deployed disks.

Before shipping: test a modified EROFS block, tree, UKI, signature and command
line; wrong signing keys; truncated payloads; a full ESP; concurrent updates;
every activation power-cut boundary; three unsuccessful boots and fallback;
healthy-slot confirmation; stateless rejection; and guest data surviving both
an update and rollback. Test on UEFI Secure Boot hardware and QEMU/OVMF with
explicit enrollment. BIOS tests must report the weaker integrity-only property.

Review choices: release certificate enrollment/revocation, GRUB's exact locked
UKI chain, root slot capacity, initial migration support, and TPM anti-rollback
policy. No production signing keys or destructive disk migration are supplied
by this design.

## Implemented components

- **Verified A/B image, UEFI UKI & update builder ([`scripts/build-verity-ab.sh`](../scripts/build-verity-ab.sh)):** Generates 4-partition A/B disk images (`HYPEROS_EFI`, verified EROFS + `dm-verity` root A, standby root B, expandable `HYPEROS_DATA`), a 1024-byte `/EFI/BOOT/grubenv` (`tries_left` 3 -> 2 -> 1 -> automatic `last_good_slot` fallback), `security_version`, optional UEFI Unified Kernel Image (`--build-uki` -> `EFI/Linux/hyperos-slot-a.efi` with fixed `dm-verity` root hash/offset `.cmdline`, `sbsign` + `sbverify`), and optional Ed25519 `update-manifest.json.sig` (`--bundle-signing-key`).
- **Isolated release signing pipeline ([`.github/workflows/release-sign.yml`](../.github/workflows/release-sign.yml)):** `workflow_dispatch`-only job consuming a completed `Build HyperOS` artifact, signing UEFI `BOOTX64.EFI` + `hyperos-slot-a.efi` UKI + Ed25519 `update-manifest.json.sig` + `release-catalog.json.sig` using isolated signing secrets (failing closed unless `allow_ephemeral_dev_keys=true` is explicitly requested for a dev dry-run), verifying all signatures, and shredding private keys in an `if: always()` teardown step.
- **Hardware TPM 2.0 NV monotonic counter ([`package/hyperos-tpm-nv`](package/hyperos-tpm-nv/src/hyperos-tpm-nv.c)):** Zero-dependency C99 TCG TPM 2.0 wire-protocol utility packaged into both defconfigs (`BR2_PACKAGE_HYPEROS_TPM_NV=y`) that manages NV index `0x01400001` (`TPMA_NV_COUNTER`, 64-bit monotonic counter) directly over `/dev/tpmrm0` (`probe`, `init-counter`, `read-counter`, `increment-counter --target N`).
- **A/B updater & TPM anti-rollback policy ([`usr/sbin/hyperos-update`](rootfs-overlay/usr/sbin/hyperos-update)):** Preserves per-slot `verity_offset_{a,b}` and `security_version_{a,b}` across `apply` / `confirm-boot` / `rollback`, verifies Ed25519 `.sig` files and optional UKI SHA-256 digests when configured (`--require-signature`, `--pubkey`, or `/etc/hyperos/keys/release-pub.pem`), provisions and advances TPM 2.0 NV index `0x01400001` (`hyperos-update tpm-nv-init` + `confirm-boot`), rejects any bundle or rollback below `max(policy_min, esp_min, tpm_nv_counter)`, and records confirmed PCR + NV counter state in `/var/lib/hyperos/rollback-policy.json`.
- **Ed25519 signed release catalog ([`scripts/release-catalog.py`](../scripts/release-catalog.py)):** Signs and verifies guest base images, declarative app manifests, and A/B OS release metadata with monotonic `catalog_seq`, integrated into `import-guest-image.py`, `install-app-manifest.py`, and `vm-control-ui`.


