//! Strict HyperOS Release Catalog (`release-catalog.json`) loader & validation.
//!
//! Reads an operator-staged / verified release catalog from
//! `/var/lib/hyperos/catalog/release-catalog.json` (generated and signed with
//! Ed25519 by `scripts/release-catalog.py`) and merges validated entries into
//! VM Studio's Template Store (`StoreTemplate`).

use crate::apps::is_valid_lowercase_slug;
use crate::rpc::{is_valid_image_id, is_valid_sha256_hex};
use crate::studio::{MemoryProfile, NetworkPreset, StoreTemplate, TemplateStatus};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// Default verified catalog path on persistent host storage (`/var/lib/hyperos/catalog`).
pub const DEFAULT_RELEASE_CATALOG_PATH: &str = "/var/lib/hyperos/catalog/release-catalog.json";

/// Hard upper bound on `release-catalog.json` size (`256 KiB`).
pub const MAX_CATALOG_BYTES: usize = 262_144;

/// Baseline monotonic catalog sequence floor.
pub const DEFAULT_MIN_CATALOG_SEQ: u64 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OsReleaseCatalogEntry {
    pub version: String,
    pub security_version: u64,
    pub verity_root_hash: String,
    pub manifest_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogGuestEntry {
    pub image_id: String,
    pub title: String,
    pub summary: String,
    pub version: String,
    pub sha256: String,
    pub download_mb: u32,
    pub logical_disk_gib: u32,
    pub recommended_profile: String,
    pub recommended_network: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogAppEntry {
    pub app_id: String,
    pub display_name: String,
    pub version: String,
    pub manifest_sha256: String,
    pub base_image_id: String,
    pub base_image_rootfs_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseCatalog {
    pub schema_version: u32,
    pub catalog_seq: u64,
    pub generated_at: String,
    #[serde(default)]
    pub os_release: Option<OsReleaseCatalogEntry>,
    pub guest_images: Vec<CatalogGuestEntry>,
    pub apps: Vec<CatalogAppEntry>,
}

fn validate_trimmed_printable(value: &str, field: &str, max_len: usize) -> Result<(), String> {
    if value.is_empty()
        || value.len() > max_len
        || value != value.trim()
        || value.chars().any(|c| c.is_control())
    {
        return Err(format!(
            "{field} must be 1..={max_len} trimmed printable characters"
        ));
    }
    Ok(())
}

fn validate_version_token(value: &str, field: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 32
        || !value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
    {
        return Err(format!("invalid {field}: {value:?}"));
    }
    Ok(())
}

/// Parse and strictly validate a `release-catalog.json` document against schema v1
/// and monotonic sequence floor `min_seq`.
pub fn parse_release_catalog_str(raw: &str, min_seq: u64) -> Result<ReleaseCatalog, String> {
    if raw.len() > MAX_CATALOG_BYTES {
        return Err(format!(
            "release catalog exceeds {MAX_CATALOG_BYTES} bytes ({} B)",
            raw.len()
        ));
    }
    let cat: ReleaseCatalog =
        serde_json::from_str(raw).map_err(|e| format!("invalid release catalog JSON: {e}"))?;

    if cat.schema_version != 1 {
        return Err(format!(
            "unsupported catalog schema_version {} (expected 1)",
            cat.schema_version
        ));
    }
    if cat.catalog_seq == 0 || cat.catalog_seq < min_seq {
        return Err(format!(
            "catalog rollback rejected: catalog_seq {} < min_seq {min_seq}",
            cat.catalog_seq
        ));
    }
    validate_trimmed_printable(&cat.generated_at, "generated_at", 64)?;

    if let Some(ref os) = cat.os_release {
        validate_version_token(&os.version, "os_release.version")?;
        if os.security_version == 0 {
            return Err("os_release.security_version must be >= 1".to_string());
        }
        if !is_valid_sha256_hex(&os.verity_root_hash) || !is_valid_sha256_hex(&os.manifest_sha256) {
            return Err("os_release digest fields must be 64 lowercase hex chars".to_string());
        }
    }

    let mut seen_images = HashSet::new();
    for guest in &cat.guest_images {
        if !is_valid_image_id(&guest.image_id) {
            return Err(format!("invalid catalog image_id: {:?}", guest.image_id));
        }
        if !seen_images.insert(guest.image_id.as_str()) {
            return Err(format!("duplicate catalog image_id: {:?}", guest.image_id));
        }
        validate_trimmed_printable(&guest.title, "guest.title", 80)?;
        validate_trimmed_printable(&guest.summary, "guest.summary", 240)?;
        validate_version_token(&guest.version, "guest.version")?;
        if !is_valid_sha256_hex(&guest.sha256) {
            return Err(format!(
                "invalid sha256 for catalog guest {:?}",
                guest.image_id
            ));
        }
        if guest.download_mb == 0 || guest.download_mb > 65_536 {
            return Err(format!("invalid download_mb for {:?}", guest.image_id));
        }
        if guest.logical_disk_gib == 0 || guest.logical_disk_gib > 1024 {
            return Err(format!("invalid logical_disk_gib for {:?}", guest.image_id));
        }
        if !matches!(
            guest.recommended_profile.as_str(),
            "light" | "standard" | "heavy"
        ) {
            return Err(format!(
                "invalid recommended_profile {:?} for {:?}",
                guest.recommended_profile, guest.image_id
            ));
        }
        if !matches!(
            guest.recommended_network.as_str(),
            "isolated" | "nat" | "host-only"
        ) {
            return Err(format!(
                "invalid recommended_network {:?} for {:?}",
                guest.recommended_network, guest.image_id
            ));
        }
    }

    let mut seen_apps = HashSet::new();
    for app in &cat.apps {
        if !is_valid_lowercase_slug(&app.app_id, 48) {
            return Err(format!("invalid catalog app_id: {:?}", app.app_id));
        }
        if !seen_apps.insert(app.app_id.as_str()) {
            return Err(format!("duplicate catalog app_id: {:?}", app.app_id));
        }
        validate_trimmed_printable(&app.display_name, "app.display_name", 64)?;
        validate_version_token(&app.version, "app.version")?;
        if !is_valid_image_id(&app.base_image_id) {
            return Err(format!(
                "invalid app base_image_id: {:?}",
                app.base_image_id
            ));
        }
        if !is_valid_sha256_hex(&app.manifest_sha256)
            || !is_valid_sha256_hex(&app.base_image_rootfs_sha256)
        {
            return Err(format!("invalid sha256 fields for app {:?}", app.app_id));
        }
    }

    Ok(cat)
}

/// Safely load a release catalog from disk, rejecting symlinks and oversized files.
pub fn load_release_catalog_file(path: &Path, min_seq: u64) -> Result<ReleaseCatalog, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("failed to inspect release catalog {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "release catalog {} must be a regular non-symlink file",
            path.display()
        ));
    }
    if meta.len() > MAX_CATALOG_BYTES as u64 {
        return Err(format!(
            "release catalog {} exceeds {MAX_CATALOG_BYTES} bytes",
            path.display()
        ));
    }
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read release catalog {}: {e}", path.display()))?;
    parse_release_catalog_str(&raw, min_seq)
}

