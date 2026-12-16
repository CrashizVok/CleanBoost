// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

//! Sleeper: detects background applications using high or medium resources and suspends
//! ("sleeps") every process of an application so it stops consuming CPU, memory and disk
//! until it is woken. Sleeping is a full process suspension: the app stays in memory but
//! its threads do not run until it is resumed.
//!
//! Automatic sleep is opt-in, runs in the background and only sleeps apps without a visible
//! window. Everything slept by Sleeper is tracked in a state file and resumed when woken,
//! when CleanBoost exits, or on the next launch after a crash.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sysinfo::{ProcessesToUpdate, System};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
};

use crate::gamemode;
use crate::util::{app_data_dir, now_unix};

const HIGH_CPU_PCT: f32 = 15.0;
const HIGH_MEM_BYTES: u64 = 900 * 1024 * 1024;
const HIGH_DISK_BPS: u64 = 5 * 1024 * 1024;
const MEDIUM_CPU_PCT: f32 = 4.0;
const MEDIUM_MEM_BYTES: u64 = 300 * 1024 * 1024;
const MEDIUM_DISK_BPS: u64 = 1024 * 1024;
const WAKE_COOLDOWN_SECS: u64 = 300;

const SKIP_NAMES: &[&str] = &[
    "system",
    "system idle process",
    "registry",
    "memory compression",
    "secure system",
    "csrss.exe",
    "wininit.exe",
    "services.exe",
    "lsass.exe",
    "winlogon.exe",
    "smss.exe",
    "dwm.exe",
    "audiodg.exe",
    "fontdrvhost.exe",
    "explorer.exe",
    "svchost.exe",
    "conhost.exe",
    "sihost.exe",
    "taskhostw.exe",
    "ctfmon.exe",
    "dllhost.exe",
    "runtimebroker.exe",
    "applicationframehost.exe",
    "searchhost.exe",
    "searchapp.exe",
    "startmenuexperiencehost.exe",
    "shellexperiencehost.exe",
    "textinputhost.exe",
    "lockapp.exe",
    "cleanboost.exe",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UsageTier {
    High,
    Medium,
    Low,
}

impl UsageTier {
    pub fn label(self) -> &'static str {
        match self {
            UsageTier::High => "High",
            UsageTier::Medium => "Medium",
            UsageTier::Low => "Low",
        }
    }

    fn rank(self) -> u8 {
        match self {
            UsageTier::High => 0,
            UsageTier::Medium => 1,
            UsageTier::Low => 2,
        }
    }
}

