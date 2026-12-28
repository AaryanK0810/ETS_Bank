use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Status of the two ETS2 `config.cfg` variables needed for seamless save-sync in Convoy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigStatus {
    pub config_path: PathBuf,
    pub exists: bool,
    pub save_format_plain_text: bool,
    pub convoy_allow_load: bool,
}

impl ConfigStatus {
    pub fn is_ready(&self) -> bool {
        self.exists && self.save_format_plain_text && self.convoy_allow_load
    }
}

/// Result of patching `config.cfg`.
#[derive(Debug, Clone)]
pub struct ConfigPatchReport {
    pub config_path: PathBuf,
    pub backup_path: PathBuf,
    pub changed: bool,
}

/// Reads `<ets2_dir>/config.cfg` and reports whether `g_save_format "2"` and
/// `g_convoy_allow_load "1"` are enabled.
pub fn inspect_ets2_config(ets2_dir: &Path) -> ConfigStatus {
    let config_path = ets2_dir.join("config.cfg");
    let Ok(contents) = fs::read_to_string(&config_path) else {
        return ConfigStatus {
            config_path,
            exists: false,
            save_format_plain_text: false,
            convoy_allow_load: false,
        };
    };

    let mut save_format_plain_text = false;
    let mut convoy_allow_load = false;

    for line in contents.lines() {
        let trimmed = line.trim();
        if let Some(val) = extract_uset_value(trimmed, "g_save_format") {
            save_format_plain_text = val == "2";
        } else if let Some(val) = extract_uset_value(trimmed, "g_convoy_allow_load") {
            convoy_allow_load = val == "1";
        }
    }

    ConfigStatus {
        config_path,
        exists: true,
        save_format_plain_text,
        convoy_allow_load,
    }
}

/// Ensures `uset g_save_format "2"` and `uset g_convoy_allow_load "1"` are set in
/// `<ets2_dir>/config.cfg`. Always creates a `.ets2bank.bak` backup before writing.
pub fn configure_ets2_config(ets2_dir: &Path) -> io::Result<ConfigPatchReport> {
    let config_path = ets2_dir.join("config.cfg");
    let backup_path = ets2_dir.join("config.cfg.ets2bank.bak");

    let original = fs::read_to_string(&config_path)?;
    let line_ending = if original.contains("\r\n") { "\r\n" } else { "\n" };

    let mut found_save_format = false;
    let mut found_convoy_load = false;
    let mut changed = false;
    let mut new_lines: Vec<String> = Vec::new();

    for raw_line in original.lines() {
        let trimmed = raw_line.trim();
        if let Some(val) = extract_uset_value(trimmed, "g_save_format") {
            found_save_format = true;
            if val != "2" {
                new_lines.push("uset g_save_format \"2\"".to_string());
                changed = true;
            } else {
                new_lines.push(raw_line.to_string());
            }
        } else if let Some(val) = extract_uset_value(trimmed, "g_convoy_allow_load") {
            found_convoy_load = true;
            if val != "1" {
                new_lines.push("uset g_convoy_allow_load \"1\"".to_string());
                changed = true;
            } else {
                new_lines.push(raw_line.to_string());
            }
        } else {
            new_lines.push(raw_line.to_string());
        }
    }

    if !found_save_format {
        new_lines.push("uset g_save_format \"2\"".to_string());
        changed = true;
    }
    if !found_convoy_load {
        new_lines.push("uset g_convoy_allow_load \"1\"".to_string());
        changed = true;
    }

    if changed {
        fs::copy(&config_path, &backup_path)?;
        let mut output = new_lines.join(line_ending);
        output.push_str(line_ending);
        let tmp_path = ets2_dir.join("config.cfg.ets2bank.tmp");
        fs::write(&tmp_path, output)?;
        fs::rename(&tmp_path, &config_path)?;
    }

    Ok(ConfigPatchReport {
        config_path,
        backup_path,
        changed,
    })
}

fn extract_uset_value<'a>(trimmed_line: &'a str, key: &str) -> Option<&'a str> {
    let rest = trimmed_line.strip_prefix("uset ")?.trim_start();
    let rest = rest.strip_prefix(key)?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    let val = rest.strip_prefix('"')?.strip_suffix('"')?;
    Some(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_uset_value() {
        assert_eq!(
            extract_uset_value("uset g_save_format \"0\"", "g_save_format"),
            Some("0")
        );
        assert_eq!(
            extract_uset_value("uset g_save_format \"2\"", "g_save_format"),
            Some("2")
        );
        assert_eq!(
            extract_uset_value("uset g_save_format_other \"2\"", "g_save_format"),
            None
        );
    }

    #[test]
    fn test_configure_and_inspect() {
        let tmp = std::env::temp_dir().join(format!("ets2_cfg_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        fs::write(
            tmp.join("config.cfg"),
            "uset g_developer \"0\"\nuset g_save_format \"0\"\n",
        )
        .unwrap();

        let before = inspect_ets2_config(&tmp);
        assert!(before.exists);
        assert!(!before.save_format_plain_text);
        assert!(!before.convoy_allow_load);

        let report = configure_ets2_config(&tmp).unwrap();
        assert!(report.changed);
        assert!(report.backup_path.exists());

        let after = inspect_ets2_config(&tmp);
        assert!(after.is_ready());

        let _ = fs::remove_dir_all(&tmp);
    }
}
