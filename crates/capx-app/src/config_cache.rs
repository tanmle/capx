//! The settings file, re-read only when it changes on disk.
//!
//! Other processes (the settings window) and the overlay write it, so its
//! modification time is the change signal.

use std::path::PathBuf;
use std::time::SystemTime;

use capx_sync::AppConfig;

pub struct ConfigCache {
    path: PathBuf,
    stamp: Option<SystemTime>,
    config: AppConfig,
}

impl ConfigCache {
    pub fn new() -> Self {
        let path = AppConfig::default_config_path();
        Self {
            stamp: modified(&path),
            config: AppConfig::load_or_default(&path),
            path,
        }
    }

    pub fn get(&mut self) -> &AppConfig {
        let stamp = modified(&self.path);
        if stamp != self.stamp {
            self.stamp = stamp;
            self.config = AppConfig::load_or_default(&self.path);
        }
        &self.config
    }
}

fn modified(path: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}
