// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn local_app_data_base() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(r"AppData\Local"))
        })
}

/// `%LOCALAPPDATA%\CleanBoost` (falls back to the temp folder).
pub fn app_data_dir() -> PathBuf {
    local_app_data_base()
        .unwrap_or_else(std::env::temp_dir)
        .join("CleanBoost")
}

/// Brings data back from the short-lived `Zyvox` folder name to `CleanBoost`
/// (quarantine, settings). Safe to call on every startup: it only touches folders that
/// still exist under the other name, and merges them without overwriting newer data.
pub fn migrate_legacy_data() {
    let Some(base) = local_app_data_base() else {
        return;
    };
    let legacy = base.join("Zyvox");
    let current = base.join("CleanBoost");
    if !legacy.exists() {
        return;
    }
    if !current.exists() && fs::rename(&legacy, &current).is_ok() {
        return;
    }
    if fs::create_dir_all(&current).is_err() {
        return;
    }
    merge_into(&legacy, &current);
    let _ = fs::remove_dir(&legacy);
}

fn merge_into(src: &Path, dst: &Path) {
    let Ok(entries) = fs::read_dir(src) else {
        return;
    };
    for entry in entries.flatten() {
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if !dst_path.exists() {
            move_entry(&src_path, &dst_path);
        } else if src_path.is_dir() && dst_path.is_dir() {
            merge_into(&src_path, &dst_path);
            let _ = fs::remove_dir(&src_path);
        }
    }
}

fn move_entry(src: &Path, dst: &Path) {
    if fs::rename(src, dst).is_ok() {
        return;
    }
    if src.is_dir() {
        if fs::create_dir_all(dst).is_err() {
            return;
        }
        let Ok(entries) = fs::read_dir(src) else {
            return;
        };
        for entry in entries.flatten() {
            move_entry(&entry.path(), &dst.join(entry.file_name()));
        }
        let _ = fs::remove_dir(src);
    } else if fs::copy(src, dst).is_ok() {
        let _ = fs::remove_file(src);
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

pub fn format_rate(bytes_per_sec: u64) -> String {
    format!("{}/s", format_bytes(bytes_per_sec))
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn format_timestamp(unix: u64) -> String {
    let Ok(utc) = time::OffsetDateTime::from_unix_timestamp(unix as i64) else {
        return format!("@{unix}");
    };
    let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    let local = utc.to_offset(offset);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.year(),
        u8::from(local.month()),
        local.day(),
        local.hour(),
        local.minute()
    )
}

pub fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h {mins}m")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

/// Extracts the executable path from a command line such as `"C:\Program Files\App\app.exe" --flag`.
pub fn parse_exe_from_command(command: &str) -> Option<PathBuf> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let candidate = rest[..end].trim();
        if !candidate.is_empty() {
            return Some(PathBuf::from(candidate));
        }
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(pos) = lower.find(".exe") {
        let candidate = trimmed[..pos + 4].trim().trim_matches('"');
        if !candidate.is_empty() {
            return Some(PathBuf::from(candidate));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exe_from_commands() {
        assert_eq!(
            parse_exe_from_command(r#""C:\Program Files\App\app.exe" --minimized"#),
            Some(PathBuf::from(r"C:\Program Files\App\app.exe"))
        );
        assert_eq!(
            parse_exe_from_command(r"C:\Tools\agent.exe /background"),
            Some(PathBuf::from(r"C:\Tools\agent.exe"))
        );
        assert_eq!(parse_exe_from_command("rundll32 shell32.dll,OpenAs"), None);
    }

    #[test]
    fn formats_bytes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1024), "1.00 KB");
        assert_eq!(format_bytes(10 * 1024), "10.0 KB");
        assert_eq!(format_bytes(150 * 1024 * 1024), "150 MB");
    }
}
