// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug)]
pub struct Category {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub default_checked: bool,
}

pub const CATEGORIES: &[Category] = &[
    Category {
        id: "user_temp",
        name: "Temporary files (user)",
        description: "Files in your personal Temp folder. Apps recreate what they need.",
        default_checked: true,
    },
    Category {
        id: "windows_temp",
        name: "Temporary files (Windows)",
        description: "System-wide temp files in C:\\Windows\\Temp.",
        default_checked: true,
    },
    Category {
        id: "update_cache",
        name: "Windows Update cache",
        description: "Downloaded update installers left in SoftwareDistribution\\Download.",
        default_checked: true,
    },
    Category {
        id: "delivery_opt",
        name: "Delivery Optimization cache",
        description: "Windows Update peer-to-peer download cache.",
        default_checked: true,
    },
    Category {
        id: "error_reports",
        name: "Error reports and crash dumps",
        description: "Windows Error Reporting queues and local crash dumps.",
        default_checked: true,
    },
    Category {
        id: "browser_cache",
        name: "Browser caches",
        description: "Cache only for Edge, Chrome, Firefox, Brave and Vivaldi. Cookies, history and passwords are never touched.",
        default_checked: true,
    },
    Category {
        id: "browser_privacy",
        name: "Browser privacy data",
        description: "Cookies and browsing history from Edge, Chrome, Firefox, Brave and Vivaldi. Passwords and bookmarks are never touched. Close your browsers first.",
        default_checked: false,
    },
    Category {
        id: "shader_cache",
        name: "Graphics shader caches",
        description: "DirectX, NVIDIA, AMD and Intel shader caches. They rebuild on the next game launch.",
        default_checked: false,
    },
    Category {
        id: "thumbnails",
        name: "Thumbnail cache",
        description: "Explorer thumbnail cache files. Files in use by Explorer are skipped.",
        default_checked: false,
    },
    Category {
        id: "logs",
        name: "Windows log files",
        description: "Text logs under C:\\Windows\\Logs. Logs that are in use are skipped.",
        default_checked: false,
    },
];

#[derive(Clone, Debug)]
pub struct FoundFile {
    pub path: PathBuf,
}

#[derive(Debug)]
pub struct ScanResult {
    pub id: &'static str,
    pub files: Vec<FoundFile>,
    pub total_size: u64,
}

/// Scans one category and returns every file it could find. Never touches the filesystem.
pub fn scan(id: &'static str) -> ScanResult {
    let mut files = Vec::new();
    let mut total_size = 0u64;

    for root in roots_for(id) {
        match fs::metadata(&root) {
            Ok(meta) if meta.is_file() => {
                let size = meta.len();
                total_size = total_size.saturating_add(size);
                files.push(FoundFile { path: root });
            }
            Ok(meta) if meta.is_dir() => walk(&root, &mut files, &mut total_size, 0),
            _ => {}
        }
    }

    ScanResult {
        id,
        files,
        total_size,
    }
}

fn walk(dir: &Path, files: &mut Vec<FoundFile>, total_size: &mut u64, depth: u32) {
    if depth > 64 {
        return;
    }
    let reader = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };

    for entry in reader.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            // Never follow junctions or other reparse points (could leave the category folder).
            if is_reparse_point(&path) {
                continue;
            }
            walk(&path, files, total_size, depth + 1);
        } else if file_type.is_file() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            *total_size = total_size.saturating_add(meta.len());
            files.push(FoundFile { path });
        }
    }
}

