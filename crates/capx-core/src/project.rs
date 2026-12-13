use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Represents either a local-only project or one optionally linked to `personal-timesheet`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub slug: String,
    pub name: String,
    /// Present only when linked to `public.projects` on personal-timesheet.
    pub remote_project_id: Option<String>,
    pub color_hex: String,
    pub auto_upload: bool,
}

impl Project {
    pub fn local(name: impl Into<String>) -> Self {
        let name = name.into();
        let slug = slugify(&name);
        Self {
            slug: if slug.is_empty() {
                "inbox".to_string()
            } else {
                slug
            },
            name,
            remote_project_id: None,
            color_hex: "#3B82F6".to_string(),
            auto_upload: false,
        }
    }

    pub fn linked(name: impl Into<String>, remote_id: impl Into<String>) -> Self {
        let mut p = Self::local(name);
        p.remote_project_id = Some(remote_id.into());
        p
    }
}

/// Converts any project name into a filesystem- and URL-safe slug.
pub fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_dash = false;
    for ch in input.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Manages hybrid projects (local + remote-linked) and resolves per-project save paths.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRegistry {
    pub projects: Vec<Project>,
    pub active_slug: String,
}

impl Default for ProjectRegistry {
    fn default() -> Self {
        Self {
            projects: vec![Project::local("Inbox")],
            active_slug: "inbox".to_string(),
        }
    }
}

impl ProjectRegistry {
    pub fn active(&self) -> &Project {
        self.projects
            .iter()
            .find(|p| p.slug == self.active_slug)
            .unwrap_or(&self.projects[0])
    }

    pub fn set_active(&mut self, slug: &str) -> bool {
        if self.projects.iter().any(|p| p.slug == slug) {
            self.active_slug = slug.to_string();
            true
        } else {
            false
        }
    }

    pub fn add_or_select_local(&mut self, name: &str) -> &Project {
        let slug = slugify(name);
        let target_slug = if slug.is_empty() {
            "inbox".to_string()
        } else {
            slug
        };
        if !self.projects.iter().any(|p| p.slug == target_slug) {
            self.projects.push(Project::local(name));
        }
        self.active_slug = target_slug;
        self.active()
    }

    /// Merges remote projects from `personal-timesheet` without overwriting local-only projects.
    pub fn merge_remote(&mut self, remote: Vec<Project>) {
        for r in remote {
            if let Some(existing) = self.projects.iter_mut().find(|p| p.slug == r.slug) {
                existing.remote_project_id = r.remote_project_id;
                existing.name = r.name;
            } else {
                self.projects.push(r);
            }
        }
    }

    /// Computes `<save_root>/<project_slug>/YYYY-MM/capx_YYYY-MM-DD_HH-mm-ss.<ext>`.
    pub fn build_save_path(
        &self,
        save_root: &Path,
        timestamp: DateTime<Utc>,
        ext: &str,
    ) -> PathBuf {
        let project = self.active();
        let month_dir = timestamp.format("%Y-%m").to_string();
        let file_name = format!(
            "capx_{}.{}",
            timestamp.format("%Y-%m-%d_%H-%M-%S"),
            ext.trim_start_matches('.')
        );
        save_root
            .join(&project.slug)
            .join(month_dir)
            .join(file_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn slugify_handles_spaces_and_symbols() {
        assert_eq!(slugify("  CapX Design & UI! "), "capx-design-ui");
        assert_eq!(slugify("Client_A / 2026"), "client-a-2026");
    }

    #[test]
    fn hybrid_registry_preserves_local_projects_on_remote_merge() {
        let mut reg = ProjectRegistry::default();
        reg.add_or_select_local("My Side Project");
        reg.merge_remote(vec![Project::linked("Timesheet Core", "uuid-123")]);

        assert!(reg.projects.iter().any(|p| p.slug == "my-side-project" && p.remote_project_id.is_none()));
        assert!(reg.projects.iter().any(|p| p.slug == "timesheet-core" && p.remote_project_id.as_deref() == Some("uuid-123")));
    }

    #[test]
    fn build_save_path_organizes_by_project_and_month() {
        let mut reg = ProjectRegistry::default();
        reg.add_or_select_local("Client Alpha");
        let ts = Utc.with_ymd_and_hms(2026, 12, 13, 20, 30, 0).unwrap();
        let path = reg.build_save_path(Path::new("/captures"), ts, "png");
        assert_eq!(
            path,
            PathBuf::from("/captures")
                .join("client-alpha")
                .join("2026-12")
                .join("capx_2026-12-13_20-30-00.png")
        );
    }
}
