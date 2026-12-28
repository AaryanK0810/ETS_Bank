use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub server_url: String,
    pub room_code: String,
    pub player_name: String,
    pub custom_ets2_dir: Option<String>,
    pub selected_profile_folder: Option<String>,
    pub selected_save_slot: String,
    pub auto_claim_on_quicksave: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            server_url: "ws://127.0.0.1:8787/ws".to_string(),
            room_code: "CONVOY1".to_string(),
            player_name: String::new(),
            custom_ets2_dir: None,
            selected_profile_folder: None,
            selected_save_slot: "quicksave".to_string(),
            auto_claim_on_quicksave: false,
        }
    }
}

impl AppSettings {
    pub fn load() -> Self {
        let Some(path) = settings_path() else {
            return Self::default();
        };
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = settings_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }
}

fn settings_path() -> Option<PathBuf> {
    let dirs = ProjectDirs::from("com", "ets2bank", "ETS2Bank")?;
    Some(dirs.config_dir().join("settings.json"))
}
