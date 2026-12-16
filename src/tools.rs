// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::hash::Hasher;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};
use winreg::RegKey;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ------------------------------------------------------------------ uninstaller

#[derive(Clone, Debug)]
pub struct InstalledApp {
    pub name: String,
    pub version: String,
    pub publisher: String,
    pub size_kb: u64,
    pub uninstall: String,
}

pub fn installed_apps() -> Vec<InstalledApp> {
    let specs = [
        (false, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (false, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
        (true, r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
    ];
    let mut apps: Vec<InstalledApp> = Vec::new();
    for (per_user, path) in specs {
        let root = if per_user {
            RegKey::predef(HKEY_CURRENT_USER)
        } else {
            RegKey::predef(HKEY_LOCAL_MACHINE)
        };
        let Ok(key) = root.open_subkey_with_flags(path, KEY_READ) else {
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
            if uninstall.trim().is_empty() {
                continue;
            }
            let version: String = sub.get_value("DisplayVersion").unwrap_or_default();
            let publisher: String = sub.get_value("Publisher").unwrap_or_default();
            let size_kb = sub.get_value::<u32, _>("EstimatedSize").unwrap_or(0) as u64;
            apps.push(InstalledApp {
                name: display.trim().to_string(),
                version: version.trim().to_string(),
                publisher: publisher.trim().to_string(),
                size_kb,
                uninstall,
            });
        }
    }
    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    apps
}

pub fn launch_uninstall(app: &InstalledApp) -> Result<(), String> {
    Command::new("cmd")
        .args(["/C", &app.uninstall])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("Could not start the uninstaller: {err}"))
}

// ------------------------------------------------------------------ disk analyzer

#[derive(Clone, Debug, Default)]
pub struct DiskAnalysis {
    pub root: PathBuf,
    pub total_size: u64,
    pub total_files: u64,
    pub children: Vec<(PathBuf, u64)>,
    pub largest_files: Vec<(PathBuf, u64)>,
    pub extensions: Vec<(String, u64, u64)>,
}

fn is_reparse(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    fs::symlink_metadata(path)
        .map(|meta| meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
        .unwrap_or(true)
}

fn record_file(
    path: &Path,
    size: u64,
    extensions: &mut HashMap<String, (u64, u64)>,
    largest: &mut Vec<(u64, PathBuf)>,
) {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| "(none)".to_string());
    let entry = extensions.entry(ext).or_insert((0, 0));
    entry.0 = entry.0.saturating_add(size);
    entry.1 += 1;
    largest.push((size, path.to_path_buf()));
    if largest.len() > 400 {
        largest.sort_by(|a, b| b.0.cmp(&a.0));
        largest.truncate(100);
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_disk(
    dir: &Path,
    size: &mut u64,
    files: &mut u64,
    extensions: &mut HashMap<String, (u64, u64)>,
    largest: &mut Vec<(u64, PathBuf)>,
    progress: &Arc<AtomicU64>,
    depth: u32,
) {
    if depth > 48 {
        return;
    }
    let Ok(reader) = fs::read_dir(dir) else {
        return;
    };
    for entry in reader.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_file() {
            if let Ok(meta) = entry.metadata() {
                let len = meta.len();
                *size = size.saturating_add(len);
                *files += 1;
                progress.fetch_add(1, Ordering::Relaxed);
                record_file(&path, len, extensions, largest);
            }
        } else if ft.is_dir() {
            if is_reparse(&path) {
                continue;
            }
            walk_disk(&path, size, files, extensions, largest, progress, depth + 1);
        }
    }
}

pub fn analyze_disk(root: &Path, progress: &Arc<AtomicU64>) -> Result<DiskAnalysis, String> {
    if !root.exists() {
        return Err(format!("Folder not found: {}", root.display()));
    }
    let mut result = DiskAnalysis {
        root: root.to_path_buf(),
        ..Default::default()
    };
    let mut extensions: HashMap<String, (u64, u64)> = HashMap::new();
    let mut largest: Vec<(u64, PathBuf)> = Vec::new();
    let mut children: Vec<(PathBuf, u64)> = Vec::new();

    if root.is_file() {
        if let Ok(meta) = fs::metadata(root) {
            result.total_size = meta.len();
            result.total_files = 1;
            record_file(root, meta.len(), &mut extensions, &mut largest);
        }
    } else {
        let reader =
            fs::read_dir(root).map_err(|err| format!("Cannot read {}: {err}", root.display()))?;
        for entry in reader.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            let mut size = 0u64;
            if ft.is_file() {
                if let Ok(meta) = entry.metadata() {
                    size = meta.len();
                    result.total_files += 1;
                    progress.fetch_add(1, Ordering::Relaxed);
                    record_file(&path, size, &mut extensions, &mut largest);
                }
            } else if ft.is_dir() {
                if is_reparse(&path) {
                    continue;
                }
                walk_disk(
                    &path,
                    &mut size,
                    &mut result.total_files,
                    &mut extensions,
                    &mut largest,
                    progress,
                    0,
                );
            }
            result.total_size = result.total_size.saturating_add(size);
            children.push((path, size));
        }
    }

    children.sort_by(|a, b| b.1.cmp(&a.1));
    result.children = children.into_iter().take(25).collect();
    largest.sort_by(|a, b| b.0.cmp(&a.0));
    result.largest_files = largest.into_iter().take(20).map(|(s, p)| (p, s)).collect();
    let mut exts: Vec<(String, u64, u64)> =
        extensions.into_iter().map(|(k, (s, c))| (k, s, c)).collect();
    exts.sort_by(|a, b| b.1.cmp(&a.1));
    result.extensions = exts.into_iter().take(10).collect();
    Ok(result)
}

// ------------------------------------------------------------------ duplicate finder

#[derive(Clone, Debug)]
pub struct DuplicateGroup {
    pub size: u64,
    pub files: Vec<PathBuf>,
}

fn collect_for_dupes(
    dir: &Path,
    min_size: u64,
    by_size: &mut HashMap<u64, Vec<PathBuf>>,
    progress: &Arc<AtomicU64>,
    depth: u32,
) {
    if depth > 48 {
        return;
    }
    let Ok(reader) = fs::read_dir(dir) else {
        return;
    };
    for entry in reader.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_file() {
            if let Ok(meta) = entry.metadata() {
                if meta.len() >= min_size {
                    progress.fetch_add(1, Ordering::Relaxed);
                    by_size.entry(meta.len()).or_default().push(path);
                }
            }
        } else if ft.is_dir() && !is_reparse(&path) {
            collect_for_dupes(&path, min_size, by_size, progress, depth + 1);
        }
    }
}

fn hash_file(path: &Path) -> Option<u64> {
    let mut file = File::open(path).ok()?;
    let mut hasher = DefaultHasher::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.write(&buffer[..read]);
    }
    Some(hasher.finish())
}

