use std::fs;
use std::path::{Path, PathBuf};

pub mod updater;

use capx_core::{Project, ProjectRegistry};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

pub const DEFAULT_SERVER_URL: &str = "https://www.myday.io.vn";

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("server returned error {status}: {body}")]
    Server { status: u16, body: String },
    #[error("missing authentication token")]
    Unauthenticated,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub save_root: PathBuf,
    pub server_url: String,
    pub api_token: Option<String>,
    pub registry: ProjectRegistry,
}

impl Default for AppConfig {
    fn default() -> Self {
        let save_root = directories::UserDirs::new()
            .and_then(|u| u.picture_dir().map(|p| p.join("CapX")))
            .unwrap_or_else(|| PathBuf::from("./capx_captures"));
        Self {
            save_root,
            server_url: DEFAULT_SERVER_URL.to_string(),
            api_token: None,
            registry: ProjectRegistry::default(),
        }
    }
}

impl AppConfig {
    pub fn default_config_path() -> PathBuf {
        directories::ProjectDirs::from("vn", "myday", "CapX")
            .map(|d| d.config_dir().join("config.json"))
            .unwrap_or_else(|| PathBuf::from("capx_config.json"))
    }

    pub fn load_or_default(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), SyncError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        fs::write(path, json)?;
        Ok(())
    }
}

/// Record of a saved capture (local and/or uploaded to `myday.io.vn`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureRecord {
    pub id: Uuid,
    pub local_path: PathBuf,
    pub project_slug: String,
    pub project_name: String,
    pub remote_project_id: Option<String>,
    pub remote_screenshot_id: Option<String>,
    pub share_url: Option<String>,
    pub raw_url: Option<String>,
    pub width: u32,
    pub height: u32,
    pub note: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Saves rendered image bytes locally under `<save_root>/<project_slug>/YYYY-MM/...`
/// and appends an entry to `captures_manifest.json`.
pub fn save_local_capture(
    cfg: &AppConfig,
    bytes: &[u8],
    ext: &str,
    width: u32,
    height: u32,
    note: Option<String>,
) -> Result<CaptureRecord, SyncError> {
    let now = Utc::now();
    let target_path = cfg.registry.build_save_path(&cfg.save_root, now, ext);
    if let Some(parent) = target_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&target_path, bytes)?;

    let active = cfg.registry.active();
    let record = CaptureRecord {
        id: Uuid::new_v4(),
        local_path: target_path,
        project_slug: active.slug.clone(),
        project_name: active.name.clone(),
        remote_project_id: active.remote_project_id.clone(),
        remote_screenshot_id: None,
        share_url: None,
        raw_url: None,
        width,
        height,
        note,
        created_at: now,
    };

    append_manifest(&cfg.save_root.join("captures_manifest.json"), &record)?;
    Ok(record)
}

pub fn load_recent_captures(save_root: &Path, limit: usize) -> Vec<CaptureRecord> {
    let manifest_path = save_root.join("captures_manifest.json");
    let Ok(raw) = fs::read_to_string(manifest_path) else {
        return Vec::new();
    };
    let mut items: Vec<CaptureRecord> = serde_json::from_str(&raw).unwrap_or_default();
    items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    items.truncate(limit);
    items
}

pub fn update_capture_urls(
    save_root: &Path,
    local_id: Uuid,
    remote_id: &str,
    share_url: &str,
    raw_url: &str,
) -> Result<(), SyncError> {
    let manifest_path = save_root.join("captures_manifest.json");
    let mut list: Vec<CaptureRecord> = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if let Some(item) = list.iter_mut().find(|r| r.id == local_id) {
        item.remote_screenshot_id = Some(remote_id.to_string());
        item.share_url = Some(share_url.to_string());
        item.raw_url = Some(raw_url.to_string());
        fs::write(manifest_path, serde_json::to_string_pretty(&list)?)?;
    }
    Ok(())
}

fn append_manifest(manifest_path: &Path, record: &CaptureRecord) -> Result<(), SyncError> {
    if let Some(parent) = manifest_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut list: Vec<CaptureRecord> = fs::read_to_string(manifest_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    list.push(record.clone());
    if list.len() > 500 {
        let drain_count = list.len() - 500;
        list.drain(0..drain_count);
    }
    fs::write(manifest_path, serde_json::to_string_pretty(&list)?)?;
    Ok(())
}

#[derive(Debug, Deserialize)]
struct RemoteProjectDto {
    id: String,
    name: String,
}

#[derive(Debug, Serialize)]
struct PresignRequest<'a> {
    project_slug: &'a str,
    file_name: &'a str,
    mime_type: &'a str,
}

#[derive(Debug, Deserialize)]
struct PresignResponse {
    upload_url: String,
    storage_path: String,
}