/// A single background application (all processes sharing one executable name).
#[derive(Clone, Debug)]
pub struct AppUsage {
    /// Representative process id (the first one found).
    pub pid: u32,
    /// Every process id belonging to this application.
    pub pids: Vec<u32>,
    pub name: String,
    pub exe: Option<PathBuf>,
    pub cpu_pct: f32,
    pub mem: u64,
    pub disk_bps: u64,
    pub tier: UsageTier,
    pub sleeping: bool,
    /// True when any process of the app owns a visible top-level window (minimized counts).
    pub has_window: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SleeperConfig {
    #[serde(default)]
    pub auto_sleep: bool,
    #[serde(default)]
    pub include_medium: bool,
}

impl Default for SleeperConfig {
    fn default() -> Self {
        Self {
            auto_sleep: false,
            include_medium: false,
        }
    }
}

pub fn config_path() -> PathBuf {
    app_data_dir().join("sleeper_config.json")
}

pub fn load_config() -> SleeperConfig {
    fs::read(config_path())
        .ok()
        .and_then(|data| serde_json::from_slice::<SleeperConfig>(&data).ok())
        .unwrap_or_default()
}

pub fn save_config(config: &SleeperConfig) -> Result<(), String> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Could not create settings folder: {err}"))?;
    }
    let data = serde_json::to_vec_pretty(config).map_err(|err| err.to_string())?;
    fs::write(&path, data).map_err(|err| format!("Could not save Sleeper settings: {err}"))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SleptProc {
    pub pid: u32,
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct IgnoredProc {
    pub name: String,
    pub until: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SleeperState {
    #[serde(default)]
    pub entries: Vec<SleptProc>,
    #[serde(default)]
    pub ignored: Vec<IgnoredProc>,
}

pub fn state_path() -> PathBuf {
    app_data_dir().join("sleeper_state.json")
}

pub fn load_state() -> SleeperState {
    fs::read(state_path())
        .ok()
        .and_then(|data| serde_json::from_slice::<SleeperState>(&data).ok())
        .unwrap_or_default()
}

fn save_state(state: &SleeperState) -> Result<(), String> {
    let path = state_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Could not create settings folder: {err}"))?;
    }
    let data = serde_json::to_vec_pretty(state).map_err(|err| err.to_string())?;
    fs::write(&path, data).map_err(|err| format!("Could not save Sleeper state: {err}"))
}

pub fn classify(cpu_pct: f32, mem: u64, disk_bps: u64) -> UsageTier {
    if cpu_pct >= HIGH_CPU_PCT || mem >= HIGH_MEM_BYTES || disk_bps >= HIGH_DISK_BPS {
        UsageTier::High
    } else if cpu_pct >= MEDIUM_CPU_PCT || mem >= MEDIUM_MEM_BYTES || disk_bps >= MEDIUM_DISK_BPS {
        UsageTier::Medium
    } else {
        UsageTier::Low
    }
}

fn normalize_path_text(path: &Path) -> String {
    path.to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_ascii_lowercase()
}

fn is_system_exe(exe: Option<&Path>) -> bool {
    let Some(exe) = exe else {
        return true;
    };
    let text = normalize_path_text(exe);
    let root = std::env::var("SystemRoot")
        .unwrap_or_else(|_| r"C:\Windows".to_string())
        .to_ascii_lowercase();
    text.starts_with(&root)
        || text.contains(r"\windows\system32\")
        || text.contains(r"\windows\syswow64\")
        || text.contains(r"\windows\winsxs\")
        || text.contains(r"\windows\systemapps\")
        || text.contains(r"\windows\windowsapps\")
}

fn is_skipped_name(lower: &str) -> bool {
    SKIP_NAMES.contains(&lower)
}

fn foreground_pid() -> Option<u32> {
    unsafe {
        let hwnd: HWND = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            None
        } else {
            Some(pid)
        }
    }
}

/// Process ids that own at least one visible top-level window (minimized windows count).
fn visible_window_pids() -> HashSet<u32> {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let set = &mut *(lparam.0 as *mut HashSet<u32>);
            if IsWindowVisible(hwnd).as_bool() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid != 0 {
                    set.insert(pid);
                }
            }
        }
        BOOL(1)
    }
    let mut set: HashSet<u32> = HashSet::new();
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM((&mut set as *mut HashSet<u32>) as isize),
        );
    }
    set
}

fn process_names() -> HashMap<u32, String> {
    let Ok(mut sys) = System::new() else {
        return HashMap::new();
    };
    sys.refresh_processes(ProcessesToUpdate::All, true);
    sys.processes()
        .iter()
        .map(|(pid, process)| (pid.as_u32(), process.name().to_string_lossy().into_owned()))
        .collect()
}

/// Scans running user applications (grouped by executable name, so every process of an app
/// is treated together) and returns those using high or medium resources, plus any
/// application currently slept by Sleeper. Blocks for about half a second to measure CPU
/// and disk deltas. The foreground application is excluded.
pub fn scan_usage() -> Vec<AppUsage> {
    let own_pid = std::process::id();
    let foreground = foreground_pid();
    let window_pids = visible_window_pids();
    let state = load_state();
    let gm_state = gamemode::current_state();
    let gm_pids: HashSet<u32> = gm_state
        .as_ref()
        .map(|state| state.suspended.iter().map(|s| s.pid).collect())
        .unwrap_or_default();
    let game_names: HashSet<String> = gm_state
        .as_ref()
        .and_then(|state| state.requested_game.clone())
        .into_iter()
        .map(|name| name.to_ascii_lowercase())
        .collect();

    let Ok(mut sys) = System::new() else {
        return Vec::new();
    };
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let start = Instant::now();
    thread::sleep(Duration::from_millis(500));
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let elapsed = start.elapsed().as_secs_f64().max(0.05);
    let cpu_count = sys.cpus().len().max(1) as f32;

    let mut foreground_group: Option<String> = None;
    let mut groups: BTreeMap<String, AppUsage> = BTreeMap::new();
    for (pid, process) in sys.processes() {
        let pid = pid.as_u32();
        if pid <= 4 || pid == own_pid || gm_pids.contains(&pid) {
            continue;
        }
        let name = process.name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        if Some(pid) == foreground {
            foreground_group = Some(lower);
            continue;
        }
        if is_skipped_name(&lower) || game_names.contains(&lower) {
            continue;
        }
        let exe = process.exe().map(|path| path.to_path_buf());
        if is_system_exe(exe.as_deref()) {
            continue;
        }
        let cpu_pct = (process.cpu_usage() / cpu_count).clamp(0.0, 100.0);
        let mem = process.memory();
        let disk = process.disk_usage();
        let disk_bps =
            ((disk.read_bytes.saturating_add(disk.written_bytes)) as f64 / elapsed) as u64;
        let has_window = window_pids.contains(&pid);
        let entry = groups.entry(lower).or_insert_with(|| AppUsage {
            pid,
            pids: Vec::new(),
            name: name.clone(),
            exe: exe.clone(),
            cpu_pct: 0.0,
            mem: 0,
            disk_bps: 0,
            tier: UsageTier::Low,
            sleeping: false,
            has_window: false,
        });
        if entry.pids.is_empty() {
            entry.exe = exe;
        }
        entry.pids.push(pid);
        entry.cpu_pct += cpu_pct;
        entry.mem = entry.mem.saturating_add(mem);
        entry.disk_bps = entry.disk_bps.saturating_add(disk_bps);
        entry.has_window |= has_window;
    }
    if let Some(foreground_group) = foreground_group {
        groups.remove(&foreground_group);
    }

    let mut apps: Vec<AppUsage> = Vec::new();
    for (_, mut app) in groups {
        app.tier = classify(app.cpu_pct, app.mem, app.disk_bps);
        app.sleeping = app.pids.iter().any(|pid| {
            state
                .entries
                .iter()
                .any(|entry| entry.pid == *pid && entry.name.eq_ignore_ascii_case(&app.name))
        });
        if app.tier == UsageTier::Low && !app.sleeping {
            continue;
        }
        apps.push(app);
    }
    apps.sort_by(|a, b| {
        a.tier
            .rank()
            .cmp(&b.tier.rank())
            .then_with(|| a.sleeping.cmp(&b.sleeping))
            .then_with(|| b.cpu_pct.partial_cmp(&a.cpu_pct).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| b.mem.cmp(&a.mem))
            .then_with(|| a.name.cmp(&b.name))
    });
    apps
}

