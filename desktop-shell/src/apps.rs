//! Strict declarative App Manifest (`app-manifest.json`) parser and discovery
//! for `desktop-shell` Action Deck & compositor clipboard policy enforcement (F12).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// Data-partition root for declarative app bundles (`/var/lib/hyperos/apps`).
pub const APPS_DIR: &str = "/var/lib/hyperos/apps";

/// Hard upper bound on `app-manifest.json` size (`64 KiB`).
pub const MAX_APP_MANIFEST_BYTES: usize = 65_536;

/// Hard upper bound on an optional static icon asset (`256 KiB`).
pub const MAX_APP_ICON_BYTES: u32 = 262_144;

/// How windows launched by an app manifest are presented in `desktop-shell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppDisplayMode {
    #[serde(rename = "seamless")]
    Seamless,
    #[serde(rename = "full")]
    Full,
}

/// Cross-Space host/compositor clipboard boundary policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ClipboardPolicy {
    #[default]
    #[serde(rename = "disabled")]
    Disabled,
    #[serde(rename = "paste-only")]
    PasteOnly,
    #[serde(rename = "bidirectional")]
    Bidirectional,
}

impl ClipboardPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::PasteOnly => "paste-only",
            Self::Bidirectional => "bidirectional",
        }
    }

    pub fn allows_guest_write(self) -> bool {
        matches!(self, Self::Bidirectional)
    }

    pub fn allows_guest_read(self) -> bool {
        matches!(self, Self::PasteOnly | Self::Bidirectional)
    }
}

/// Declarative CPU/memory resource ceilings for an app manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppResources {
    pub vcpu_count: u32,
    pub ram_mib: u32,
    pub idle_balloon_mib: u32,
}

/// Optional static icon metadata confined inside `/var/lib/hyperos/apps/<app_id>/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppIcon {
    pub file: String,
    pub sha256: String,
    pub bytes: u32,
}

/// Declarative HyperOS VM application bundle (`schema_version: 1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppManifest {
    pub schema_version: u32,
    pub app_id: String,
    pub display_name: String,
    pub version: String,
    pub base_image_id: String,
    pub base_image_rootfs_sha256: String,
    pub resources: AppResources,
    pub network_mode: String,
    pub disposable: bool,
    pub display_mode: AppDisplayMode,
    pub shared_folders: Vec<String>,
    pub clipboard_policy: ClipboardPolicy,
    #[serde(default)]
    pub icon: Option<AppIcon>,
}

impl AppManifest {
    pub fn accent_hex(&self) -> &'static str {
        match self.network_mode.as_str() {
            "nat" if self.disposable => "#06b6d4",
            "nat" => "#10b981",
            "host-only" => "#8b5cf6",
            _ => "#f59e0b",
        }
    }

    pub fn subtitle(&self) -> String {
        let mode = match self.display_mode {
            AppDisplayMode::Seamless => "Seamless",
            AppDisplayMode::Full => "Full Desktop",
        };
        format!(
            "{} · {} MiB · {} · clip:{}",
            self.base_image_id,
            self.resources.ram_mib,
            mode,
            self.clipboard_policy.as_str()
        )
    }
}