#[derive(Debug, Serialize)]
struct CreateScreenshotRequest<'a> {
    remote_project_id: Option<&'a str>,
    project_slug: &'a str,
    project_name: &'a str,
    storage_path: &'a str,
    file_name: &'a str,
    mime_type: &'a str,
    size_bytes: usize,
    width: u32,
    height: u32,
    note: Option<&'a str>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UploadedScreenshot {
    pub id: String,
    pub short_code: String,
    pub share_url: String,
    pub raw_url: String,
}

/// Blocking HTTP client for `personal-timesheet` / `https://www.myday.io.vn/`.
pub struct MyDayClient {
    base_url: String,
    token: String,
    http: reqwest::blocking::Client,
}

impl MyDayClient {
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Result<Self, SyncError> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let token = token.into();
        if token.trim().is_empty() {
            return Err(SyncError::Unauthenticated);
        }
        Ok(Self {
            base_url,
            token,
            http: reqwest::blocking::Client::new(),
        })
    }

    pub fn fetch_remote_projects(&self) -> Result<Vec<Project>, SyncError> {
        let url = format!("{}/api/capx/projects", self.base_url);
        let resp = self.http.get(url).bearer_auth(&self.token).send()?;
        if !resp.status().is_success() {
            return Err(SyncError::Server {
                status: resp.status().as_u16(),
                body: resp.text().unwrap_or_default(),
            });
        }
        let dtos: Vec<RemoteProjectDto> = resp.json()?;
        Ok(dtos
            .into_iter()
            .map(|d| Project::linked(d.name, d.id))
            .collect())
    }

    /// Uploads an encoded image to `myday.io.vn` via presigned URL and returns its short URL.
    pub fn upload_screenshot(
        &self,
        record: &CaptureRecord,
        bytes: &[u8],
        mime_type: &str,
    ) -> Result<UploadedScreenshot, SyncError> {
        let file_name = record
            .local_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("capture.webp");

        let presign_url = format!("{}/api/capx/screenshots/presign", self.base_url);
        let presign_resp = self
            .http
            .post(presign_url)
            .bearer_auth(&self.token)
            .json(&PresignRequest {
                project_slug: &record.project_slug,
                file_name,
                mime_type,
            })
            .send()?;

        if !presign_resp.status().is_success() {
            return Err(SyncError::Server {
                status: presign_resp.status().as_u16(),
                body: presign_resp.text().unwrap_or_default(),
            });
        }
        let presigned: PresignResponse = presign_resp.json()?;

        let put_resp = self
            .http
            .put(&presigned.upload_url)
            .header("Content-Type", mime_type)
            .body(bytes.to_vec())
            .send()?;
        if !put_resp.status().is_success() {
            return Err(SyncError::Server {
                status: put_resp.status().as_u16(),
                body: put_resp.text().unwrap_or_default(),
            });
        }

        let create_url = format!("{}/api/capx/screenshots", self.base_url);
        let create_resp = self
            .http
            .post(create_url)
            .bearer_auth(&self.token)
            .json(&CreateScreenshotRequest {
                remote_project_id: record.remote_project_id.as_deref(),
                project_slug: &record.project_slug,
                project_name: &record.project_name,
                storage_path: &presigned.storage_path,
                file_name,
                mime_type,
                size_bytes: bytes.len(),
                width: record.width,
                height: record.height,
                note: record.note.as_deref(),
            })
            .send()?;

        if !create_resp.status().is_success() {
            return Err(SyncError::Server {
                status: create_resp.status().as_u16(),
                body: create_resp.text().unwrap_or_default(),
            });
        }
        Ok(create_resp.json()?)
    }

    /// Invalidates the old `short_code` on `myday.io.vn` and generates a fresh short URL.
    pub fn regenerate_url(&self, screenshot_id: &str) -> Result<UploadedScreenshot, SyncError> {
        let url = format!(
            "{}/api/capx/screenshots/{}/regenerate-url",
            self.base_url, screenshot_id
        );
        let resp = self.http.post(url).bearer_auth(&self.token).send()?;
        if !resp.status().is_success() {
            return Err(SyncError::Server {
                status: resp.status().as_u16(),
                body: resp.text().unwrap_or_default(),
            });
        }
        Ok(resp.json()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_local_capture_creates_project_folder_and_manifest() {
        let temp_dir = std::env::temp_dir().join(format!("capx_test_{}", Uuid::new_v4()));
        let mut cfg = AppConfig::default();
        cfg.save_root = temp_dir.clone();
        cfg.registry.add_or_select_local("Side Project X");

        let rec = save_local_capture(&cfg, b"fake-png-bytes", "png", 800, 600, Some("bug".into()))
            .expect("save should succeed");

        assert!(rec.local_path.exists());
        assert_eq!(rec.project_slug, "side-project-x");
        let recent = load_recent_captures(&temp_dir, 10);
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].note.as_deref(), Some("bug"));

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
