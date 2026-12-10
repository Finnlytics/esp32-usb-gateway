// App settings, kept as JSON in the platform's app config folder.
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Forwarding {
    pub enabled: bool,
    pub url: String,
    pub api_key: String,
    pub interval_s: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Settings {
    pub last_port: Option<String>,
    pub forwarding: Forwarding,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl Settings {
    pub fn load(app: &AppHandle) -> Self {
        let path = app.path().app_config_dir().ok().map(|d| d.join("settings.json"));
        let mut s: Settings = path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        if s.forwarding.interval_s == 0 {
            s.forwarding.interval_s = 10;
        }
        s.path = path;
        s
    }

    pub fn save(&self) {
        let Some(path) = &self.path else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }
}