fn parse_profile(s: &str) -> MemoryProfile {
    match s {
        "light" => MemoryProfile::Light,
        "heavy" => MemoryProfile::Heavy,
        _ => MemoryProfile::Standard,
    }
}

fn parse_network(s: &str) -> NetworkPreset {
    match s {
        "nat" => NetworkPreset::SafeWeb,
        "host-only" => NetworkPreset::HomeNetwork,
        _ => NetworkPreset::OfflineVault,
    }
}

/// Merge signed/validated release catalog guest entries into VM Studio's Template Store,
/// updating matching `image_id` cards with signed metadata/digests and appending new ones.
/// Returns the number of entries applied.
pub fn merge_catalog_into_store(
    catalog: &ReleaseCatalog,
    store: &mut Vec<StoreTemplate>,
    installed_image_ids: &[String],
) -> usize {
    let mut applied = 0;
    for entry in &catalog.guest_images {
        let installed = installed_image_ids.iter().any(|id| id == &entry.image_id);
        let card = StoreTemplate {
            image_id: entry.image_id.clone(),
            title: entry.title.clone(),
            summary: format!("{} [sha256:{}…]", entry.summary, &entry.sha256[..12]),
            download_mb: entry.download_mb,
            logical_disk_gib: entry.logical_disk_gib,
            recommended_profile: parse_profile(&entry.recommended_profile),
            recommended_network: parse_network(&entry.recommended_network),
            status: if installed {
                TemplateStatus::Installed
            } else {
                TemplateStatus::Available
            },
            progress_pct: if installed { 100 } else { 0 },
        };
        if let Some(existing) = store.iter_mut().find(|s| s.image_id == entry.image_id) {
            *existing = card;
        } else {
            store.push(card);
        }
        applied += 1;
    }
    applied
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::default_store_catalog;
    use std::os::unix::fs::symlink;

    fn sample_catalog_json() -> serde_json::Value {
        let sha_a = "a".repeat(64);
        let sha_b = "b".repeat(64);
        serde_json::json!({
            "schema_version": 1,
            "catalog_seq": 3,
            "generated_at": "2026-12-04T22:00:00Z",
            "guest_images": [
                {
                    "image_id": "custom-signed-lab",
                    "title": "Signed Custom Lab",
                    "summary": "Verified release-catalog guest image.",
                    "version": "1.2.0",
                    "sha256": sha_a,
                    "download_mb": 310,
                    "logical_disk_gib": 6,
                    "recommended_profile": "heavy",
                    "recommended_network": "nat"
                }
            ],
            "apps": [
                {
                    "app_id": "signed-browser",
                    "display_name": "Signed Browser",
                    "version": "1.0.0",
                    "manifest_sha256": sha_b,
                    "base_image_id": "custom-signed-lab",
                    "base_image_rootfs_sha256": sha_a
                }
            ]
        })
    }

    #[test]
    fn parses_valid_catalog_and_merges_into_store_templates() {
        let raw = sample_catalog_json().to_string();
        let cat = parse_release_catalog_str(&raw, 1).unwrap();
        assert_eq!(cat.catalog_seq, 3);
        assert_eq!(cat.guest_images.len(), 1);

        let mut store = default_store_catalog(&[]);
        let before = store.len();
        let merged = merge_catalog_into_store(&cat, &mut store, &["custom-signed-lab".into()]);
        assert_eq!(merged, 1);
        assert_eq!(store.len(), before + 1);
        let added = store
            .iter()
            .find(|c| c.image_id == "custom-signed-lab")
            .unwrap();
        assert_eq!(added.status, TemplateStatus::Installed);
        assert_eq!(added.recommended_profile, MemoryProfile::Heavy);
        assert_eq!(added.recommended_network, NetworkPreset::SafeWeb);
        assert!(added.summary.contains("aaaaaaaaaaaa"));
    }

    #[test]
    fn rejects_rollback_seq_unknown_keys_and_symlinks() {
        let raw = sample_catalog_json().to_string();
        let err = parse_release_catalog_str(&raw, 4).unwrap_err();
        assert!(err.contains("rollback"), "{err}");

        let mut bad = sample_catalog_json();
        bad["unexpected"] = serde_json::json!(true);
        assert!(parse_release_catalog_str(&bad.to_string(), 1).is_err());

        let root = std::env::temp_dir().join(format!("hyperos-cat-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let real = root.join("real.json");
        let link = root.join("link.json");
        fs::write(&real, &raw).unwrap();
        symlink(&real, &link).unwrap();
        assert!(load_release_catalog_file(&link, 1).is_err());
        assert!(load_release_catalog_file(&real, 1).is_ok());
        let _ = fs::remove_dir_all(&root);
    }
}
