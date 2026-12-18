use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::SyncError;

pub const LATEST_MANIFEST_URL: &str =
    "https://github.com/tanmle/capx/releases/latest/download/latest.json";

#[derive(Debug, Clone, Deserialize)]
pub struct PlatformAsset {
    pub url: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    pub notes: String,
    pub pub_date: String,
    pub platforms: HashMap<String, PlatformAsset>,
}

#[derive(Debug, Clone)]
pub struct AvailableUpdate {
    pub version: String,
    pub notes: String,
    pub url: String,
    pub sha256: String,
}

pub fn current_platform_key() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows-x86_64"
    } else {
        "macos-universal"
    }
}

/// Compares semantic versions like `"0.1.0"` and `"v0.2.0"`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let parse = |v: &str| -> (u64, u64, u64) {
        let clean = v.trim().trim_start_matches('v');
        let mut parts = clean.split('.').map(|p| p.parse::<u64>().unwrap_or(0));
        (
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
        )
    };
    parse(candidate) > parse(current)
}

pub fn check_for_update(current_version: &str) -> Result<Option<AvailableUpdate>, SyncError> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("capx-updater")
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(20))
        .build()?;
    let resp = client.get(LATEST_MANIFEST_URL).send()?;
    if !resp.status().is_success() {
        return Err(SyncError::Server {
            status: resp.status().as_u16(),
            body: resp.text().unwrap_or_default(),
        });
    }
    let manifest: UpdateManifest = resp.json()?;
    if !is_newer_version(current_version, &manifest.version) {
        return Ok(None);
    }

    let key = current_platform_key();
    let Some(asset) = manifest.platforms.get(key) else {
        return Ok(None);
    };

    Ok(Some(AvailableUpdate {
        version: manifest.version,
        notes: manifest.notes,
        url: asset.url.clone(),
        sha256: asset.sha256.clone(),
    }))
}

/// Downloads the release binary, verifies its SHA-256 checksum, and replaces the current executable.
pub fn apply_self_update(url: &str, expected_sha256: &str) -> Result<PathBuf, SyncError> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("capx-updater")
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(90))
        .build()?;
    let resp = client.get(url).send()?;
    if !resp.status().is_success() {
        return Err(SyncError::Server {
            status: resp.status().as_u16(),
            body: resp.text().unwrap_or_default(),
        });
    }
    let bytes = resp.bytes()?;

    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let actual_sha256 = format!("{:x}", hasher.finalize());
    if !actual_sha256.eq_ignore_ascii_case(expected_sha256.trim()) {
        return Err(SyncError::Server {
            status: 422,
            body: format!(
                "SHA-256 mismatch: expected {}, got {}",
                expected_sha256, actual_sha256
            ),
        });
    }

    let exe_path = std::env::current_exe()?;
    let tmp_path = exe_path.with_extension("new");
    fs::write(&tmp_path, &bytes)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755))?;
    }

    #[cfg(windows)]
    {
        let backup_path = exe_path.with_extension("exe.old");
        let _ = fs::remove_file(&backup_path);
        fs::rename(&exe_path, &backup_path)?;
        fs::rename(&tmp_path, &exe_path)?;
    }

    #[cfg(not(windows))]
    {
        fs::rename(&tmp_path, &exe_path)?;
    }

    Ok(exe_path)
}

/// Removes any leftover `.exe.old` / `.new` file from a previous self-update.
pub fn cleanup_old_binary() {
    let Ok(exe_path) = std::env::current_exe() else {
        return;
    };
    let _ = fs::remove_file(exe_path.with_extension("new"));
    #[cfg(windows)]
    {
        let _ = fs::remove_file(exe_path.with_extension("exe.old"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix() {
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("v0.9.9", "1.0.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.2.1", "v0.2.0"));
    }

    #[test]
    fn manifest_deserializes_github_latest_json() {
        let raw = r#"{
            "version": "v0.2.0",
            "notes": "Release notes",
            "pub_date": "2026-12-13T00:00:00Z",
            "platforms": {
                "windows-x86_64": {
                    "url": "https://example.com/CapX.exe",
                    "sha256": "deadbeef"
                }
            }
        }"#;
        let parsed: UpdateManifest = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.version, "v0.2.0");
        assert_eq!(parsed.platforms["windows-x86_64"].sha256, "deadbeef");
    }
}