fn is_valid_lowercase_slug(s: &str, max_len: usize) -> bool {
    if s.is_empty() || s.len() > max_len {
        return false;
    }
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    matches!(first, 'a'..='z' | '0'..='9')
        && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_' | '-'))
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_version_tag(s: &str) -> bool {
    if s.is_empty() || s.len() > 32 {
        return false;
    }
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
}

fn is_valid_icon_filename(s: &str) -> bool {
    if s.is_empty() || s.len() > 68 || s.contains("..") || s.contains('/') || s.contains('\\') {
        return false;
    }
    let Some((stem, ext)) = s.rsplit_once('.') else {
        return false;
    };
    if !matches!(ext, "svg" | "png") || stem.is_empty() {
        return false;
    }
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Strictly parse and validate a JSON string against `app-manifest.json` rules.
pub fn parse_app_manifest_str(
    json: &str,
    expected_dir_name: Option<&str>,
) -> Result<AppManifest, String> {
    if json.len() > MAX_APP_MANIFEST_BYTES {
        return Err(format!(
            "app-manifest.json exceeds {MAX_APP_MANIFEST_BYTES} byte limit"
        ));
    }

    let manifest: AppManifest =
        serde_json::from_str(json).map_err(|e| format!("invalid app-manifest.json schema: {e}"))?;

    if manifest.schema_version != 1 {
        return Err(format!(
            "unsupported app-manifest schema_version {}",
            manifest.schema_version
        ));
    }
    if !is_valid_lowercase_slug(&manifest.app_id, 48) {
        return Err(format!("invalid app_id '{}'", manifest.app_id));
    }
    if let Some(dir_name) = expected_dir_name {
        if manifest.app_id != dir_name {
            return Err(format!(
                "app_id '{}' does not match directory '{dir_name}'",
                manifest.app_id
            ));
        }
    }
    if manifest.display_name.is_empty()
        || manifest.display_name.trim() != manifest.display_name
        || manifest.display_name.chars().count() > 64
        || manifest.display_name.chars().any(|c| c.is_control())
    {
        return Err("display_name must be 1..=64 trimmed non-control characters".to_string());
    }
    if !is_valid_version_tag(&manifest.version) {
        return Err(format!("invalid version '{}'", manifest.version));
    }
    if !is_valid_lowercase_slug(&manifest.base_image_id, 48) {
        return Err(format!(
            "invalid base_image_id '{}'",
            manifest.base_image_id
        ));
    }
    if !is_valid_sha256_hex(&manifest.base_image_rootfs_sha256) {
        return Err("base_image_rootfs_sha256 must be 64 lowercase hex chars".to_string());
    }
    if !matches!(
        manifest.network_mode.as_str(),
        "isolated" | "nat" | "host-only"
    ) {
        return Err(format!("invalid network_mode '{}'", manifest.network_mode));
    }
    if !(1..=16).contains(&manifest.resources.vcpu_count) {
        return Err("vcpu_count outside 1..=16".to_string());
    }
    if !(128..=8192).contains(&manifest.resources.ram_mib) {
        return Err("ram_mib outside 128..=8192".to_string());
    }
    if manifest.resources.idle_balloon_mib < 64
        || manifest.resources.idle_balloon_mib > manifest.resources.ram_mib
    {
        return Err("idle_balloon_mib out of range".to_string());
    }
    if manifest.shared_folders.len() > 8 {
        return Err("shared_folders allows at most 8 logical tags".to_string());
    }
    for tag in &manifest.shared_folders {
        if !is_valid_lowercase_slug(tag, 32) {
            return Err(format!(
                "shared_folders entry '{tag}' must be a logical slug (never a host path)"
            ));
        }
    }
    if let Some(ref icon) = manifest.icon {
        if !is_valid_icon_filename(&icon.file) {
            return Err(format!("invalid icon filename '{}'", icon.file));
        }
        if !is_valid_sha256_hex(&icon.sha256) {
            return Err("icon.sha256 must be 64 lowercase hex chars".to_string());
        }
        if icon.bytes == 0 || icon.bytes > MAX_APP_ICON_BYTES {
            return Err("icon.bytes outside 1..=262144".to_string());
        }
    }

    Ok(manifest)
}

/// Load and validate `/var/lib/hyperos/apps/<app_id>/app-manifest.json`.
pub fn load_app_manifest_dir(app_dir: &Path) -> Result<AppManifest, String> {
    let dir_meta = fs::symlink_metadata(app_dir)
        .map_err(|e| format!("failed to inspect {}: {e}", app_dir.display()))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(format!(
            "app bundle '{}' is a symlink or not a directory",
            app_dir.display()
        ));
    }
    let dir_name = app_dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "invalid app directory name".to_string())?;

    let manifest_path = app_dir.join("app-manifest.json");
    let meta = fs::symlink_metadata(&manifest_path)
        .map_err(|e| format!("missing {}: {e}", manifest_path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("app-manifest.json must be a regular non-symlink file".to_string());
    }
    if meta.len() > MAX_APP_MANIFEST_BYTES as u64 {
        return Err(format!(
            "app-manifest.json exceeds {MAX_APP_MANIFEST_BYTES} bytes"
        ));
    }
    let raw = fs::read(&manifest_path).map_err(|e| format!("read error: {e}"))?;
    let text =
        std::str::from_utf8(&raw).map_err(|_| "app-manifest.json must be UTF-8".to_string())?;
    let manifest = parse_app_manifest_str(text, Some(dir_name))?;

    if let Some(ref icon) = manifest.icon {
        let icon_path = app_dir.join(&icon.file);
        let icon_meta = fs::symlink_metadata(&icon_path)
            .map_err(|e| format!("missing icon asset '{}': {e}", icon.file))?;
        if icon_meta.file_type().is_symlink() || !icon_meta.is_file() {
            return Err("icon file must be a regular non-symlink file inside app dir".to_string());
        }
        if icon_meta.len() != u64::from(icon.bytes) {
            return Err("icon file size mismatch".to_string());
        }
    }

    Ok(manifest)
}

/// Built-in declarative app manifests aligned with `docs/proposals/app-manifest.md`.
pub fn default_mock_apps() -> Vec<AppManifest> {
    const DUMMY_SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    vec![
        AppManifest {
            schema_version: 1,
            app_id: "disposable-browser".into(),
            display_name: "Disposable Web Browser".into(),
            version: "1.0.0".into(),
            base_image_id: "alpine-3-21-virtio".into(),
            base_image_rootfs_sha256: DUMMY_SHA.into(),
            resources: AppResources {
                vcpu_count: 2,
                ram_mib: 1024,
                idle_balloon_mib: 384,
            },
            network_mode: "nat".into(),
            disposable: true,
            display_mode: AppDisplayMode::Seamless,
            shared_folders: vec!["downloads".into()],
            clipboard_policy: ClipboardPolicy::PasteOnly,
            icon: None,
        },
        AppManifest {
            schema_version: 1,
            app_id: "offline-vault".into(),
            display_name: "Offline Document Vault".into(),
            version: "1.0.0".into(),
            base_image_id: "alpine-3-21-virtio".into(),
            base_image_rootfs_sha256: DUMMY_SHA.into(),
            resources: AppResources {
                vcpu_count: 1,
                ram_mib: 512,
                idle_balloon_mib: 256,
            },
            network_mode: "isolated".into(),
            disposable: false,
            display_mode: AppDisplayMode::Full,
            shared_folders: vec![],
            clipboard_policy: ClipboardPolicy::Disabled,
            icon: None,
        },
        AppManifest {
            schema_version: 1,
            app_id: "science-lab".into(),
            display_name: "Science Lab Workspace".into(),
            version: "1.0.0".into(),
            base_image_id: "science-lab-virtio".into(),
            base_image_rootfs_sha256: DUMMY_SHA.into(),
            resources: AppResources {
                vcpu_count: 2,
                ram_mib: 2048,
                idle_balloon_mib: 1024,
            },
            network_mode: "nat".into(),
            disposable: false,
            display_mode: AppDisplayMode::Full,
            shared_folders: vec!["notebooks".into()],
            clipboard_policy: ClipboardPolicy::Bidirectional,
            icon: None,
        },
        AppManifest {
            schema_version: 1,
            app_id: "telemetry-analysis".into(),
            display_name: "Telemetry Analysis Space".into(),
            version: "1.0.0".into(),
            base_image_id: "analysis-space-virtio".into(),
            base_image_rootfs_sha256: DUMMY_SHA.into(),
            resources: AppResources {
                vcpu_count: 2,
                ram_mib: 1536,
                idle_balloon_mib: 512,
            },
            network_mode: "isolated".into(),
            disposable: true,
            display_mode: AppDisplayMode::Full,
            shared_folders: vec!["captures-ro".into()],
            clipboard_policy: ClipboardPolicy::Disabled,
            icon: None,
        },
    ]
}

/// Discover validated declarative app manifests under `/var/lib/hyperos/apps`.
pub fn discover_apps(apps_dir: &Path, mock_mode: bool) -> Vec<AppManifest> {
    let mut found = Vec::new();
    if let Ok(entries) = fs::read_dir(apps_dir) {
        for entry in entries.flatten() {
            if let Ok(manifest) = load_app_manifest_dir(&entry.path()) {
                found.push(manifest);
            }
        }
    }
    found.sort_by(|a, b| a.app_id.cmp(&b.app_id));
    if found.is_empty() && mock_mode {
        default_mock_apps()
    } else {
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_json() -> serde_json::Value {
        serde_json::json!({
            "schema_version": 1,
            "app_id": "offline-vault",
            "display_name": "Offline Document Vault",
            "version": "1.0.0",
            "base_image_id": "alpine-3-21-virtio",
            "base_image_rootfs_sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "resources": {
                "vcpu_count": 1,
                "ram_mib": 512,
                "idle_balloon_mib": 256
            },
            "network_mode": "isolated",
            "disposable": false,
            "display_mode": "full",
            "shared_folders": [],
            "clipboard_policy": "disabled"
        })
    }

    #[test]
    fn enforces_clipboard_policy_and_rejects_bad_manifests() {
        let m = parse_app_manifest_str(&sample_json().to_string(), Some("offline-vault")).unwrap();
        assert!(!m.clipboard_policy.allows_guest_write());
        assert!(!m.clipboard_policy.allows_guest_read());
        assert!(!ClipboardPolicy::PasteOnly.allows_guest_write());
        assert!(ClipboardPolicy::PasteOnly.allows_guest_read());
        assert!(ClipboardPolicy::Bidirectional.allows_guest_write());

        let mut bad = sample_json();
        bad["shared_folders"] = serde_json::json!(["/root/.ssh"]);
        assert!(parse_app_manifest_str(&bad.to_string(), None).is_err());

        let mut extra = sample_json();
        extra["custom_script"] = serde_json::json!("sh -c true");
        assert!(parse_app_manifest_str(&extra.to_string(), None).is_err());
    }
}