pub fn sleeping_count() -> usize {
    load_state().entries.len()
}

/// Puts every running process of an application to sleep (suspends it) and records them in
/// the Sleeper state file. Returns the number of processes suspended.
pub fn sleep_app(name: &str) -> Result<usize, String> {
    let lower = name.to_ascii_lowercase();
    if is_skipped_name(&lower) {
        return Err(format!("{name} is a protected system process."));
    }
    let own_pid = std::process::id();
    let gm_pids: HashSet<u32> = gamemode::current_state()
        .map(|state| state.suspended.iter().map(|s| s.pid).collect())
        .unwrap_or_default();
    let Ok(mut sys) = System::new() else {
        return Err("Could not enumerate running processes.".to_string());
    };
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let targets: Vec<(u32, String)> = sys
        .processes()
        .iter()
        .filter_map(|(pid, process)| {
            let pid = pid.as_u32();
            if pid <= 4 || pid == own_pid || gm_pids.contains(&pid) {
                return None;
            }
            let process_name = process.name().to_string_lossy().into_owned();
            if process_name.to_ascii_lowercase() != lower {
                return None;
            }
            Some((pid, process_name))
        })
        .collect();
    if targets.is_empty() {
        return Err(format!("{name} is not running."));
    }

    let mut state = load_state();
    let mut slept = 0usize;
    let mut failed = 0usize;
    for (pid, process_name) in targets {
        if state
            .entries
            .iter()
            .any(|entry| entry.pid == pid && entry.name.eq_ignore_ascii_case(&process_name))
        {
            slept += 1;
            continue;
        }
        if gamemode::suspend_process(pid) {
            state.entries.push(SleptProc {
                pid,
                name: process_name,
            });
            slept += 1;
        } else {
            failed += 1;
        }
    }
    if slept == 0 {
        return Err(format!(
            "Could not put {name} to sleep. It may be protected (run CleanBoost as administrator)."
        ));
    }
    state.ignored.retain(|entry| !entry.name.eq_ignore_ascii_case(name));
    save_state(&state)?;
    let _ = failed;
    Ok(slept)
}

/// Wakes every process of an application that Sleeper put to sleep and starts a cooldown so
/// auto-sleep does not immediately put it back to sleep.
pub fn wake_app(name: &str) -> usize {
    let mut state = load_state();
    let procs = process_names();
    let mut resumed = 0usize;
    state.entries.retain(|entry| {
        if !entry.name.eq_ignore_ascii_case(name) {
            return true;
        }
        let same = procs
            .get(&entry.pid)
            .map(|current| current.eq_ignore_ascii_case(&entry.name))
            .unwrap_or(false);
        if same && gamemode::resume_process(entry.pid) {
            resumed += 1;
        }
        false
    });
    if resumed > 0 {
        state.ignored.retain(|entry| !entry.name.eq_ignore_ascii_case(name));
        state.ignored.push(IgnoredProc {
            name: name.to_string(),
            until: now_unix() + WAKE_COOLDOWN_SECS,
        });
    }
    let _ = save_state(&state);
    resumed
}

