// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sysinfo::{ProcessesToUpdate, System};

use crate::util::{app_data_dir, now_unix};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameEntry {
    /// Executable file name in lowercase, e.g. `cs2.exe`.
    pub name: String,
    /// Full executable path when it is known.
    pub path: Option<String>,
    pub last_used: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningProc {
    pub name: String,
    pub path: Option<PathBuf>,
    pub mem: u64,
    pub pid: u32,
}

pub fn library_path() -> PathBuf {
    app_data_dir().join("game_library.json")
}

/// Turns user input or a process name into a lowercase `*.exe` process name.
pub fn normalize_exe(input: &str) -> Option<String> {
    let trimmed = input.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    let file = Path::new(trimmed)
        .file_name()?
        .to_string_lossy()
        .trim()
        .to_lowercase();
    if file.is_empty() {
        return None;
    }
    if file.ends_with(".exe") {
        Some(file)
    } else {
        Some(format!("{file}.exe"))
    }
}

/// Loads the saved game library, most recently used first.
pub fn load() -> Vec<GameEntry> {
    let Ok(data) = fs::read(library_path()) else {
        return Vec::new();
    };
    let mut entries: Vec<GameEntry> = serde_json::from_slice(&data).unwrap_or_default();
    entries.retain(|entry| !entry.name.is_empty());
    sort_entries(&mut entries);
    entries
}

fn sort_entries(entries: &mut [GameEntry]) {
    entries.sort_by(|a, b| {
        b.last_used
            .cmp(&a.last_used)
            .then_with(|| a.name.cmp(&b.name))
    });
}

pub fn save(entries: &[GameEntry]) -> Result<(), String> {
    let path = library_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Could not create settings folder: {err}"))?;
    }
    let data = serde_json::to_vec_pretty(entries).map_err(|err| err.to_string())?;
    fs::write(&path, data).map_err(|err| format!("Could not save the game library: {err}"))
}

/// Adds a game to the library (or refreshes its last-used time and path) and saves it.
/// Returns the canonical lowercase executable name.
pub fn remember(entries: &mut Vec<GameEntry>, exe: &str, path: Option<&Path>) -> Result<String, String> {
    let Some(name) = normalize_exe(exe) else {
        return Err("Choose a running process to save a game.".to_string());
    };
    let now = now_unix();
    if let Some(entry) = entries.iter_mut().find(|entry| entry.name == name) {
        entry.last_used = now;
        if let Some(path) = path {
            entry.path = Some(path.to_string_lossy().into_owned());
        }
    } else {
        entries.push(GameEntry {
            name: name.clone(),
            path: path.map(|path| path.to_string_lossy().into_owned()),
            last_used: now,
        });
    }
    sort_entries(entries);
    save(entries)?;
    Ok(name)
}

pub fn remove(entries: &mut Vec<GameEntry>, exe: &str) -> Result<(), String> {
    entries.retain(|entry| entry.name != exe);
    save(entries)
}

/// Lists unique running process executable names, largest memory use first.
pub fn running_processes() -> Vec<RunningProc> {
    let Ok(mut sys) = System::new() else {
        return Vec::new();
    };
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let mut by_name: BTreeMap<String, RunningProc> = BTreeMap::new();
    for (pid, process) in sys.processes() {
        let raw = process.name().to_string_lossy();
        let Some(name) = normalize_exe(&raw) else {
            continue;
        };
        if name == "cleanboost.exe" || name == "system" || name == "idle" {
            continue;
        }
        let mem = process.memory();
        let candidate = RunningProc {
            name: name.clone(),
            path: process.exe().map(|path| path.to_path_buf()),
            mem,
            pid: pid.as_u32(),
        };
        match by_name.get(&name) {
            Some(existing) if existing.mem >= candidate.mem => {}
            _ => {
                by_name.insert(name, candidate);
            }
        }
    }
    let mut list: Vec<RunningProc> = by_name.into_values().collect();
    list.sort_by(|a, b| b.mem.cmp(&a.mem).then_with(|| a.name.cmp(&b.name)));
    list
}

/// Returns the most recently used library game that is among the given running processes.
pub fn detect_running_in(entries: &[GameEntry], running: &[RunningProc]) -> Option<GameEntry> {
    entries
        .iter()
        .find(|entry| running.iter().any(|proc| proc.name == entry.name))
        .cloned()
}

/// Refreshes the running list and returns the first saved game that is running right now.
pub fn detect_running(entries: &[GameEntry]) -> Option<GameEntry> {
    if entries.is_empty() {
        return None;
    }
    let running = running_processes();
    detect_running_in(entries, &running)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_exe_variants() {
        assert_eq!(normalize_exe("cs2.exe").as_deref(), Some("cs2.exe"));
        assert_eq!(normalize_exe("  CS2 ").as_deref(), Some("cs2.exe"));
        assert_eq!(
            normalize_exe(r#""C:\Games\Doom\DOOMx64.exe""#).as_deref(),
            Some("doomx64.exe")
        );
        assert_eq!(normalize_exe("   "), None);
    }

    #[test]
    fn detects_running_library_game() {
        let entries = vec![
            GameEntry { name: "cs2.exe".into(), path: None, last_used: 20 },
            GameEntry { name: "doomx64.exe".into(), path: None, last_used: 10 },
        ];
        let running = vec![
            RunningProc { name: "explorer.exe".into(), path: None, mem: 100, pid: 1 },
            RunningProc { name: "doomx64.exe".into(), path: None, mem: 2000, pid: 2 },
        ];
        assert_eq!(
            detect_running_in(&entries, &running).map(|entry| entry.name),
            Some("doomx64.exe".to_string())
        );
        assert!(detect_running_in(&entries, &[]).is_none());
    }
}
