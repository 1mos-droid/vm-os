//! Strict declarative App Manifest (`app-manifest.json`) parser and discovery
//! matching `docs/proposals/app-manifest.md` (F12).

use crate::rpc::{is_valid_sha256_hex, CreateVmParams, NetworkMode};
use crate::templates::GuestTemplate;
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
    pub network_mode: NetworkMode,
    pub disposable: bool,
    pub display_mode: AppDisplayMode,
    pub shared_folders: Vec<String>,
    pub clipboard_policy: ClipboardPolicy,
    #[serde(default)]
    pub icon: Option<AppIcon>,
}

impl AppManifest {
    /// Convert this app manifest into Contract v2 `create_vm` parameters,
    /// clamping memory to the host ceiling (`128..=3072` MiB).
    pub fn to_create_vm_params(&self, name_override: Option<&str>) -> CreateVmParams {
        CreateVmParams {
            name: name_override.unwrap_or(&self.display_name).to_string(),
            base_image_id: self.base_image_id.clone(),
            vcpu_count: self.resources.vcpu_count,
            ram_mib: self.resources.ram_mib.clamp(128, 3072),
            network_mode: self.network_mode,
            disposable: self.disposable,
        }
    }
}

/// Validate identifier syntax `^[a-z0-9][a-z0-9_-]{0,max_len-1}$`.
pub fn is_valid_lowercase_slug(s: &str, max_len: usize) -> bool {
    if s.is_empty() || s.len() > max_len {
        return false;
    }
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, 'a'..='z' | '0'..='9') {
        return false;
    }
    chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_' | '-'))
}

fn is_valid_version_tag(s: &str) -> bool {
    if s.is_empty() || s.len() > 32 {
        return false;
    }
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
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
    if !(1..=16).contains(&manifest.resources.vcpu_count) {
        return Err(format!(
            "vcpu_count {} outside 1..=16",
            manifest.resources.vcpu_count
        ));
    }
    if !(128..=8192).contains(&manifest.resources.ram_mib) {
        return Err(format!(
            "ram_mib {} outside 128..=8192",
            manifest.resources.ram_mib
        ));
    }
    if manifest.resources.idle_balloon_mib < 64
        || manifest.resources.idle_balloon_mib > manifest.resources.ram_mib
    {
        return Err(format!(
            "idle_balloon_mib {} outside 64..={}",
            manifest.resources.idle_balloon_mib, manifest.resources.ram_mib
        ));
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
            return Err(format!(
                "icon.bytes {} outside 1..={MAX_APP_ICON_BYTES}",
                icon.bytes
            ));
        }
    }

    Ok(manifest)
}

/// Load and validate `/var/lib/hyperos/apps/<app_id>/app-manifest.json`, rejecting
/// symlinks, oversized files, and directory escapes.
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
            network_mode: NetworkMode::Nat,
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
            network_mode: NetworkMode::Isolated,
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
            network_mode: NetworkMode::Nat,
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
            network_mode: NetworkMode::Isolated,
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

