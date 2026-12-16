// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE};
use winreg::RegKey;

use crate::util::{app_data_dir, parse_exe_from_command};

#[derive(Clone, Debug)]
pub struct StartupItem {
    pub id: String,
    pub name: String,
    pub command: String,
    pub source: &'static str,
    pub enabled: bool,
    pub exe: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DisabledEntry {
    id: String,
    kind: String,
    name: String,
    command: String,
    disabled_path: Option<String>,
}

const RUN_SCOPES: [(&str, &str); 3] = [
    ("run_hkcu", r"Software\Microsoft\Windows\CurrentVersion\Run"),
    ("run_hklm", r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run"),
    (
        "run_hklm_wow",
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run",
    ),
];

fn source_label(kind: &str) -> &'static str {
    match kind {
        "run_hkcu" => "Registry (current user)",
        "run_hklm" => "Registry (all users)",
        "run_hklm_wow" => "Registry (all users, 32-bit)",
        "folder_user" => "Startup folder (current user)",
        "folder_common" => "Startup folder (all users)",
        _ => "Startup",
    }
}

fn backup_path() -> PathBuf {
    app_data_dir().join("startup_disabled.json")
}

fn load_disabled() -> Vec<DisabledEntry> {
    fs::read(backup_path())
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

fn save_disabled(list: &[DisabledEntry]) -> Result<(), String> {
    if let Some(parent) = backup_path().parent() {
        fs::create_dir_all(parent).map_err(|err| format!("Could not create settings folder: {err}"))?;
    }
    let data = serde_json::to_vec_pretty(list).map_err(|err| err.to_string())?;
    fs::write(backup_path(), data).map_err(|err| format!("Could not save startup settings: {err}"))
}

fn root_for(kind: &str) -> RegKey {
    if kind == "run_hkcu" {
        RegKey::predef(HKEY_CURRENT_USER)
    } else {
        RegKey::predef(HKEY_LOCAL_MACHINE)
    }
}

fn key_path_for(kind: &str) -> Option<&'static str> {
    RUN_SCOPES
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, path)| *path)
}

fn startup_folders() -> [(&'static str, PathBuf); 2] {
    let user = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(r"Microsoft\Windows\Start Menu\Programs\Startup");
    let common = std::env::var_os("PROGRAMDATA")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(r"Microsoft\Windows\Start Menu\Programs\Startup");
    [("folder_user", user), ("folder_common", common)]
}

fn disabled_dir() -> PathBuf {
    app_data_dir().join("startup_disabled")
}

pub fn list() -> Vec<StartupItem> {
    let disabled = load_disabled();
    let is_disabled = |id: &str| disabled.iter().any(|entry| entry.id == id);
    let mut items: Vec<StartupItem> = Vec::new();

    for (kind, path) in RUN_SCOPES {
        let Ok(key) = root_for(kind).open_subkey_with_flags(path, KEY_READ) else {
            continue;
        };
        for value_name in key.enum_values().flatten().map(|(name, _)| name) {
            let Ok(command) = key.get_value::<String, _>(&value_name) else {
                continue;
            };
            let id = format!("{kind}|{value_name}");
            items.push(StartupItem {
                id: id.clone(),
                name: value_name,
                exe: parse_exe_from_command(&command),
                command,
                source: source_label(kind),
                enabled: !is_disabled(&id),
            });
        }
    }

    for (kind, folder) in startup_folders() {
        let Ok(reader) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in reader.flatten() {
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy().into_owned();
            if name.eq_ignore_ascii_case("desktop.ini") || !entry.path().is_file() {
                continue;
            }
            let id = format!("{kind}|{name}");
            items.push(StartupItem {
                id: id.clone(),
                name,
                command: entry.path().to_string_lossy().into_owned(),
                source: source_label(kind),
                enabled: !is_disabled(&id),
                exe: None,
            });
        }
    }

    // Items we disabled earlier (their live entry is gone).
    for entry in &disabled {
        let is_folder = entry.kind.starts_with("folder_");
        items.push(StartupItem {
            id: entry.id.clone(),
            name: entry.name.clone(),
            exe: if is_folder {
                None
            } else {
                parse_exe_from_command(&entry.command)
            },
            command: entry.command.clone(),
            source: source_label(&entry.kind),
            enabled: false,
        });
    }

    items.sort_by(|a, b| {
        b.enabled
            .cmp(&a.enabled)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    items
}

pub fn disable(id: &str) -> Result<(), String> {
    let (kind, name) = id
        .split_once('|')
        .ok_or_else(|| "Invalid startup item.".to_string())?;
    let mut disabled = load_disabled();
    if disabled.iter().any(|entry| entry.id == id) {
        return Ok(());
    }

    if let Some(path) = key_path_for(kind) {
        let key = root_for(kind)
            .open_subkey_with_flags(path, KEY_READ | KEY_SET_VALUE)
            .map_err(|err| format!("Cannot open startup registry key: {err}"))?;
        let command = key
            .get_value::<String, _>(name)
            .map_err(|err| format!("Cannot read startup entry: {err}"))?;
        key.delete_value(name)
            .map_err(|err| format!("Cannot disable startup entry: {err}"))?;
        disabled.push(DisabledEntry {
            id: id.to_string(),
            kind: kind.to_string(),
            name: name.to_string(),
            command,
            disabled_path: None,
        });
        save_disabled(&disabled)
    } else {
        let folder = startup_folders()
            .into_iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, folder)| folder)
            .ok_or_else(|| "Invalid startup item.".to_string())?;
        let source = folder.join(name);
        if !source.exists() {
            return Err("The startup file no longer exists.".to_string());
        }
        let dir = disabled_dir();
        fs::create_dir_all(&dir).map_err(|err| format!("Cannot prepare storage: {err}"))?;
        let destination = dir.join(format!("{kind}__{name}"));
        fs::rename(&source, &destination).map_err(|err| format!("Cannot disable startup file: {err}"))?;
        disabled.push(DisabledEntry {
            id: id.to_string(),
            kind: kind.to_string(),
            name: name.to_string(),
            command: source.to_string_lossy().into_owned(),
            disabled_path: Some(destination.to_string_lossy().into_owned()),
        });
        save_disabled(&disabled)
    }
}

pub fn enable(id: &str) -> Result<(), String> {
    let mut disabled = load_disabled();
    let index = disabled
        .iter()
        .position(|entry| entry.id == id)
        .ok_or_else(|| "Startup item is not disabled by CleanBoost.".to_string())?;
    let entry = disabled[index].clone();

    if let Some(path) = key_path_for(&entry.kind) {
        let key = root_for(&entry.kind)
            .open_subkey_with_flags(path, KEY_SET_VALUE)
            .map_err(|err| format!("Cannot open startup registry key: {err}"))?;
        key.set_value(&entry.name, &entry.command)
            .map_err(|err| format!("Cannot enable startup entry: {err}"))?;
    } else {
        let folder = startup_folders()
            .into_iter()
            .find(|(k, _)| *k == entry.kind)
            .map(|(_, folder)| folder)
            .ok_or_else(|| "Invalid startup item.".to_string())?;
        let stored = entry
            .disabled_path
            .clone()
            .map(PathBuf::from)
            .ok_or_else(|| "Backup file is missing.".to_string())?;
        if stored.exists() {
            fs::create_dir_all(&folder).map_err(|err| format!("Cannot restore startup entry: {err}"))?;
            fs::rename(&stored, folder.join(&entry.name))
                .map_err(|err| format!("Cannot restore startup file: {err}"))?;
        }
    }

    disabled.remove(index);
    save_disabled(&disabled)
}
