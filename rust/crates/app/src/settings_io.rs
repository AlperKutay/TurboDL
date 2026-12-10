//! `settings.json`: read as plain JSON and normalized (so an older or newer file is never thrown
//! away), written back as the whole normalized `Settings`.

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use turbodl_core::settings::{Settings, normalize_settings};
use turbodl_core::store::JsonStore;

/// The settings the manager, the download tasks and the bridge read.
pub type SharedSettings = Arc<Mutex<Settings>>;

pub struct SettingsFile {
    store: JsonStore<Value>,
    defaults: Settings,
}

impl SettingsFile {
    pub fn new(data_dir: &Path, defaults: Settings, debounce: Duration) -> Self {
        Self {
            store: JsonStore::new(data_dir.join("settings.json"), debounce),
            defaults,
        }
    }

    pub fn defaults(&self) -> &Settings {
        &self.defaults
    }

    /// The saved settings, normalized; the defaults when there is no file.
    pub fn load(&self) -> Settings {
        normalize_settings(&self.store.load(|| Value::Null), &self.defaults)
    }

    /// Writes `settings` after the debounce. Must run inside a tokio runtime.
    pub fn save(&self, settings: &Settings) {
        // a plain struct of strings, numbers and booleans always serializes
        if let Ok(value) = serde_json::to_value(settings) {
            self.store.save(value);
        }
    }

    /// Writes a pending save now.
    pub fn flush(&self) -> io::Result<()> {
        self.store.flush()
    }
}