/// Wakes every process currently tracked by Sleeper and clears the state file.
pub fn wake_all() -> usize {
    let state = load_state();
    let procs = process_names();
    let mut resumed = 0usize;
    for entry in &state.entries {
        let same = procs
            .get(&entry.pid)
            .map(|name| name.eq_ignore_ascii_case(&entry.name))
            .unwrap_or(false);
        if same && gamemode::resume_process(entry.pid) {
            resumed += 1;
        }
    }
    let _ = fs::remove_file(state_path());
    resumed
}

/// Resumes applications that were left asleep by a previous CleanBoost session.
pub fn recover_on_startup() -> usize {
    if !state_path().exists() {
        return 0;
    }
    wake_all()
}

fn prune_state(state: &mut SleeperState) -> bool {
    let procs = process_names();
    let before = state.entries.len();
    state.entries.retain(|entry| {
        procs
            .get(&entry.pid)
            .map(|name| name.eq_ignore_ascii_case(&entry.name))
            .unwrap_or(false)
    });
    let now = now_unix();
    let ignored_before = state.ignored.len();
    state.ignored.retain(|entry| entry.until > now);
    state.entries.len() != before || state.ignored.len() != ignored_before
}

/// One automatic pass: sleeps windowless background apps that are using high resources
/// (and medium resources when enabled in the settings). Apps with a visible window, the
/// foreground app, the Game Mode game, system processes and recently woken apps are never
/// auto-slept.
pub fn auto_tick() -> usize {
    let config = load_config();
    let mut state = load_state();
    if prune_state(&mut state) {
        let _ = save_state(&state);
    }
    if !config.auto_sleep {
        return 0;
    }
    let now = now_unix();
    let ignored: HashSet<String> = state
        .ignored
        .iter()
        .filter(|entry| entry.until > now)
        .map(|entry| entry.name.to_ascii_lowercase())
        .collect();
    let mut actions = 0usize;
    for app in scan_usage() {
        if app.sleeping || app.has_window {
            continue;
        }
        let eligible = match app.tier {
            UsageTier::High => true,
            UsageTier::Medium => config.include_medium,
            UsageTier::Low => false,
        };
        if !eligible {
            continue;
        }
        if ignored.contains(&app.name.to_ascii_lowercase()) {
            continue;
        }
        if sleep_app(&app.name).is_ok() {
            actions += 1;
        }
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_tiers_classify_cpu_memory_and_disk() {
        assert_eq!(classify(0.5, 100 * 1024 * 1024, 0), UsageTier::Low);
        assert_eq!(classify(5.0, 100 * 1024 * 1024, 0), UsageTier::Medium);
        assert_eq!(classify(0.0, 400 * 1024 * 1024, 0), UsageTier::Medium);
        assert_eq!(classify(0.0, 0, 2 * 1024 * 1024), UsageTier::Medium);
        assert_eq!(classify(20.0, 100 * 1024 * 1024, 0), UsageTier::High);
        assert_eq!(classify(0.0, 1200 * 1024 * 1024, 0), UsageTier::High);
        assert_eq!(classify(0.0, 0, 8 * 1024 * 1024), UsageTier::High);
    }

    #[test]
    fn system_names_and_paths_are_skipped() {
        assert!(is_skipped_name("svchost.exe"));
        assert!(is_skipped_name("explorer.exe"));
        assert!(!is_skipped_name("chrome.exe"));
        let windows_exe = PathBuf::from(r"C:\Windows\System32\notepad.exe");
        assert!(is_system_exe(Some(windows_exe.as_path())));
        let app_exe = PathBuf::from(r"C:\Program Files\App\app.exe");
        assert!(!is_system_exe(Some(app_exe.as_path())));
        assert!(is_system_exe(None));
    }

    #[test]
    fn config_defaults_to_safe_manual_mode() {
        let config = SleeperConfig::default();
        assert!(!config.auto_sleep);
        assert!(!config.include_medium);
        let parsed: SleeperConfig = serde_json::from_str("{}").unwrap();
        assert!(!parsed.auto_sleep);
        assert!(!parsed.include_medium);
        let parsed: SleeperConfig =
            serde_json::from_str(r#"{"auto_sleep": true, "include_medium": true}"#).unwrap();
        assert!(parsed.auto_sleep);
        assert!(parsed.include_medium);
    }

    #[test]
    fn tier_ordering_prefers_high_then_running() {
        assert!(UsageTier::High.rank() < UsageTier::Medium.rank());
        assert!(UsageTier::Medium.rank() < UsageTier::Low.rank());
    }
}