pub fn find_duplicates(
    root: &Path,
    min_size: u64,
    progress: &Arc<AtomicU64>,
) -> Result<Vec<DuplicateGroup>, String> {
    if !root.exists() {
        return Err(format!("Folder not found: {}", root.display()));
    }
    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    if root.is_dir() {
        collect_for_dupes(root, min_size, &mut by_size, progress, 0);
    }
    let mut groups: Vec<DuplicateGroup> = Vec::new();
    for (size, files) in by_size {
        if files.len() < 2 {
            continue;
        }
        let mut by_hash: HashMap<u64, Vec<PathBuf>> = HashMap::new();
        for file in files {
            if let Some(hash) = hash_file(&file) {
                by_hash.entry(hash).or_default().push(file);
            }
        }
        for (_, group) in by_hash {
            if group.len() > 1 {
                groups.push(DuplicateGroup { size, files: group });
            }
        }
    }
    groups.sort_by(|a, b| {
        let wa = a.size.saturating_mul(a.files.len() as u64 - 1);
        let wb = b.size.saturating_mul(b.files.len() as u64 - 1);
        wb.cmp(&wa)
    });
    groups.truncate(100);
    Ok(groups)
}

// ------------------------------------------------------------------ winget updater

#[derive(Clone, Debug)]
pub struct WingetPackage {
    pub name: String,
    pub id: String,
    pub current: String,
    pub available: String,
    pub source: String,
}

