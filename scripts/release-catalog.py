#!/usr/bin/env python3
"""Build, sign, and verify the HyperOS Ed25519 release catalog.

Covers OS A/B release metadata (optional), verified guest base images
(`guest_images`), and declarative app manifests (`apps`) under strict
non-symlink file checks, exact schema validation, and monotonic `catalog_seq`
anti-rollback enforcement.
"""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

MAX_CATALOG_BYTES = 262_144
IMAGE_ID_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")
APP_ID_RE = re.compile(r"^[a-z0-9][a-z0-9_-]{0,47}$")
VERSION_RE = re.compile(r"^[0-9A-Za-z][0-9A-Za-z._+-]{0,31}$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")

TOP_KEYS = {"schema_version", "catalog_seq", "generated_at", "os_release", "guest_images", "apps"}
REQUIRED_TOP_KEYS = {"schema_version", "catalog_seq", "generated_at", "guest_images", "apps"}
OS_RELEASE_KEYS = {"version", "security_version", "verity_root_hash", "manifest_sha256"}
GUEST_KEYS = {
    "image_id",
    "title",
    "summary",
    "version",
    "sha256",
    "download_mb",
    "logical_disk_gib",
    "recommended_profile",
    "recommended_network",
}
APP_KEYS = {
    "app_id",
    "display_name",
    "version",
    "manifest_sha256",
    "base_image_id",
    "base_image_rootfs_sha256",
}

DEFAULT_GUEST_META = {
    "alpine-3-21-virtio": (
        "Alpine Quick Space",
        "Ultra-lightweight instant environment for disposable browsing and offline vaults.",
        "3.21",
        84,
        2,
        "light",
        "isolated",
    ),
    "debian-12-slim-virtio": (
        "Debian Everyday Workstation",
        "Full-featured Linux apps, documents, browser, and Wayland/PipeWire audio ready.",
        "12",
        240,
        4,
        "standard",
        "nat",
    ),
    "linux-demo": (
        "Privacy Vault Minimal",
        "Compact air-gapped document and key storage Space with zero network stack.",
        "1.0",
        64,
        2,
        "light",
        "isolated",
    ),
    "science-lab-virtio": (
        "Science Lab (GMAT & OpenMDAO)",
        "Scientific simulation, JupyterLab, GMAT, OpenMDAO, and NASA CEA (Full Desktop).",
        "1.0",
        980,
        8,
        "heavy",
        "nat",
    ),
    "analysis-space-virtio": (
        "Telemetry & Capture Analysis",
        "Open MCT & Telemanom offline viewer mounted read-only on /mnt/captures.",
        "1.0",
        420,
        4,
        "standard",
        "isolated",
    ),
}


def require_exact_int(value: object, field: str, lo: int, hi: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError(f"{field} must be an integer")
    if value < lo or value > hi:
        raise ValueError(f"{field} must be in {lo}..={hi} (got {value})")
    return value


def require_printable_str(value: object, field: str, max_len: int) -> str:
    if not isinstance(value, str) or value != value.strip() or not (1 <= len(value) <= max_len):
        raise ValueError(f"{field} must be a trimmed string of 1..={max_len} chars")
    if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in value):
        raise ValueError(f"{field} contains control characters")
    return value