/// Append one VM Studio template per installed app manifest whose `base_image_id` is
/// already present in `templates` (installed base images). Manifests that reference a
/// missing base image are skipped (fail closed) so the Studio never offers an unbootable
/// template. Returns the number of templates added.
pub fn merge_app_manifest_templates(
    templates: &mut Vec<GuestTemplate>,
    apps: &[AppManifest],
) -> usize {
    let mut added = 0;
    for app in apps {
        if !templates.iter().any(|t| t.image_id == app.base_image_id) {
            continue;
        }
        let label = format!("{} (App)", app.display_name);
        if templates.iter().any(|t| t.label == label) {
            continue;
        }
        let ram = app.resources.ram_mib.clamp(128, 3072);
        templates.push(GuestTemplate {
            image_id: app.base_image_id.clone(),
            label,
            description: format!(
                "App manifest {} v{} · {} · clipboard {}",
                app.app_id,
                app.version,
                app.network_mode.as_str(),
                app.clipboard_policy.as_str()
            ),
            recommended_min_ram_mib: app.resources.idle_balloon_mib.clamp(128, ram),
            recommended_max_ram_mib: ram,
            recommended_vcpus: app.resources.vcpu_count,
        });
        added += 1;
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn sample_json() -> serde_json::Value {
        serde_json::json!({
            "schema_version": 1,
            "app_id": "disposable-browser",
            "display_name": "Disposable Web Browser",
            "version": "1.0.0",
            "base_image_id": "alpine-3-21-virtio",
            "base_image_rootfs_sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "resources": {
                "vcpu_count": 2,
                "ram_mib": 1024,
                "idle_balloon_mib": 384
            },
            "network_mode": "nat",
            "disposable": true,
            "display_mode": "seamless",
            "shared_folders": ["downloads"],
            "clipboard_policy": "paste-only"
        })
    }

    #[test]
    fn parses_valid_manifest_and_converts_to_create_vm_params() {
        let raw = sample_json().to_string();
        let m = parse_app_manifest_str(&raw, Some("disposable-browser")).unwrap();
        assert_eq!(m.app_id, "disposable-browser");
        assert_eq!(m.clipboard_policy, ClipboardPolicy::PasteOnly);
        let params = m.to_create_vm_params(None);
        assert_eq!(params.ram_mib, 1024);
        assert_eq!(params.network_mode, NetworkMode::Nat);
        assert!(params.disposable);
    }

    #[test]
    fn rejects_unknown_keys_floats_raw_paths_bad_hashes_and_oversized() {
        let mut unknown = sample_json();
        unknown["exec_hook"] = serde_json::json!("sh -c id");
        assert!(parse_app_manifest_str(&unknown.to_string(), None).is_err());

        let mut float_ram = sample_json();
        float_ram["resources"]["ram_mib"] = serde_json::json!(1024.5);
        assert!(parse_app_manifest_str(&float_ram.to_string(), None).is_err());

        let mut bad_folder = sample_json();
        bad_folder["shared_folders"] = serde_json::json!(["../.ssh"]);
        assert!(parse_app_manifest_str(&bad_folder.to_string(), None).is_err());

        let mut raw_path = sample_json();
        raw_path["shared_folders"] = serde_json::json!(["/etc/shadow"]);
        assert!(parse_app_manifest_str(&raw_path.to_string(), None).is_err());

        let mut bad_sha = sample_json();
        bad_sha["base_image_rootfs_sha256"] = serde_json::json!("deadbeef");
        assert!(parse_app_manifest_str(&bad_sha.to_string(), None).is_err());

        let oversized = " ".repeat(MAX_APP_MANIFEST_BYTES + 1);
        assert!(parse_app_manifest_str(&oversized, None).is_err());
    }

    #[test]
    fn rejects_symlinked_manifest_and_discovers_valid_directory() {
        let root = std::env::temp_dir().join(format!("hyperos-apps-{}", uuid::Uuid::new_v4()));
        let app_dir = root.join("disposable-browser");
        fs::create_dir_all(&app_dir).unwrap();
        fs::write(app_dir.join("app-manifest.json"), sample_json().to_string()).unwrap();

        let sym_dir = root.join("sym-app");
        fs::create_dir_all(&sym_dir).unwrap();
        let outside = root.join("outside.json");
        let mut sym_doc = sample_json();
        sym_doc["app_id"] = serde_json::json!("sym-app");
        fs::write(&outside, sym_doc.to_string()).unwrap();
        symlink(&outside, sym_dir.join("app-manifest.json")).unwrap();

        let apps = discover_apps(&root, false);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].app_id, "disposable-browser");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn merges_only_apps_with_installed_base_images_once() {
        let mut templates = crate::templates::default_mock_templates();
        templates.retain(|t| t.image_id == "alpine-3-21-virtio");
        let apps = default_mock_apps();
        let added = merge_app_manifest_templates(&mut templates, &apps);
        // Only alpine-based mock apps qualify; science/analysis bases are not installed.
        let alpine_apps = apps
            .iter()
            .filter(|a| a.base_image_id == "alpine-3-21-virtio")
            .count();
        assert_eq!(added, alpine_apps);
        assert_eq!(templates.len(), 1 + alpine_apps);
        let app_tpl = templates
            .iter()
            .find(|t| t.label.ends_with("(App)"))
            .unwrap();
        assert!(app_tpl.recommended_min_ram_mib <= app_tpl.recommended_max_ram_mib);
        assert!(app_tpl.description.contains("clipboard"));
        // Idempotent
        assert_eq!(merge_app_manifest_templates(&mut templates, &apps), 0);
    }
}