fn winget_exe() -> String {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let alias = PathBuf::from(local).join(r"Microsoft\WindowsApps\winget.exe");
        if alias.exists() {
            return alias.to_string_lossy().into_owned();
        }
    }
    "winget".to_string()
}

pub fn list_upgrades() -> Result<Vec<WingetPackage>, String> {
    let output = Command::new(winget_exe())
        .args([
            "upgrade",
            "--include-unknown",
            "--disable-interactivity",
            "--accept-source-agreements",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|err| format!("Could not start winget: {err}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() && stdout.trim().is_empty() {
        return Err(format!(
            "winget failed: {}",
            if stderr.trim().is_empty() {
                stdout.trim().to_string()
            } else {
                stderr.trim().to_string()
            }
        ));
    }
    Ok(parse_upgrade_table(&stdout))
}

fn parse_upgrade_table(text: &str) -> Vec<WingetPackage> {
    let lines: Vec<&str> = text.lines().collect();
    let sep_idx = lines.iter().position(|line| {
        let t = line.trim();
        t.len() >= 10 && t.chars().all(|c| c == '-' || c == ' ')
    });
    let Some(sep_idx) = sep_idx else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in lines.iter().skip(sep_idx + 1) {
        let t = line.trim();
        if t.is_empty() || t.starts_with('-') {
            continue;
        }
        let tokens: Vec<&str> = t.split_whitespace().collect();
        if tokens.len() < 5 {
            continue;
        }
        let n = tokens.len();
        let source = tokens[n - 1].to_string();
        let available = tokens[n - 2].to_string();
        let current = tokens[n - 3].to_string();
        let id = tokens[n - 4].to_string();
        let name = tokens[..n - 4].join(" ");
        if name.is_empty() || id.starts_with('-') {
            continue;
        }
        if !(id.contains('.') || id.chars().any(|c| c.is_ascii_digit())) {
            continue;
        }
        if !source
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
        {
            continue;
        }
        out.push(WingetPackage {
            name,
            id,
            current,
            available,
            source,
        });
    }
    let mut seen = HashSet::new();
    out.retain(|pkg| seen.insert(pkg.id.clone()));
    out
}

pub fn upgrade(id: &str) -> Result<String, String> {
    let output = Command::new(winget_exe())
        .args([
            "upgrade",
            "--id",
            id,
            "--exact",
            "--silent",
            "--accept-package-agreements",
            "--accept-source-agreements",
            "--disable-interactivity",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|err| format!("Could not start winget: {err}"))?;
    if output.status.success() {
        return Ok(format!("Upgraded {id}."));
    }
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let tail: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .rev()
        .take(3)
        .collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    Err(format!(
        "winget could not upgrade {id}: {}",
        tail.join(" ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_winget_upgrade_table() {
        let text = "Name                        Id                Version   Available  Source\n\
                    ------------------------------------------------------------------------\n\
                    Mozilla Firefox             Mozilla.Firefox   133.0     134.0      winget\n\
                    7-Zip                       7zip.7zip         24.08     24.09      winget\n\
                    Number of upgrades available: 2\n";
        let packages = parse_upgrade_table(text);
        assert_eq!(packages.len(), 2);
        assert_eq!(packages[0].name, "Mozilla Firefox");
        assert_eq!(packages[0].id, "Mozilla.Firefox");
        assert_eq!(packages[0].current, "133.0");
        assert_eq!(packages[0].available, "134.0");
        assert_eq!(packages[1].id, "7zip.7zip");
    }
}