def parse_and_validate_catalog(raw_bytes: bytes, min_seq: int = 1) -> dict:
    if len(raw_bytes) > MAX_CATALOG_BYTES:
        raise ValueError(f"release catalog exceeds {MAX_CATALOG_BYTES} bytes")
    try:
        doc = json.loads(raw_bytes.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ValueError(f"invalid UTF-8 JSON in release catalog: {exc}") from exc

    if not isinstance(doc, dict):
        raise ValueError("release catalog root must be a JSON object")
    unknown = set(doc.keys()) - TOP_KEYS
    missing = REQUIRED_TOP_KEYS - set(doc.keys())
    if unknown:
        raise ValueError(f"unknown keys in release catalog: {sorted(unknown)}")
    if missing:
        raise ValueError(f"missing required keys in release catalog: {sorted(missing)}")

    require_exact_int(doc["schema_version"], "schema_version", 1, 1)
    seq = require_exact_int(doc["catalog_seq"], "catalog_seq", 1, 1_000_000_000)
    if seq < min_seq:
        raise ValueError(f"catalog rollback rejected: catalog_seq ({seq}) < min_seq ({min_seq})")
    require_printable_str(doc["generated_at"], "generated_at", 64)

    os_rel = doc.get("os_release")
    if os_rel is not None:
        if not isinstance(os_rel, dict) or set(os_rel.keys()) != OS_RELEASE_KEYS:
            raise ValueError(f"os_release must have exact keys {sorted(OS_RELEASE_KEYS)}")
        ver = require_printable_str(os_rel["version"], "os_release.version", 32)
        if not VERSION_RE.fullmatch(ver):
            raise ValueError(f"invalid os_release.version: {ver!r}")
        require_exact_int(os_rel["security_version"], "os_release.security_version", 1, 1_000_000_000)
        for digest_key in ("verity_root_hash", "manifest_sha256"):
            dval = os_rel[digest_key]
            if not isinstance(dval, str) or not SHA256_RE.fullmatch(dval):
                raise ValueError(f"invalid os_release.{digest_key}")

    guests = doc["guest_images"]
    if not isinstance(guests, list):
        raise ValueError("guest_images must be a JSON array")
    seen_images: set[str] = set()
    for entry in guests:
        if not isinstance(entry, dict) or set(entry.keys()) != GUEST_KEYS:
            raise ValueError(f"guest_images entry must have exact keys {sorted(GUEST_KEYS)}")
        img_id = entry["image_id"]
        if not isinstance(img_id, str) or not IMAGE_ID_RE.fullmatch(img_id):
            raise ValueError(f"invalid guest image_id: {img_id!r}")
        if img_id in seen_images:
            raise ValueError(f"duplicate guest image_id in catalog: {img_id!r}")
        seen_images.add(img_id)
        require_printable_str(entry["title"], f"guest[{img_id}].title", 80)
        require_printable_str(entry["summary"], f"guest[{img_id}].summary", 240)
        ver = require_printable_str(entry["version"], f"guest[{img_id}].version", 32)
        if not VERSION_RE.fullmatch(ver):
            raise ValueError(f"invalid guest version for {img_id}: {ver!r}")
        if not isinstance(entry["sha256"], str) or not SHA256_RE.fullmatch(entry["sha256"]):
            raise ValueError(f"invalid guest sha256 for {img_id}")
        require_exact_int(entry["download_mb"], f"guest[{img_id}].download_mb", 1, 65_536)
        require_exact_int(entry["logical_disk_gib"], f"guest[{img_id}].logical_disk_gib", 1, 1024)
        if entry["recommended_profile"] not in ("light", "standard", "heavy"):
            raise ValueError(f"invalid recommended_profile for {img_id}: {entry['recommended_profile']!r}")
        if entry["recommended_network"] not in ("isolated", "nat", "host-only"):
            raise ValueError(f"invalid recommended_network for {img_id}: {entry['recommended_network']!r}")

    apps = doc["apps"]
    if not isinstance(apps, list):
        raise ValueError("apps must be a JSON array")
    seen_apps: set[str] = set()
    for entry in apps:
        if not isinstance(entry, dict) or set(entry.keys()) != APP_KEYS:
            raise ValueError(f"apps entry must have exact keys {sorted(APP_KEYS)}")
        app_id = entry["app_id"]
        if not isinstance(app_id, str) or not APP_ID_RE.fullmatch(app_id):
            raise ValueError(f"invalid app_id: {app_id!r}")
        if app_id in seen_apps:
            raise ValueError(f"duplicate app_id in catalog: {app_id!r}")
        seen_apps.add(app_id)
        require_printable_str(entry["display_name"], f"app[{app_id}].display_name", 64)
        ver = require_printable_str(entry["version"], f"app[{app_id}].version", 32)
        if not VERSION_RE.fullmatch(ver):
            raise ValueError(f"invalid app version for {app_id}: {ver!r}")
        base_id = entry["base_image_id"]
        if not isinstance(base_id, str) or not IMAGE_ID_RE.fullmatch(base_id):
            raise ValueError(f"invalid app base_image_id for {app_id}: {base_id!r}")
        for key in ("manifest_sha256", "base_image_rootfs_sha256"):
            if not isinstance(entry[key], str) or not SHA256_RE.fullmatch(entry[key]):
                raise ValueError(f"invalid {key} for app {app_id}")

    return doc


def verify_ed25519_file(payload_path: Path, sig_path: Path, pubkey_path: Path) -> None:
    for p, label in ((payload_path, "catalog"), (sig_path, "signature"), (pubkey_path, "public key")):
        if not p.exists() or p.is_symlink() or not p.is_file():
            raise ValueError(f"{label} must be an existing regular non-symlink file: {p}")

    sig_text = sig_path.read_text(encoding="utf-8").strip()
    if not sig_text:
        raise ValueError(f"empty signature file: {sig_path}")
    with tempfile.NamedTemporaryFile(prefix="hyperos-cat-sig-", delete=False) as tmp:
        raw_sig_path = Path(tmp.name)
    try:
        subprocess.run(
            ["openssl", "base64", "-d", "-A", "-in", str(sig_path), "-out", str(raw_sig_path)],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        res = subprocess.run(
            [
                "openssl",
                "pkeyutl",
                "-verify",
                "-pubin",
                "-inkey",
                str(pubkey_path),
                "-rawin",
                "-in",
                str(payload_path),
                "-sigfile",
                str(raw_sig_path),
            ],
            capture_output=True,
            text=True,
        )
        if res.returncode != 0:
            raise ValueError(f"Ed25519 catalog signature verification failed ({sig_path})")
    finally:
        raw_sig_path.unlink(missing_ok=True)


def verify_signed_catalog(
    catalog_path: Path,
    pubkey_path: Path | None,
    sig_path: Path | None = None,
    min_seq: int = 1,
    allow_unsigned: bool = False,
) -> dict:
    if not catalog_path.exists() or catalog_path.is_symlink() or not catalog_path.is_file():
        raise ValueError(f"catalog must be an existing regular non-symlink file: {catalog_path}")
    if pubkey_path is None:
        if not allow_unsigned:
            raise ValueError("Ed25519 --pubkey is required to verify release catalog")
    else:
        actual_sig = sig_path or Path(f"{catalog_path}.sig")
        verify_ed25519_file(catalog_path, actual_sig, pubkey_path)

    return parse_and_validate_catalog(catalog_path.read_bytes(), min_seq=min_seq)


def find_guest_entry(catalog: dict, image_id: str) -> dict | None:
    for entry in catalog.get("guest_images", []):
        if entry["image_id"] == image_id:
            return entry
    return None


def find_app_entry(catalog: dict, app_id: str) -> dict | None:
    for entry in catalog.get("apps", []):
        if entry["app_id"] == app_id:
            return entry
    return None


def sign_ed25519_file(payload_path: Path, privkey_path: Path, out_sig_path: Path) -> None:
    if not privkey_path.exists() or privkey_path.is_symlink() or not privkey_path.is_file():
        raise ValueError(f"signing key must be a regular non-symlink file: {privkey_path}")
    with tempfile.NamedTemporaryFile(prefix="hyperos-cat-rawsig-", delete=False) as tmp:
        raw_sig = Path(tmp.name)
    try:
        subprocess.run(
            [
                "openssl",
                "pkeyutl",
                "-sign",
                "-inkey",
                str(privkey_path),
                "-rawin",
                "-in",
                str(payload_path),
                "-out",
                str(raw_sig),
            ],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        b64 = subprocess.check_output(
            ["openssl", "base64", "-A", "-in", str(raw_sig)],
            text=True,
        ).strip()
        out_sig_path.write_text(b64 + "\n", encoding="utf-8")
        out_sig_path.chmod(0o644)
    finally:
        raw_sig.unlink(missing_ok=True)


def cmd_keygen(args: argparse.Namespace) -> int:
    out_dir: Path = args.out_dir
    out_dir.mkdir(parents=True, exist_ok=True)
    priv = out_dir / "release-priv.pem"
    pub = out_dir / "release-pub.pem"
    if (priv.exists() or pub.exists()) and not args.force:
        raise ValueError(f"key files already exist in {out_dir} (pass --force to overwrite)")
    subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv)], check=True)
    priv.chmod(0o600)
    subprocess.run(["openssl", "pkey", "-in", str(priv), "-pubout", "-out", str(pub)], check=True)
    pub.chmod(0o644)
    print(f"Generated Ed25519 keypair: priv={priv} (0600) pub={pub} (0644)")
    return 0


