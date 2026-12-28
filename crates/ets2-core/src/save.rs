use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Detected encoding format of an ETS2 `game.sii` save file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveFormat {
    /// Plain-text `SiiNunit` format (`g_save_format "2"`). Ready for direct reading & editing.
    PlainText,
    /// AES-256 encrypted (`ScsC`).
    EncryptedScsC,
    /// Binary-encoded (`BSII`).
    BinaryBsii,
    /// XOR-obfuscated (`3nK`).
    Obfuscated3nK,
    /// Unrecognized header.
    Unknown,
}

#[derive(Debug, Error)]
pub enum SaveError {
    #[error("I/O error accessing save file: {0}")]
    Io(#[from] io::Error),

    #[error("Save file is in {0:?} format (not plain text). Click 'Configure ETS2', restart ETS2, and press Quick Save.")]
    NotPlainText(SaveFormat),

    #[error("Could not find a `bank : ...` block with `money_account:` inside game.sii")]
    MoneyAccountNotFound,

    #[error("Invalid integer value for money_account: `{0}`")]
    InvalidMoneyValue(String),

    #[error("Insufficient funds: balance is {balance}, attempted to deduct {deduct}")]
    InsufficientFunds { balance: i64, deduct: i64 },

    #[error("Balance arithmetic overflow")]
    Overflow,
}

/// Inspects the magic bytes of `game.sii` to determine whether it is plain text or binary/encrypted.
pub fn detect_save_format(path: &Path) -> Result<SaveFormat, SaveError> {
    let mut file = File::open(path)?;
    let mut header = [0u8; 32];
    let n = file.read(&mut header)?;
    let slice = &header[..n];

    if slice.starts_with(b"ScsC") {
        return Ok(SaveFormat::EncryptedScsC);
    }
    if slice.starts_with(b"BSII") {
        return Ok(SaveFormat::BinaryBsii);
    }
    if slice.starts_with(b"3nK") {
        return Ok(SaveFormat::Obfuscated3nK);
    }

    // Strip optional UTF-8 BOM and leading whitespace for plain-text check.
    let trimmed = slice.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(slice);
    let trimmed_str = String::from_utf8_lossy(trimmed);
    if trimmed_str.trim_start().starts_with("SiiNunit") {
        return Ok(SaveFormat::PlainText);
    }

    Ok(SaveFormat::Unknown)
}

/// Reads the current `money_account` integer inside the `bank : ...` block of a plain-text `game.sii`.
pub fn read_money_from_file(path: &Path) -> Result<i64, SaveError> {
    let fmt = detect_save_format(path)?;
    if fmt != SaveFormat::PlainText {
        return Err(SaveError::NotPlainText(fmt));
    }

    let content = fs::read_to_string(path)?;
    let (value, _, _) = locate_money_span(&content)?;
    Ok(value)
}

/// Writes an exact `new_balance` to `money_account` inside `game.sii` safely:
/// 1. Verifies file is plain-text `SiiNunit` and contains a valid `bank` block.
/// 2. Copies current `game.sii` to `game.sii.ets2bank.bak`.
/// 3. Replaces ONLY the numeric bytes of `money_account`, preserving every other byte & line ending.
/// 4. Writes to a temp file, syncs to disk, and atomically renames over `game.sii`.
pub fn write_money_to_file(path: &Path, new_balance: i64) -> Result<(i64, PathBuf), SaveError> {
    let fmt = detect_save_format(path)?;
    if fmt != SaveFormat::PlainText {
        return Err(SaveError::NotPlainText(fmt));
    }

    let content = fs::read_to_string(path)?;
    let (old_balance, start, end) = locate_money_span(&content)?;

    let mut updated = String::with_capacity(content.len() + 16);
    updated.push_str(&content[..start]);
    updated.push_str(&new_balance.to_string());
    updated.push_str(&content[end..]);

    let backup_path = backup_path_for(path);
    fs::copy(path, &backup_path)?;

    let tmp_path = temp_path_for(path);
    {
        let mut tmp_file = File::create(&tmp_path)?;
        tmp_file.write_all(updated.as_bytes())?;
        tmp_file.sync_all()?;
    }

    // On Windows, `fs::rename` can fail if target exists; remove-then-rename fallback handles it.
    if let Err(rename_err) = fs::rename(&tmp_path, path) {
        #[cfg(target_os = "windows")]
        {
            fs::remove_file(path)?;
            fs::rename(&tmp_path, path)?;
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = fs::remove_file(&tmp_path);
            return Err(SaveError::Io(rename_err));
        }
    }

    Ok((old_balance, backup_path))
}

/// Adds (`delta > 0`) or subtracts (`delta < 0`) money from `game.sii`.
/// When `allow_negative` is false, refuses to deduct more than the current balance.
pub fn adjust_money_in_file(
    path: &Path,
    delta: i64,
    allow_negative: bool,
) -> Result<(i64, i64, PathBuf), SaveError> {
    let current = read_money_from_file(path)?;
    let next = current.checked_add(delta).ok_or(SaveError::Overflow)?;
    if !allow_negative && delta < 0 && next < 0 {
        return Err(SaveError::InsufficientFunds {
            balance: current,
            deduct: -delta,
        });
    }
    let (old, backup) = write_money_to_file(path, next)?;
    Ok((old, next, backup))
}

/// Restores `game.sii` from its `.ets2bank.bak` backup if present.
pub fn restore_backup(path: &Path) -> Result<(), SaveError> {
    let backup = backup_path_for(path);
    fs::copy(&backup, path)?;
    Ok(())
}

pub fn backup_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".ets2bank.bak");
    PathBuf::from(os)
}

