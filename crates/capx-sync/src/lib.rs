use std::fs;
use std::path::{Path, PathBuf};

pub mod updater;

use capx_core::{Annotation, Project, ProjectRegistry};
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

#[derive(Debug, Clone, Deserialize)]
pub struct UploadedScreenshot {
    pub id: String,
    pub short_code: String,
    pub share_url: String,
    pub raw_url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteScreenshotBundle {
    pub id: String,
    pub project_slug: String,
    pub project_name: String,
    pub base_url: String,
    pub raw_url: String,
    pub annotations: Vec<Annotation>,
}

pub fn fetch_screenshot_bundle(
    server_url: &str,
    code: &str,
) -> Result<RemoteScreenshotBundle, SyncError> {
    let url = format!(
        "{}/api/capx/screenshots/by-code/{}",
        server_url.trim_end_matches('/'),
        code
    );
    let resp = reqwest::blocking::get(url)?;
    if !resp.status().is_success() {
        return Err(SyncError::Server {
            status: resp.status().as_u16(),
            body: resp.text().unwrap_or_default(),
        });
    }
    Ok(resp.json()?)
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
        let http = reqwest::blocking::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new());
        Ok(Self {
            base_url,
            token,
            http,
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

    /// Uploads an encoded image to `myday.io.vn` via multipart POST (with optional base image, vector annotations, OCR text, and expiry) and returns its short URL.
    pub fn upload_screenshot(
        &self,
        record: &CaptureRecord,
        bytes: &[u8],
        mime_type: &str,
        base_bytes: Option<&[u8]>,
        annotations_json: Option<&str>,
        ocr_text: Option<&str>,
        expires_in_hours: Option<u32>,
    ) -> Result<UploadedScreenshot, SyncError> {
        let file_name = record
            .local_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("capture.webp")
            .to_string();

        let part = reqwest::blocking::multipart::Part::bytes(bytes.to_vec())
            .file_name(file_name.clone())
            .mime_str(mime_type)?;

        let mut form = reqwest::blocking::multipart::Form::new()
            .part("file", part)
            .text("project_slug", record.project_slug.clone())
            .text("project_name", record.project_name.clone())
            .text("width", record.width.to_string())
            .text("height", record.height.to_string());

        if let Some(base) = base_bytes {
            let base_part = reqwest::blocking::multipart::Part::bytes(base.to_vec())
                .file_name(format!("base_{file_name}"))
                .mime_str(mime_type)?;
            form = form.part("base_file", base_part);
        }
        if let Some(ann_json) = annotations_json {
            form = form.text("annotations_json", ann_json.to_string());
        }
        if let Some(ocr) = ocr_text {
            if !ocr.trim().is_empty() {
                form = form.text("ocr_text", ocr.to_string());
            }
        }
        if let Some(hours) = expires_in_hours {
            form = form.text("expires_in_hours", hours.to_string());
        }
        if let Some(remote_id) = &record.remote_project_id {
            form = form.text("remote_project_id", remote_id.clone());
        }
        if let Some(note) = &record.note {
            form = form.text("note", note.clone());
        }

        let upload_url = format!("{}/api/capx/screenshots/upload", self.base_url);
        let resp = self
            .http
            .post(upload_url)
            .bearer_auth(&self.token)
            .multipart(form)
            .send()?;

        if !resp.status().is_success() {
            return Err(SyncError::Server {
                status: resp.status().as_u16(),
                body: resp.text().unwrap_or_default(),
            });
        }
        Ok(resp.json()?)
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

    /// Updates an existing screenshot in-place on `myday.io.vn` keeping the same `/c/{code}` URL.
    pub fn update_by_code(
        &self,
        code: &str,
        bytes: &[u8],
        width: u32,
        height: u32,
        annotations_json: Option<&str>,
    ) -> Result<UploadedScreenshot, SyncError> {
        let part = reqwest::blocking::multipart::Part::bytes(bytes.to_vec())
            .file_name(format!("capx-{code}.webp"))
            .mime_str("image/webp")?;

        let mut form = reqwest::blocking::multipart::Form::new()
            .part("file", part)
            .text("width", width.to_string())
            .text("height", height.to_string());

        if let Some(ann_json) = annotations_json {
            form = form.text("annotations_json", ann_json.to_string());
        }

        let url = format!("{}/api/capx/screenshots/by-code/{}", self.base_url, code);
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .multipart(form)
            .send()?;
        if !resp.status().is_success() {
            return Err(SyncError::Server {
                status: resp.status().as_u16(),
                body: resp.text().unwrap_or_default(),
            });
        }
        Ok(resp.json()?)
    }

    pub fn list_drops(&self, limit: u32) -> Result<Vec<DropItem>, SyncError> {
        let url = format!("{}/api/capx/drops?limit={}", self.base_url, limit);
        let resp = self.http.get(url).bearer_auth(&self.token).send()?;
        if !resp.status().is_success() {
            return Err(SyncError::Server {
                status: resp.status().as_u16(),
                body: resp.text().unwrap_or_default(),
            });
        }
        let parsed: DropsListResponse = resp.json()?;
        Ok(parsed.drops)
    }

    pub fn create_text_drop(
        &self,
        device_name: &str,
        content_text: &str,
        burn_after_read: bool,
        expires_in_hours: Option<u32>,
    ) -> Result<DropItem, SyncError> {
        let url = format!("{}/api/capx/drops", self.base_url);
        let payload = serde_json::json!({
            "device_name": device_name,
            "content_text": content_text,
            "burn_after_read": burn_after_read,
            "expires_in_hours": expires_in_hours,
        });
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&payload)
            .send()?;
        if !resp.status().is_success() {
            return Err(SyncError::Server {
                status: resp.status().as_u16(),
                body: resp.text().unwrap_or_default(),
            });
        }
        Ok(resp.json()?)
    }

    pub fn create_file_drop(
        &self,
        device_name: &str,
        file_name: &str,
        mime_type: &str,
        bytes: &[u8],
        burn_after_read: bool,
        expires_in_hours: Option<u32>,
    ) -> Result<DropItem, SyncError> {
        let part = reqwest::blocking::multipart::Part::bytes(bytes.to_vec())
            .file_name(file_name.to_string())
            .mime_str(mime_type)?;
        let mut form = reqwest::blocking::multipart::Form::new()
            .part("file", part)
            .text("device_name", device_name.to_string())
            .text("burn_after_read", burn_after_read.to_string());
        if let Some(hours) = expires_in_hours {
            form = form.text("expires_in_hours", hours.to_string());
        }
        let url = format!("{}/api/capx/drops", self.base_url);
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .multipart(form)
            .send()?;
        if !resp.status().is_success() {
            return Err(SyncError::Server {
                status: resp.status().as_u16(),
                body: resp.text().unwrap_or_default(),
            });
        }
        Ok(resp.json()?)
    }

    pub fn download_drop_file(&self, id: &str, consume: bool) -> Result<Vec<u8>, SyncError> {
        let url = format!(
            "{}/api/capx/drops/{}/file{}",
            self.base_url,
            id,
            if consume { "?consume=1" } else { "" }
        );
        let resp = self.http.get(url).bearer_auth(&self.token).send()?;
        if !resp.status().is_success() {
            return Err(SyncError::Server {
                status: resp.status().as_u16(),
                body: resp.text().unwrap_or_default(),
            });
        }
        Ok(resp.bytes()?.to_vec())
    }

    pub fn delete_drop(&self, id: &str) -> Result<(), SyncError> {
        let url = format!("{}/api/capx/drops/{}", self.base_url, id);
        let resp = self.http.delete(url).bearer_auth(&self.token).send()?;
        if !resp.status().is_success() {
            return Err(SyncError::Server {
                status: resp.status().as_u16(),
                body: resp.text().unwrap_or_default(),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropItem {
    pub id: String,
    pub device_name: String,
    pub kind: String,
    pub title: Option<String>,
    pub content_text: Option<String>,
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
    pub size_bytes: u64,
    pub burn_after_read: bool,
    pub created_at: String,
    pub file_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DropsListResponse {
    drops: Vec<DropItem>,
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
