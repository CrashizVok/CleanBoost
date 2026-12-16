// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WRITE, RegType};
use winreg::RegKey;

use crate::util::{app_data_dir, parse_exe_from_command};

#[derive(Clone, Debug)]
pub struct RegIssue {
    pub kind: String, // "uninstall" | "run"
    pub hive: String, // "hklm" | "hkcu"
    pub key_path: String,
    pub value_name: String,
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BackupValue {
    name: String,
    kind: String, // "sz" | "dword"
    text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BackupEntry {
    action: String, // "delete_key" | "delete_value"
    hive: String,
    key_path: String,
    name: String,
    values: Vec<BackupValue>,
}

const UNINSTALL_KEYS: [(&str, &str); 3] = [
    ("hklm", r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
    (
        "hklm",
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    ("hkcu", r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
];

const RUN_KEYS: [(&str, &str); 3] = [
    ("hkcu", r"Software\Microsoft\Windows\CurrentVersion\Run"),
    ("hklm", r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run"),
    (
        "hklm",
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run",
    ),
];

fn backup_path() -> PathBuf {
    app_data_dir().join("registry_backup.json")
}

pub fn has_backup() -> bool {
    backup_path().exists()
}

fn load_backup() -> Vec<BackupEntry> {
    fs::read(backup_path())
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

fn save_backup(entries: &[BackupEntry]) -> Result<(), String> {
    if let Some(parent) = backup_path().parent() {
        fs::create_dir_all(parent).map_err(|err| format!("Could not create settings folder: {err}"))?;
    }
    let data = serde_json::to_vec_pretty(entries).map_err(|err| err.to_string())?;
    fs::write(backup_path(), data).map_err(|err| format!("Could not save the registry backup: {err}"))
}

fn root_for(hive: &str) -> RegKey {
    if hive == "hkcu" {
        RegKey::predef(HKEY_CURRENT_USER)
    } else {
        RegKey::predef(HKEY_LOCAL_MACHINE)
    }
}

fn command_exe(command: &str) -> Option<PathBuf> {
    let lower = command.to_ascii_lowercase();
    if lower.contains("msiexec") || lower.contains("rundll32") || lower.contains('%') {
        return None;
    }
    let candidate = parse_exe_from_command(command)?;
    if !candidate
        .to_string_lossy()
        .to_ascii_lowercase()
        .ends_with(".exe")
    {
        return None;
    }
    Some(candidate)
}

/// Returns uninstall entries / startup values whose executable is gone.
pub fn scan() -> Vec<RegIssue> {
    let mut issues: Vec<RegIssue> = Vec::new();

    for (hive, path) in UNINSTALL_KEYS {
        let Ok(key) = root_for(hive).open_subkey_with_flags(path, KEY_READ) else {
            continue;
        };
        for sub_name in key.enum_keys().flatten() {
            let Ok(sub) = key.open_subkey_with_flags(&sub_name, KEY_READ) else {
                continue;
            };
            let display: String = sub.get_value("DisplayName").unwrap_or_default();
            if display.trim().is_empty() {
                continue;
            }
            if sub.get_value::<u32, _>("SystemComponent").unwrap_or(0) == 1 {
                continue;
            }
            let uninstall: String = sub.get_value("UninstallString").unwrap_or_default();
            let Some(exe) = command_exe(&uninstall) else {
                continue;
            };
            if exe.exists() {
                continue;
            }
            issues.push(RegIssue {
                kind: "uninstall".to_string(),
                hive: hive.to_string(),
                key_path: format!(r"{path}\{sub_name}"),
                value_name: sub_name.clone(),
                title: display.trim().to_string(),
                detail: format!("Uninstaller file is missing: {}", exe.display()),
            });
        }
    }

    for (hive, path) in RUN_KEYS {
        let Ok(key) = root_for(hive).open_subkey_with_flags(path, KEY_READ) else {
            continue;
        };
        for (value_name, _) in key.enum_values().flatten() {
            let Ok(command) = key.get_value::<String, _>(&value_name) else {
                continue;
            };
            let Some(exe) = command_exe(&command) else {
                continue;
            };
            if exe.exists() {
                continue;
            }
            issues.push(RegIssue {
                kind: "run".to_string(),
                hive: hive.to_string(),
                key_path: path.to_string(),
                value_name: value_name.clone(),
                title: value_name,
                detail: format!("Command points to a missing file: {}", exe.display()),
            });
        }
    }

    issues
}

fn decode_sz(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|unit| *unit != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// Backs up and removes one issue. Returns the new issue list without the fixed item.
pub fn fix(issue: &RegIssue) -> Result<(), String> {
    let mut backup = load_backup();
    let root = root_for(&issue.hive);

    if issue.kind == "uninstall" {
        let sub = root
            .open_subkey_with_flags(&issue.key_path, KEY_READ)
            .map_err(|err| format!("Cannot read registry key: {err}"))?;
        let mut values = Vec::new();
        for (name, _) in sub.enum_values().flatten() {
            let Ok(raw) = sub.get_raw_value(&name) else {
                continue;
            };
            match raw.vtype {
                RegType::REG_SZ | RegType::REG_EXPAND_SZ => values.push(BackupValue {
                    name,
                    kind: "sz".to_string(),
                    text: decode_sz(&raw.bytes),
                }),
                RegType::REG_DWORD if raw.bytes.len() >= 4 => values.push(BackupValue {
                    name,
                    kind: "dword".to_string(),
                    text: u32::from_le_bytes([raw.bytes[0], raw.bytes[1], raw.bytes[2], raw.bytes[3]])
                        .to_string(),
                }),
                _ => {}
            }
        }
        backup.push(BackupEntry {
            action: "delete_key".to_string(),
            hive: issue.hive.clone(),
            key_path: issue.key_path.clone(),
            name: issue.value_name.clone(),
            values,
        });
        save_backup(&backup)?;

        let (parent_path, _) = issue
            .key_path
            .rsplit_once('\\')
            .ok_or_else(|| "Invalid registry path.".to_string())?;
        let parent = root
            .open_subkey_with_flags(parent_path, KEY_WRITE)
            .map_err(|err| format!("Cannot open registry key: {err}"))?;
        parent
            .delete_subkey_all(&issue.value_name)
            .map_err(|err| format!("Cannot remove registry entry: {err}"))?;
        Ok(())
    } else {
        let key = root
            .open_subkey_with_flags(&issue.key_path, KEY_READ | KEY_SET_VALUE)
            .map_err(|err| format!("Cannot open registry key: {err}"))?;
        let command: String = key
            .get_value(&issue.value_name)
            .map_err(|err| format!("Cannot read startup value: {err}"))?;
        backup.push(BackupEntry {
            action: "delete_value".to_string(),
            hive: issue.hive.clone(),
            key_path: issue.key_path.clone(),
            name: issue.value_name.clone(),
            values: vec![BackupValue {
                name: issue.value_name.clone(),
                kind: "sz".to_string(),
                text: command,
            }],
        });
        save_backup(&backup)?;
        key.delete_value(&issue.value_name)
            .map_err(|err| format!("Cannot remove startup value: {err}"))?;
        Ok(())
    }
}

/// Restores everything removed by the registry cleaner. Returns the number of entries restored.
pub fn restore_backup() -> Result<usize, String> {
    let backup = load_backup();
    if backup.is_empty() {
        return Err("No registry backup to restore.".to_string());
    }
    let mut restored = 0usize;
    for entry in &backup {
        let root = root_for(&entry.hive);
        let (key, _) = root
            .create_subkey(&entry.key_path)
            .map_err(|err| format!("Cannot recreate registry key: {err}"))?;
        for value in &entry.values {
            let result = if value.kind == "dword" {
                match value.text.parse::<u32>() {
                    Ok(number) => key.set_value(&value.name, &number),
                    Err(_) => continue,
                }
            } else {
                key.set_value(&value.name, &value.text)
            };
            if let Err(err) = result {
                return Err(format!("Cannot restore value {}: {err}", value.name));
            }
        }
        restored += 1;
    }
    let _ = fs::remove_file(backup_path());
    Ok(restored)
}