def cmd_build(args: argparse.Namespace) -> int:
    seq = require_exact_int(args.seq, "--seq", 1, 1_000_000_000)
    guests = []
    for gdir in sorted(args.guest_dir, key=lambda p: p.name):
        manifest_path = gdir / "manifest.json"
        if not manifest_path.is_file() or manifest_path.is_symlink():
            raise ValueError(f"missing or symlinked guest manifest: {manifest_path}")
        gm = json.loads(manifest_path.read_text(encoding="utf-8"))
        img_id = gm["image_id"]
        sha = gm["sha256"]
        meta = DEFAULT_GUEST_META.get(
            img_id,
            (
                img_id,
                f"Signed HyperOS guest base image ({img_id})",
                "1.0",
                max(1, (gdir / "disk.raw").stat().st_size // (1024 * 1024)) if (gdir / "disk.raw").is_file() else 64,
                4,
                "standard",
                "nat",
            ),
        )
        guests.append(
            {
                "image_id": img_id,
                "title": meta[0],
                "summary": meta[1],
                "version": meta[2],
                "sha256": sha,
                "download_mb": meta[3],
                "logical_disk_gib": meta[4],
                "recommended_profile": meta[5],
                "recommended_network": meta[6],
            }
        )

    apps = []
    if args.apps_dir is not None:
        if not args.apps_dir.is_dir() or args.apps_dir.is_symlink():
            raise ValueError(f"apps_dir must be a non-symlink directory: {args.apps_dir}")
        for entry in sorted(args.apps_dir.iterdir(), key=lambda p: p.name):
            if not entry.is_dir() or entry.is_symlink():
                continue
            mp = entry / "app-manifest.json"
            if not mp.is_file() or mp.is_symlink():
                continue
            raw = mp.read_bytes()
            doc = json.loads(raw.decode("utf-8"))
            apps.append(
                {
                    "app_id": doc["app_id"],
                    "display_name": doc["display_name"],
                    "version": doc["version"],
                    "manifest_sha256": hashlib.sha256(raw).hexdigest(),
                    "base_image_id": doc["base_image_id"],
                    "base_image_rootfs_sha256": doc["base_image_rootfs_sha256"],
                }
            )

    catalog = {
        "schema_version": 1,
        "catalog_seq": seq,
        "generated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "guest_images": guests,
        "apps": apps,
    }
    if args.os_manifest is not None:
        raw_om = args.os_manifest.read_bytes()
        om = json.loads(raw_om.decode("utf-8"))
        catalog["os_release"] = {
            "version": om["version"],
            "security_version": int(om.get("security_version", 1)),
            "verity_root_hash": om["verity"]["root_hash"],
            "manifest_sha256": hashlib.sha256(raw_om).hexdigest(),
        }

    rendered = (json.dumps(catalog, indent=2) + "\n").encode("utf-8")
    parse_and_validate_catalog(rendered, min_seq=1)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_bytes(rendered)
    args.out.chmod(0o644)

    if args.sign_key is not None:
        sig_out = Path(f"{args.out}.sig")
        sign_ed25519_file(args.out, args.sign_key, sig_out)
        print(f"Built & signed catalog seq={seq} ({len(guests)} guests, {len(apps)} apps) -> {args.out} (+ .sig)")
    else:
        print(f"Built unsigned catalog seq={seq} ({len(guests)} guests, {len(apps)} apps) -> {args.out}")
    return 0


def cmd_verify(args: argparse.Namespace) -> int:
    doc = verify_signed_catalog(
        args.catalog,
        args.pubkey,
        sig_path=args.sig,
        min_seq=args.min_seq,
        allow_unsigned=False,
    )
    print(
        f"VERIFIED catalog seq={doc['catalog_seq']} "
        f"guests={len(doc['guest_images'])} apps={len(doc['apps'])}"
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_kg = sub.add_parser("keygen", help="Generate an Ed25519 signing keypair")
    p_kg.add_argument("--out-dir", type=Path, required=True)
    p_kg.add_argument("--force", action="store_true")
    p_kg.set_defaults(func=cmd_keygen)

    p_b = sub.add_parser("build", help="Build and optionally Ed25519-sign release-catalog.json")
    p_b.add_argument("--out", type=Path, required=True)
    p_b.add_argument("--seq", type=int, default=1)
    p_b.add_argument("--guest-dir", type=Path, action="append", default=[])
    p_b.add_argument("--apps-dir", type=Path, default=None)
    p_b.add_argument("--os-manifest", type=Path, default=None)
    p_b.add_argument("--sign-key", type=Path, default=None)
    p_b.set_defaults(func=cmd_build)

    p_v = sub.add_parser("verify", help="Verify Ed25519 signature, schema, and monotonic seq")
    p_v.add_argument("--catalog", type=Path, required=True)
    p_v.add_argument("--pubkey", type=Path, required=True)
    p_v.add_argument("--sig", type=Path, default=None)
    p_v.add_argument("--min-seq", type=int, default=1)
    p_v.set_defaults(func=cmd_verify)

    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        sys.exit(1)
