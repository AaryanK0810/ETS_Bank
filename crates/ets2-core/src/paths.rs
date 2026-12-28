use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Represents a discovered ETS2 player profile folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileInfo {
    /// Raw folder name (typically uppercase hex-encoded UTF-8 name).
    pub folder_name: String,
    /// Human-readable decoded profile name.
    pub display_name: String,
    /// Full path to the profile directory.
    pub path: PathBuf,
    /// True if located under `steam_profiles` (Steam Cloud enabled — warn user).
    pub is_steam_cloud: bool,
    /// Most recent modification time of any save in this profile.
    pub last_modified: Option<SystemTime>,
}

/// Represents a discovered save slot inside a profile (e.g. `quicksave`, `autosave`, `1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveSlotInfo {
    pub slot_name: String,
    pub game_sii_path: PathBuf,
    pub modified: Option<SystemTime>,
}

/// Returns the default Euro Truck Simulator 2 user data directory for the current OS.
/// - macOS:   `~/Library/Application Support/Euro Truck Simulator 2`
/// - Windows: `%USERPROFILE%\Documents\Euro Truck Simulator 2`
/// - Linux:   `~/.local/share/Euro Truck Simulator 2`
pub fn default_ets2_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = directories::BaseDirs::new()?.home_dir().to_path_buf();
        Some(
            home.join("Library")
                .join("Application Support")
                .join("Euro Truck Simulator 2"),
        )
    }

    #[cfg(target_os = "windows")]
    {
        let user_dirs = directories::UserDirs::new()?;
        let docs = user_dirs.document_dir()?;
        Some(docs.join("Euro Truck Simulator 2"))
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let base = directories::BaseDirs::new()?;
        Some(base.data_local_dir().join("Euro Truck Simulator 2"))
    }
}

/// Decodes an ETS2 hex-encoded profile folder name (e.g. `41617279616E` -> `Aaryan`).
/// Falls back to returning the raw string if it is not valid hex or UTF-8.
pub fn decode_ets2_hex_name(folder_name: &str) -> String {
    if folder_name.is_empty() || folder_name.len() % 2 != 0 {
        return folder_name.to_string();
    }
    let mut bytes = Vec::with_capacity(folder_name.len() / 2);
    let raw = folder_name.as_bytes();
    for chunk in raw.chunks_exact(2) {
        let hi = match hex_val(chunk[0]) {
            Some(v) => v,
            None => return folder_name.to_string(),
        };
        let lo = match hex_val(chunk[1]) {
            Some(v) => v,
            None => return folder_name.to_string(),
        };
        bytes.push((hi << 4) | lo);
    }
    match String::from_utf8(bytes) {
        Ok(decoded) if !decoded.trim().is_empty() => decoded,
        _ => folder_name.to_string(),
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Lists all ETS2 profiles found in `profiles/` (local, preferred) and `steam_profiles/` (cloud).
pub fn list_profiles(ets2_dir: &Path) -> Vec<ProfileInfo> {
    let mut results = Vec::new();
    scan_profile_root(&ets2_dir.join("profiles"), false, &mut results);
    scan_profile_root(&ets2_dir.join("steam_profiles"), true, &mut results);

    // Sort local profiles first, then most recently modified.
    results.sort_by(|a, b| {
        a.is_steam_cloud
            .cmp(&b.is_steam_cloud)
            .then_with(|| b.last_modified.cmp(&a.last_modified))
            .then_with(|| a.display_name.cmp(&b.display_name))
    });

    results
}

fn scan_profile_root(root: &Path, is_steam_cloud: bool, out: &mut Vec<ProfileInfo>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(folder_name) = path.file_name().and_then(|n| n.to_str()).map(String::from) else {
            continue;
        };
        if folder_name.starts_with('.') {
            continue;
        }
        let display_name = decode_ets2_hex_name(&folder_name);
        let slots = list_save_slots(&path);
        let last_modified = slots
            .iter()
            .filter_map(|s| s.modified)
            .max()
            .or_else(|| fs::metadata(&path).ok().and_then(|m| m.modified().ok()));

        out.push(ProfileInfo {
            folder_name,
            display_name,
            path,
            is_steam_cloud,
            last_modified,
        });
    }
}

/// Lists save slots inside a profile directory (`<profile>/save/<slot>/game.sii`).
/// Places `quicksave` first if present, then sorts remaining slots by modification time descending.
pub fn list_save_slots(profile_dir: &Path) -> Vec<SaveSlotInfo> {
    let save_root = profile_dir.join("save");
    let Ok(entries) = fs::read_dir(&save_root) else {
        return Vec::new();
    };

    let mut slots = Vec::new();
    for entry in entries.flatten() {
        let slot_dir = entry.path();
        if !slot_dir.is_dir() {
            continue;
        }
        let game_sii_path = slot_dir.join("game.sii");
        if !game_sii_path.is_file() {
            continue;
        }
        let Some(slot_name) = slot_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(String::from)
        else {
            continue;
        };
        let modified = fs::metadata(&game_sii_path)
            .ok()
            .and_then(|m| m.modified().ok());
        slots.push(SaveSlotInfo {
            slot_name,
            game_sii_path,
            modified,
        });
    }

    slots.sort_by(|a, b| {
        let a_quick = a.slot_name == "quicksave";
        let b_quick = b.slot_name == "quicksave";
        b_quick
            .cmp(&a_quick)
            .then_with(|| b.modified.cmp(&a.modified))
            .then_with(|| a.slot_name.cmp(&b.slot_name))
    });

    slots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_decode_ets2_hex_name() {
        assert_eq!(decode_ets2_hex_name("41617279616E"), "Aaryan");
        assert_eq!(decode_ets2_hex_name("547275636B6572"), "Trucker");
        assert_eq!(decode_ets2_hex_name("not_hex"), "not_hex");
    }
}
