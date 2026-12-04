#!/usr/bin/env python3
"""Validate and install a HyperOS declarative app manifest bundle (`app-manifest.json`).

Implements the F12 specification in `docs/proposals/app-manifest.md`:
- Strict `schema_version == 1`, UTF-8, `<= 65536` bytes, no unknown keys
- Rejects symlinks, control chars, floats for integer fields, and raw host paths in `shared_folders`
- Installs verified data-only app bundles under `/var/lib/hyperos/apps/<app_id>/` (`root:hyperos 0750`/`0640`)
"""
from __future__ import annotations

import argparse
import grp
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sys
import tempfile

MAX_MANIFEST_BYTES = 65_536
MAX_ICON_BYTES = 262_144

APP_ID_RE = re.compile(r"^[a-z0-9][a-z0-9_-]{0,47}$")
VERSION_RE = re.compile(r"^[0-9A-Za-z][0-9A-Za-z._+-]{0,31}$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
FOLDER_TAG_RE = re.compile(r"^[a-z0-9][a-z0-9_-]{0,31}$")
ICON_FILE_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}\.(svg|png)$")

TOP_KEYS = {
    "schema_version",
    "app_id",
    "display_name",
    "version",
    "base_image_id",
    "base_image_rootfs_sha256",
    "resources",
    "network_mode",
    "disposable",
    "display_mode",
    "shared_folders",
    "clipboard_policy",
    "icon",
}
RESOURCE_KEYS = {"vcpu_count", "ram_mib", "idle_balloon_mib"}
ICON_KEYS = {"file", "sha256", "bytes"}