fn temp_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".ets2bank.tmp");
    PathBuf::from(os)
}

/// Locates the numeric byte range `[start..end)` of `money_account: <int>` inside the `bank :` block.
fn locate_money_span(content: &str) -> Result<(i64, usize, usize), SaveError> {
    let mut in_bank_block = false;
    let mut offset = 0usize;

    for raw_line in content.split_inclusive('\n') {
        let line_len = raw_line.len();
        let line_no_eol = raw_line.trim_end_matches(['\r', '\n']);
        let trimmed = line_no_eol.trim();

        if !in_bank_block {
            if is_bank_block_header(trimmed) {
                in_bank_block = true;
            }
        } else {
            if trimmed == "}" {
                in_bank_block = false;
            } else if let Some(key_pos) = line_no_eol.find("money_account:") {
                let after_colon_in_line = key_pos + "money_account:".len();
                let rest = &line_no_eol[after_colon_in_line..];
                let ws_len = rest.len() - rest.trim_start().len();
                let val_start_in_line = after_colon_in_line + ws_len;
                let val_str_full = rest.trim_start();
                let val_token = val_str_full
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim();

                let parsed: i64 = val_token
                    .parse()
                    .map_err(|_| SaveError::InvalidMoneyValue(val_token.to_string()))?;

                let abs_start = offset + val_start_in_line;
                let abs_end = abs_start + val_token.len();
                return Ok((parsed, abs_start, abs_end));
            }
        }

        offset += line_len;
    }

    Err(SaveError::MoneyAccountNotFound)
}

fn is_bank_block_header(trimmed: &str) -> bool {
    if !trimmed.starts_with("bank") {
        return false;
    }
    let rest = trimmed["bank".len()..].trim_start();
    rest.starts_with(':') && trimmed.ends_with('{')
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_SAVE: &str = concat!(
        "SiiNunit\r\n",
        "{\r\n",
        "economy : _nameless.1a2b.3c4d {\r\n",
        " bank: _nameless.0d2a.b668\r\n",
        " player: _nameless.9999.0001\r\n",
        "}\r\n",
        "\r\n",
        "bank : _nameless.0d2a.b668 {\r\n",
        " money_account: 250000\r\n",
        " app_enabled: false\r\n",
        "}\r\n",
        "}\r\n",
    );

    #[test]
    fn test_read_and_adjust_money_preserves_crlf_and_content() {
        let dir = std::env::temp_dir().join(format!("ets2_save_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let save_path = dir.join("game.sii");
        fs::write(&save_path, SAMPLE_SAVE).unwrap();

        assert_eq!(detect_save_format(&save_path).unwrap(), SaveFormat::PlainText);
        assert_eq!(read_money_from_file(&save_path).unwrap(), 250_000);

        let (old, new_bal, backup) = adjust_money_in_file(&save_path, -50_000, false).unwrap();
        assert_eq!(old, 250_000);
        assert_eq!(new_bal, 200_000);
        assert!(backup.exists());

        let updated = fs::read_to_string(&save_path).unwrap();
        assert!(updated.contains(" money_account: 200000\r\n"));
        assert_eq!(read_money_from_file(&save_path).unwrap(), 200_000);

        // Insufficient funds should fail without modifying save
        let err = adjust_money_in_file(&save_path, -500_000, false).unwrap_err();
        assert!(matches!(err, SaveError::InsufficientFunds { .. }));
        assert_eq!(read_money_from_file(&save_path).unwrap(), 200_000);

        // Restore backup returns original balance
        restore_backup(&save_path).unwrap();
        assert_eq!(read_money_from_file(&save_path).unwrap(), 250_000);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_detects_encrypted_save() {
        let dir = std::env::temp_dir().join(format!("ets2_enc_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let save_path = dir.join("game.sii");
        fs::write(&save_path, b"ScsC\x00\x01\x02\x03encrypteddata").unwrap();

        let err = read_money_from_file(&save_path).unwrap_err();
        assert!(matches!(err, SaveError::NotPlainText(SaveFormat::EncryptedScsC)));

        let _ = fs::remove_dir_all(&dir);
    }
}