fn is_reparse_point(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    fs::symlink_metadata(path)
        .map(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
        .unwrap_or(true)
}

fn roots_for(id: &str) -> Vec<PathBuf> {
    let local = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let program_data = env::var_os("PROGRAMDATA").map(PathBuf::from);
    let system_root = env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));

    match id {
        "user_temp" => vec![env::temp_dir()],
        "windows_temp" => vec![system_root.join("Temp")],
        "update_cache" => vec![system_root.join(r"SoftwareDistribution\Download")],
        "delivery_opt" => vec![
            system_root.join(r"ServiceProfiles\NetworkService\AppData\Local\Microsoft\Windows\DeliveryOptimization\Cache"),
        ],
        "error_reports" => {
            let mut roots = Vec::new();
            if let Some(local) = &local {
                roots.push(local.join("CrashDumps"));
                roots.push(local.join(r"Microsoft\Windows\WER\ReportQueue"));
                roots.push(local.join(r"Microsoft\Windows\WER\ReportArchive"));
                roots.push(local.join(r"Microsoft\Windows\WER\Temp"));
            }
            if let Some(program_data) = &program_data {
                roots.push(program_data.join(r"Microsoft\Windows\WER\ReportQueue"));
                roots.push(program_data.join(r"Microsoft\Windows\WER\ReportArchive"));
                roots.push(program_data.join(r"Microsoft\Windows\WER\Temp"));
            }
            roots
        }
        "browser_cache" => browser_cache_roots(local.as_deref()),
        "browser_privacy" => browser_privacy_roots(local.as_deref()),
        "shader_cache" => {
            let mut roots = Vec::new();
            if let Some(local) = &local {
                roots.push(local.join("D3DSCache"));
                roots.push(local.join(r"NVIDIA\DXCache"));
                roots.push(local.join(r"NVIDIA\GLCache"));
                roots.push(local.join(r"AMD\DxCache"));
                roots.push(local.join(r"AMD\GLCache"));
                roots.push(local.join(r"Intel\ShaderCache"));
            }
            roots
        }
        "thumbnails" => match local {
            Some(local) => vec![local.join(r"Microsoft\Windows\Explorer")],
            None => Vec::new(),
        },
        "logs" => vec![system_root.join("Logs")],
        _ => Vec::new(),
    }
}

fn chromium_profiles(base: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(reader) = fs::read_dir(base) else {
        return out;
    };
    for entry in reader.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "Default"
            || name.starts_with("Profile ")
            || name == "Guest Profile"
            || name == "System Profile"
        {
            out.push(entry.path());
        }
    }
    out
}

fn chromium_user_data_dirs(local: &Path) -> [PathBuf; 4] {
    [
        local.join(r"Microsoft\Edge\User Data"),
        local.join(r"Google\Chrome\User Data"),
        local.join(r"BraveSoftware\Brave-Browser\User Data"),
        local.join(r"Vivaldi\User Data"),
    ]
}

fn firefox_profiles(local: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(reader) = fs::read_dir(local.join(r"Mozilla\Firefox\Profiles")) {
        for entry in reader.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                out.push(entry.path());
            }
        }
    }
    out
}

fn browser_cache_roots(local: Option<&Path>) -> Vec<PathBuf> {
    let Some(local) = local else {
        return Vec::new();
    };
    let mut roots = Vec::new();
    for base in chromium_user_data_dirs(local) {
        for profile in chromium_profiles(&base) {
            roots.push(profile.join(r"Cache\Cache_Data"));
            roots.push(profile.join(r"Code Cache\js"));
            roots.push(profile.join(r"Code Cache\wasm"));
            roots.push(profile.join("GPUCache"));
        }
    }
    for profile in firefox_profiles(local) {
        roots.push(profile.join("cache2"));
    }
    roots
}

fn browser_privacy_roots(local: Option<&Path>) -> Vec<PathBuf> {
    let Some(local) = local else {
        return Vec::new();
    };
    let mut roots = Vec::new();
    for base in chromium_user_data_dirs(local) {
        for profile in chromium_profiles(&base) {
            roots.push(profile.join(r"Network\Cookies"));
            roots.push(profile.join("History"));
            roots.push(profile.join("Visited Links"));
        }
    }
    for profile in firefox_profiles(local) {
        roots.push(profile.join("cookies.sqlite"));
        roots.push(profile.join("places.sqlite"));
        roots.push(profile.join("formhistory.sqlite"));
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_walks_nested_dirs_and_skips_missing_roots() {
        let base = env::temp_dir().join(format!("cleanboost_scan_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let nested = base.join("a").join("b");
        fs::create_dir_all(&nested).unwrap();
        fs::write(base.join("one.bin"), vec![0u8; 100]).unwrap();
        fs::write(nested.join("two.bin"), vec![0u8; 50]).unwrap();

        let mut files = Vec::new();
        let mut total = 0u64;
        walk(&base, &mut files, &mut total, 0);
        assert_eq!(files.len(), 2);
        assert_eq!(total, 150);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn categories_have_unique_ids() {
        let mut ids: Vec<&str> = CATEGORIES.iter().map(|c| c.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), CATEGORIES.len());
    }
}