def require_exact_int(value: object, field: str, lo: int, hi: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError(f"{field} must be an integer")
    if value < lo or value > hi:
        raise ValueError(f"{field} must be in {lo}..={hi} (got {value})")
    return value


def validate_app_dir(app_dir: Path) -> tuple[dict, Path | None]:
    if not app_dir.exists() or app_dir.is_symlink() or not app_dir.is_dir():
        raise ValueError(f"app directory must be a non-symlink directory: {app_dir}")

    manifest_path = app_dir / "app-manifest.json"
    if not manifest_path.exists() or manifest_path.is_symlink() or not manifest_path.is_file():
        raise ValueError(f"app-manifest.json must be a regular non-symlink file: {manifest_path}")

    raw = manifest_path.read_bytes()
    if len(raw) > MAX_MANIFEST_BYTES:
        raise ValueError(f"app-manifest.json exceeds {MAX_MANIFEST_BYTES} bytes")

    try:
        doc = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ValueError(f"invalid UTF-8 JSON in {manifest_path}: {exc}") from exc

    if not isinstance(doc, dict):
        raise ValueError("app-manifest.json root must be a JSON object")

    unknown = set(doc.keys()) - TOP_KEYS
    missing = (TOP_KEYS - {"icon"}) - set(doc.keys())
    if unknown:
        raise ValueError(f"unknown keys in app-manifest.json: {sorted(unknown)}")
    if missing:
        raise ValueError(f"missing required keys in app-manifest.json: {sorted(missing)}")

    require_exact_int(doc["schema_version"], "schema_version", 1, 1)

    app_id = doc["app_id"]
    if not isinstance(app_id, str) or not APP_ID_RE.fullmatch(app_id):
        raise ValueError(f"invalid app_id: {app_id!r}")
    if app_id != app_dir.name:
        raise ValueError(f"app_id {app_id!r} does not match directory name {app_dir.name!r}")

    display_name = doc["display_name"]
    if not isinstance(display_name, str) or display_name != display_name.strip():
        raise ValueError("display_name must be a trimmed string")
    if not (1 <= len(display_name) <= 64) or any(ord(c) < 0x20 or ord(c) == 0x7F for c in display_name):
        raise ValueError("display_name must be 1..=64 printable non-control characters")

    version = doc["version"]
    if not isinstance(version, str) or not VERSION_RE.fullmatch(version):
        raise ValueError(f"invalid version: {version!r}")

    base_image_id = doc["base_image_id"]
    if not isinstance(base_image_id, str) or not APP_ID_RE.fullmatch(base_image_id):
        raise ValueError(f"invalid base_image_id: {base_image_id!r}")

    rootfs_sha = doc["base_image_rootfs_sha256"]
    if not isinstance(rootfs_sha, str) or not SHA256_RE.fullmatch(rootfs_sha):
        raise ValueError("base_image_rootfs_sha256 must be 64 lowercase hex characters")

    res = doc["resources"]
    if not isinstance(res, dict):
        raise ValueError("resources must be an object")
    if set(res.keys()) != RESOURCE_KEYS:
        raise ValueError(f"resources must have exact keys {sorted(RESOURCE_KEYS)}")
    require_exact_int(res["vcpu_count"], "resources.vcpu_count", 1, 16)
    ram_mib = require_exact_int(res["ram_mib"], "resources.ram_mib", 128, 8192)
    require_exact_int(res["idle_balloon_mib"], "resources.idle_balloon_mib", 64, ram_mib)

    if doc["network_mode"] not in ("isolated", "nat", "host-only"):
        raise ValueError(f"invalid network_mode: {doc['network_mode']!r}")
    if not isinstance(doc["disposable"], bool):
        raise ValueError("disposable must be a boolean")
    if doc["display_mode"] not in ("seamless", "full"):
        raise ValueError(f"invalid display_mode: {doc['display_mode']!r}")

    folders = doc["shared_folders"]
    if not isinstance(folders, list) or len(folders) > 8:
        raise ValueError("shared_folders must be an array of at most 8 logical tags")
    for tag in folders:
        if not isinstance(tag, str) or not FOLDER_TAG_RE.fullmatch(tag):
            raise ValueError(f"invalid shared_folders logical tag: {tag!r}")

    if doc["clipboard_policy"] not in ("disabled", "paste-only", "bidirectional"):
        raise ValueError(f"invalid clipboard_policy: {doc['clipboard_policy']!r}")

    icon_path: Path | None = None
    if "icon" in doc:
        icon = doc["icon"]
        if not isinstance(icon, dict) or set(icon.keys()) != ICON_KEYS:
            raise ValueError(f"icon must be an object with exact keys {sorted(ICON_KEYS)}")
        icon_file = icon["file"]
        if not isinstance(icon_file, str) or not ICON_FILE_RE.fullmatch(icon_file) or ".." in icon_file:
            raise ValueError(f"invalid icon.file: {icon_file!r}")
        expected_bytes = require_exact_int(icon["bytes"], "icon.bytes", 1, MAX_ICON_BYTES)
        expected_sha = icon["sha256"]
        if not isinstance(expected_sha, str) or not SHA256_RE.fullmatch(expected_sha):
            raise ValueError("icon.sha256 must be 64 lowercase hex characters")
        candidate = app_dir / icon_file
        if not candidate.exists() or candidate.is_symlink() or not candidate.is_file():
            raise ValueError(f"icon file must be a regular non-symlink file inside app dir: {candidate}")
        icon_bytes = candidate.read_bytes()
        if len(icon_bytes) != expected_bytes:
            raise ValueError(f"icon.bytes mismatch: declared {expected_bytes}, actual {len(icon_bytes)}")
        actual_sha = hashlib.sha256(icon_bytes).hexdigest()
        if actual_sha != expected_sha:
            raise ValueError(f"icon.sha256 mismatch: declared {expected_sha}, actual {actual_sha}")
        icon_path = candidate

    return doc, icon_path


def install_app(app_dir: Path, apps_dir: Path, force: bool = False) -> str:
    doc, icon_path = validate_app_dir(app_dir)
    app_id = doc["app_id"]

    if apps_dir.is_symlink():
        raise ValueError(f"apps destination must not be a symlink: {apps_dir}")
    apps_dir.mkdir(parents=True, exist_ok=True)
    target = apps_dir / app_id
    if target.exists() and not force:
        raise ValueError(f"app {app_id!r} already exists in {apps_dir} (use --force to overwrite)")

    staging = Path(tempfile.mkdtemp(prefix=f".install-{app_id}-", dir=apps_dir))
    try:
        manifest_dst = staging / "app-manifest.json"
        shutil.copyfile(app_dir / "app-manifest.json", manifest_dst)
        manifest_dst.chmod(0o640)
        if icon_path is not None:
            icon_dst = staging / icon_path.name
            shutil.copyfile(icon_path, icon_dst)
            icon_dst.chmod(0o640)

        staging.chmod(0o750)
        if os.geteuid() == 0:
            try:
                gid = grp.getgrnam("hyperos").gr_gid
                os.chown(staging, 0, gid)
                for p in staging.iterdir():
                    os.chown(p, 0, gid)
            except KeyError:
                pass

        if target.exists():
            shutil.rmtree(target)
        staging.rename(target)
        return app_id
    except Exception:
        shutil.rmtree(staging, ignore_errors=True)
        raise


def verify_app_against_catalog(
    app_dir: Path,
    doc: dict,
    catalog_path: Path,
    pubkey_path: Path | None,
    allow_unsigned: bool = False,
) -> None:
    import importlib.util

    catalog_script = Path(__file__).resolve().with_name("release-catalog.py")
    spec = importlib.util.spec_from_file_location("release_catalog", catalog_script)
    rc = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(rc)

    catalog = rc.verify_signed_catalog(catalog_path, pubkey_path, allow_unsigned=allow_unsigned)
    entry = rc.find_app_entry(catalog, doc["app_id"])
    if entry is None:
        raise ValueError(f"app {doc['app_id']!r} not listed in release catalog")
    manifest_sha = hashlib.sha256((app_dir / "app-manifest.json").read_bytes()).hexdigest()
    if entry["manifest_sha256"] != manifest_sha:
        raise ValueError(
            f"app-manifest.json sha256 {manifest_sha} does not match signed catalog {entry['manifest_sha256']}"
        )
    if entry["base_image_id"] != doc["base_image_id"]:
        raise ValueError(
            f"base_image_id {doc['base_image_id']!r} does not match catalog {entry['base_image_id']!r}"
        )
    if entry["base_image_rootfs_sha256"] != doc["base_image_rootfs_sha256"]:
        raise ValueError("base_image_rootfs_sha256 does not match signed catalog")


def main() -> int:
    parser = argparse.ArgumentParser(description="Validate and install a HyperOS app-manifest.json bundle")
    parser.add_argument("app_dir", type=Path, help="Source app directory containing app-manifest.json")
    parser.add_argument(
        "--apps-dir",
        type=Path,
        default=Path("/var/lib/hyperos/apps"),
        help="Destination apps directory (default: /var/lib/hyperos/apps)",
    )
    parser.add_argument("--catalog", type=Path, default=None, help="Signed release-catalog.json to authenticate bundle")
    parser.add_argument("--pubkey", type=Path, default=None, help="Ed25519 public key PEM (required with --catalog)")
    parser.add_argument("--force", action="store_true", help="Overwrite existing installed app bundle")
    parser.add_argument("--dry-run", action="store_true", help="Validate bundle only without writing")
    args = parser.parse_args()

    doc, icon_path = validate_app_dir(args.app_dir)
    if args.catalog is not None:
        verify_app_against_catalog(args.app_dir, doc, args.catalog, args.pubkey)
    if args.dry_run:
        print(
            f"VALID app-manifest: {doc['app_id']} v{doc['version']} "
            f"(base={doc['base_image_id']}, net={doc['network_mode']}, "
            f"clipboard={doc['clipboard_policy']}, icon={icon_path.name if icon_path else 'none'})"
        )
        return 0

    installed_id = install_app(args.app_dir, args.apps_dir, force=args.force)
    print(f"Installed declarative app bundle '{installed_id}' -> {args.apps_dir / installed_id}")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError) as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        sys.exit(1)
