// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use sysinfo::{ProcessesToUpdate, System};
use windows::Win32::Foundation::{CloseHandle, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetPriorityClass, OpenProcess, OpenProcessToken, SetPriorityClass,
    HIGH_PRIORITY_CLASS, PROCESS_CREATION_FLAGS, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_INFORMATION, PROCESS_SUSPEND_RESUME,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SPI_GETUIEFFECTS,
    SPI_SETCLIENTAREAANIMATION, SPI_SETUIEFFECTS, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE,
    SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE};
use winreg::RegKey;

use crate::memopt;
use crate::util::{app_data_dir, now_unix};

static ENGINE_LOCK: Mutex<()> = Mutex::new(());

fn engine_lock() -> MutexGuard<'static, ()> {
    ENGINE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

const MEMORY_TRIM_INTERVAL_SECS: u64 = 60;

fn default_true() -> bool {
    true
}

/// User-customizable Game Mode profile. All options on is the "Golden standard" preset.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameModeConfig {
    #[serde(default = "default_true")]
    pub power_plan: bool,
    #[serde(default = "default_true")]
    pub visual_effects: bool,
    #[serde(default = "default_true")]
    pub game_dvr: bool,
    #[serde(default = "default_true")]
    pub background_apps: bool,
    #[serde(default = "default_true")]
    pub game_priority: bool,
    #[serde(default = "default_true")]
    pub memory_optimize: bool,
    #[serde(default = "default_true")]
    pub auto_maintain: bool,
    #[serde(default = "default_true")]
    pub periodic_memory_trim: bool,
}

impl Default for GameModeConfig {
    fn default() -> Self {
        Self::golden_standard()
    }
}

impl GameModeConfig {
    pub const fn golden_standard() -> Self {
        Self {
            power_plan: true,
            visual_effects: true,
            game_dvr: true,
            background_apps: true,
            game_priority: true,
            memory_optimize: true,
            auto_maintain: true,
            periodic_memory_trim: true,
        }
    }

    pub fn is_golden_standard(&self) -> bool {
        *self == Self::golden_standard()
    }
}

pub fn config_path() -> PathBuf {
    app_data_dir().join("gamemode_config.json")
}

pub fn load_config() -> GameModeConfig {
    fs::read(config_path())
        .ok()
        .and_then(|data| serde_json::from_slice::<GameModeConfig>(&data).ok())
        .unwrap_or_default()
}

pub fn save_config(config: &GameModeConfig) -> Result<(), String> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Could not create settings folder: {err}"))?;
    }
    let data = serde_json::to_vec_pretty(config).map_err(|err| err.to_string())?;
    fs::write(&path, data).map_err(|err| format!("Could not save the Game Mode profile: {err}"))
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtSuspendProcess(process_handle: *mut c_void) -> i32;
    fn NtResumeProcess(process_handle: *mut c_void) -> i32;
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const POWER_HIGH_GUID: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";

/// Background apps that are suspended while Game Mode is on (resumed when it is turned off).
const SUSPEND_TARGETS: &[&str] = &[
    "onedrive.exe",
    "ms-teams.exe",
    "teams.exe",
    "yourphone.exe",
    "phoneexperiencehost.exe",
    "skype.exe",
    "dropbox.exe",
    "googledrivefs.exe",
    "widgets.exe",
    "copilot.exe",
    "searchindexer.exe",
];

/// A background app that Game Mode knows how to pause.
#[derive(Clone, Debug)]
pub struct BgApp {
    pub pid: u32,
    pub name: String,
    pub exe: Option<PathBuf>,
    pub suspended: bool,
}

/// Lists known background apps that are running right now (suspended or not).
pub fn background_apps() -> Vec<BgApp> {
    let state = read_state().unwrap_or_default();
    let Ok(mut sys) = System::new() else {
        return Vec::new();
    };
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let mut apps: Vec<BgApp> = sys
        .processes()
        .iter()
        .filter_map(|(pid, process)| {
            let name = process.name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            if !SUSPEND_TARGETS.contains(&lower.as_str()) {
                return None;
            }
            let pid = pid.as_u32();
            let suspended = state
                .suspended
                .iter()
                .any(|s| s.pid == pid && s.name.eq_ignore_ascii_case(&name));
            Some(BgApp {
                pid,
                name,
                exe: process.exe().map(|path| path.to_path_buf()),
                suspended,
            })
        })
        .collect();
    apps.sort_by(|a, b| {
        b.suspended
            .cmp(&a.suspended)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    apps
}

fn enable_debug_privilege() -> bool {
    unsafe {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
        .is_err()
        {
            return false;
        }
        let mut luid = LUID::default();
        let mut ok = false;
        if LookupPrivilegeValueW(None, windows::core::w!("SeDebugPrivilege"), &mut luid).is_ok() {
            let privileges = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: SE_PRIVILEGE_ENABLED,
                }],
            };
            if AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None).is_ok() {
                ok = true;
            }
        }
        let _ = CloseHandle(token);
        ok
    }
}

const GAME_CONFIG_KEY: &str = r"System\GameConfigStore";
const GAME_DVR_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\GameDVR";

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct RegPrev {
    pub existed: bool,
    pub value: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct SuspendedProc {
    pub pid: u32,
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct PriorityChange {
    pub pid: u32,
    pub name: String,
    pub prev_class: u32,
}

/// Both the saved restore state and the summary of what Game Mode applied.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct GameModeState {
    pub power_plan_prev: Option<String>,
    pub power_plan_high: bool,
    pub ui_effects_prev: Option<u32>,
    pub cli_anim_prev: Option<u32>,
    pub game_dvr_prev: Option<RegPrev>,
    pub app_capture_prev: Option<RegPrev>,
    pub suspended: Vec<SuspendedProc>,
    pub priorities: Vec<PriorityChange>,
    pub requested_game: Option<String>,
    pub game_found: bool,
    pub memory_freed: u64,
    pub memory_trimmed: usize,
    pub standby_purged: bool,
    pub notes: Vec<String>,
    #[serde(default)]
    pub maintenance_passes: u64,
    #[serde(default)]
    pub auto_actions: u64,
    #[serde(default)]
    pub last_maintained: u64,
    #[serde(default)]
    pub last_memory_trim: u64,
}

impl GameModeState {
    pub fn visual_changed(&self) -> bool {
        self.ui_effects_prev.is_some() || self.cli_anim_prev.is_some()
    }

    pub fn dvr_changed(&self) -> bool {
        self.game_dvr_prev.is_some() || self.app_capture_prev.is_some()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RestoreReport {
    pub resumed: usize,
    pub priorities_restored: usize,
    pub power_plan_was_changed: bool,
    pub power_plan_restored: bool,
    pub visual_restored: bool,
    pub dvr_restored: bool,
    pub notes: Vec<String>,
}

pub enum GameModeOutcome {
    Enabled(GameModeState),
    Disabled(RestoreReport),
    Failed(String),
}

pub fn state_path() -> PathBuf {
    app_data_dir().join("gamemode_state.json")
}

pub fn is_active() -> bool {
    state_path().exists()
}

fn write_state(state: &GameModeState) -> Result<(), String> {
    let path = state_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Could not create settings folder: {err}"))?;
    }
    let data = serde_json::to_vec_pretty(state).map_err(|err| err.to_string())?;
    fs::write(&path, data).map_err(|err| format!("Could not save Game Mode state: {err}"))
}

fn read_state() -> Result<GameModeState, String> {
    let data = fs::read(state_path()).map_err(|err| format!("Could not read Game Mode state: {err}"))?;
    serde_json::from_slice(&data).map_err(|err| format!("Invalid Game Mode state: {err}"))
}

/// Reads the live state of the active Game Mode session (for progress/summary refresh).
pub fn current_state() -> Option<GameModeState> {
    read_state().ok()
}

// ------------------------------------------------------------------ helpers

fn run_hidden(program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|err| format!("Could not start {program}: {err}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success() {
        Ok(stdout)
    } else {
        let detail = if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else if !stdout.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            format!("{program} exited with {}", output.status)
        };
        Err(detail)
    }
}

fn find_guid(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.len() < 36 {
        return None;
    }
    for start in 0..=bytes.len() - 36 {
        let candidate = &bytes[start..start + 36];
        let valid = candidate.iter().enumerate().all(|(i, b)| {
            if i == 8 || i == 13 || i == 18 || i == 23 {
                *b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        });
        if valid {
            return Some(String::from_utf8_lossy(candidate).to_ascii_lowercase());
        }
    }
    None
}

pub fn active_power_plan() -> Option<String> {
    let output = run_hidden("powercfg", &["/getactivescheme"]).ok()?;
    find_guid(&output)
}

pub fn power_plan_label(guid: &str) -> &'static str {
    match guid.to_ascii_lowercase().as_str() {
        "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c" => "High performance",
        "381b4222-f694-41f0-9685-ff5bb260df2e" => "Balanced",
        "a1841308-3541-4fab-bc81-f71556f20b4a" => "Power saver",
        "e9a42b02-d5df-448d-aa00-03f14749eb61" => "Ultimate Performance",
        _ => "Custom or other",
    }
}

pub fn visual_effects_enabled() -> Option<bool> {
    get_spi(SPI_GETUIEFFECTS).map(|value| value != 0)
}

fn set_power_plan(guid: &str) -> Result<(), String> {
    run_hidden("powercfg", &["/setactive", guid]).map(|_| ())
}

fn get_spi(action: SYSTEM_PARAMETERS_INFO_ACTION) -> Option<u32> {
    let mut value: i32 = 0;
    let result = unsafe {
        SystemParametersInfoW(
            action,
            0,
            Some((&mut value as *mut i32).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    result.ok().map(|_| value as u32)
}

fn set_spi(action: SYSTEM_PARAMETERS_INFO_ACTION, on: bool) -> bool {
    // For SPI_SETUIEFFECTS / SPI_SETCLIENTAREAANIMATION the BOOL value is passed in pvParam.
    let value = if on {
        1usize as *mut c_void
    } else {
        std::ptr::null_mut()
    };
    unsafe {
        SystemParametersInfoW(
            action,
            0,
            Some(value),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    }
    .is_ok()
}

fn read_hkcu_dword(path: &str, name: &str) -> Option<u32> {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(path, KEY_READ)
        .ok()?
        .get_value::<u32, _>(name)
        .ok()
}

fn write_hkcu_dword(path: &str, name: &str, value: u32) -> Result<(), String> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu
        .open_subkey_with_flags(path, KEY_SET_VALUE)
        .or_else(|_| hkcu.create_subkey(path).map(|(key, _)| key))
        .map_err(|err| err.to_string())?;
    key.set_value(name, &value).map_err(|err| err.to_string())
}

fn delete_hkcu_value(path: &str, name: &str) {
    if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(path, KEY_SET_VALUE) {
        let _ = key.delete_value(name);
    }
}

fn process_snapshot() -> Vec<(u32, String)> {
    let Ok(mut sys) = System::new() else {
        return Vec::new();
    };
    sys.refresh_processes(ProcessesToUpdate::All, true);
    sys.processes()
        .iter()
        .map(|(pid, process)| {
            (
                pid.as_u32(),
                process.name().to_string_lossy().into_owned(),
            )
        })
        .collect()
}

fn process_map() -> HashMap<u32, String> {
    process_snapshot().into_iter().collect()
}

fn normalize_game_process(input: &str) -> Option<String> {
    let trimmed = input.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.ends_with(".exe") {
        Some(trimmed)
    } else {
        Some(format!("{trimmed}.exe"))
    }
}

pub(crate) fn suspend_process(pid: u32) -> bool {
    unsafe {
        match OpenProcess(
            PROCESS_SUSPEND_RESUME | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        ) {
            Ok(handle) => {
                let ok = NtSuspendProcess(handle.0) >= 0;
                let _ = CloseHandle(handle);
                ok
            }
            Err(_) => false,
        }
    }
}

pub(crate) fn resume_process(pid: u32) -> bool {
    unsafe {
        match OpenProcess(
            PROCESS_SUSPEND_RESUME | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        ) {
            Ok(handle) => {
                let ok = NtResumeProcess(handle.0) >= 0;
                let _ = CloseHandle(handle);
                ok
            }
            Err(_) => false,
        }
    }
}

enum PriorityOutcome {
    Changed(u32),
    AlreadyHigh,
    Failed,
}

fn raise_priority(pid: u32) -> PriorityOutcome {
    unsafe {
        let Ok(handle) = OpenProcess(
            PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        ) else {
            return PriorityOutcome::Failed;
        };
        let prev = GetPriorityClass(handle);
        let outcome = if prev == 0 {
            PriorityOutcome::Failed
        } else if prev == HIGH_PRIORITY_CLASS.0 {
            PriorityOutcome::AlreadyHigh
        } else if SetPriorityClass(handle, HIGH_PRIORITY_CLASS).is_ok() {
            PriorityOutcome::Changed(prev)
        } else {
            PriorityOutcome::Failed
        };
        let _ = CloseHandle(handle);
        outcome
    }
}

fn restore_priority(pid: u32, prev_class: u32) -> bool {
    unsafe {
        let Ok(handle) = OpenProcess(
            PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        ) else {
            return false;
        };
        let ok = SetPriorityClass(handle, PROCESS_CREATION_FLAGS(prev_class)).is_ok();
        let _ = CloseHandle(handle);
        ok
    }
}

// ------------------------------------------------------------------ enable

fn skip_for_memory(game: Option<&str>) -> Vec<String> {
    game.map(|name| vec![name.to_string()]).unwrap_or_default()
}

pub fn enable(game_process: Option<&str>, config: &GameModeConfig) -> Result<GameModeState, String> {
    let _guard = engine_lock();
    let path = state_path();
    if path.exists() {
        return Err("Game Mode is already active.".to_string());
    }
    let now = now_unix();
    let own_pid = std::process::id();
    let requested_game = normalize_game_process(game_process.unwrap_or(""));
    let mut state = GameModeState {
        requested_game: requested_game.clone(),
        last_maintained: now,
        ..Default::default()
    };
    write_state(&state)?;
    let _ = enable_debug_privilege();

    // 1. Power plan -> High performance
    if config.power_plan {
        match active_power_plan() {
            Some(current) if current == POWER_HIGH_GUID => {
                state.power_plan_high = true;
            }
            Some(current) => match set_power_plan(POWER_HIGH_GUID) {
                Ok(()) => {
                    state.power_plan_high = true;
                    state.power_plan_prev = Some(current);
                }
                Err(err) => state
                    .notes
                    .push(format!("Power plan could not be changed: {err}")),
            },
            None => state
                .notes
                .push("Could not read the current power plan.".to_string()),
        }
    }
    let _ = write_state(&state);

    // 2. Visual effects and window animations off
    if config.visual_effects {
        if let Some(prev) = get_spi(SPI_GETUIEFFECTS) {
            if prev != 0 {
                if set_spi(SPI_SETUIEFFECTS, false) {
                    state.ui_effects_prev = Some(prev);
                } else {
                    state
                        .notes
                        .push("Visual effects could not be disabled.".to_string());
                }
            }
        } else {
            state
                .notes
                .push("Could not read the visual effects setting.".to_string());
        }
        if let Some(prev) = get_spi(SPI_GETCLIENTAREAANIMATION) {
            if prev != 0 {
                if set_spi(SPI_SETCLIENTAREAANIMATION, false) {
                    state.cli_anim_prev = Some(prev);
                } else {
                    state
                        .notes
                        .push("Window animations could not be disabled.".to_string());
                }
            }
        }
    }
    let _ = write_state(&state);

    // 3. Game DVR / background recording off
    if config.game_dvr {
        match read_hkcu_dword(GAME_CONFIG_KEY, "GameDVR_Enabled") {
            Some(0) => {}
            prev_value => {
                let prev = RegPrev {
                    existed: prev_value.is_some(),
                    value: prev_value.unwrap_or(0),
                };
                match write_hkcu_dword(GAME_CONFIG_KEY, "GameDVR_Enabled", 0) {
                    Ok(()) => state.game_dvr_prev = Some(prev),
                    Err(err) => state
                        .notes
                        .push(format!("Game DVR setting could not be changed: {err}")),
                }
            }
        }
        match read_hkcu_dword(GAME_DVR_KEY, "AppCaptureEnabled") {
            Some(0) => {}
            prev_value => {
                let prev = RegPrev {
                    existed: prev_value.is_some(),
                    value: prev_value.unwrap_or(0),
                };
                match write_hkcu_dword(GAME_DVR_KEY, "AppCaptureEnabled", 0) {
                    Ok(()) => state.app_capture_prev = Some(prev),
                    Err(err) => state
                        .notes
                        .push(format!("Background recording setting could not be changed: {err}")),
                }
            }
        }
    }
    let _ = write_state(&state);

    // 4. Raise priority of the optional game process(es)
    if config.game_priority {
        if let Some(target) = requested_game.as_deref() {
            let mut failed = 0usize;
            for (pid, name) in process_snapshot() {
                if pid == own_pid || name.to_ascii_lowercase() != target {
                    continue;
                }
                match raise_priority(pid) {
                    PriorityOutcome::Changed(prev) => {
                        state.game_found = true;
                        state.priorities.push(PriorityChange {
                            pid,
                            name,
                            prev_class: prev,
                        });
                    }
                    PriorityOutcome::AlreadyHigh => {
                        state.game_found = true;
                    }
                    PriorityOutcome::Failed => failed += 1,
                }
            }
            if failed > 0 {
                state.notes.push(format!(
                    "{failed} matching game process(es) could not be raised (protected or access denied)."
                ));
            }
        }
    }
    let _ = write_state(&state);

    // 5. Suspend known background apps
    if config.background_apps {
        let mut targets: Vec<(u32, String)> = process_snapshot()
            .into_iter()
            .filter(|(pid, name)| {
                *pid != own_pid && SUSPEND_TARGETS.contains(&name.to_ascii_lowercase().as_str())
            })
            .collect();
        targets.sort_by_key(|(pid, _)| *pid);
        for (pid, name) in targets {
            if suspend_process(pid) {
                state.suspended.push(SuspendedProc { pid, name });
            }
        }
    }
    let _ = write_state(&state);

    // 6. Memory optimization (trim working sets + purge standby list)
    if config.memory_optimize {
        let mem = memopt::optimize_memory_excluding(&skip_for_memory(requested_game.as_deref()));
        state.memory_trimmed = mem.trimmed_ok;
        state.standby_purged = mem.standby_purged;
        let freed = mem.freed();
        if freed > 0 {
            state.memory_freed = freed as u64;
        } else if freed < 0 {
            state.notes.push(format!(
                "Memory in use went up by {} MB during optimization.",
                (-freed) / (1024 * 1024)
            ));
        }
        state.last_memory_trim = now_unix();
    }

    state.last_maintained = now_unix();
    if let Err(err) = write_state(&state) {
        // Never leave unrecorded changes behind: revert and report the failure.
        let _ = revert(&state);
        let _ = fs::remove_file(state_path());
        return Err(format!("{err}. All changes were rolled back."));
    }

    Ok(state)
}

// ------------------------------------------------------------------ disable / recover

pub fn disable() -> Result<RestoreReport, String> {
    let _guard = engine_lock();
    let state = read_state()?;
    let report = revert(&state);
    let _ = fs::remove_file(state_path());
    Ok(report)
}

/// Reverts a Game Mode session that was left behind by a crash or forced exit.
pub fn recover_on_startup() -> Option<Result<RestoreReport, String>> {
    let _guard = engine_lock();
    let path = state_path();
    if !path.exists() {
        return None;
    }
    let result = match read_state() {
        Ok(state) => Ok(revert(&state)),
        Err(err) => Err(err),
    };
    let _ = fs::remove_file(&path);
    Some(result)
}

/// One automatic maintenance pass while Game Mode is active. Re-applies the enabled
/// optimizations that were reverted (power plan, visual effects, Game DVR), suspends newly
/// started background apps, raises the game process priority when the game starts or
/// restarts, and trims memory every 60 seconds. Returns the number of actions taken.
pub fn maintain_if_active() -> Option<usize> {
    let _guard = engine_lock();
    if !state_path().exists() {
        return None;
    }
    let Ok(mut state) = read_state() else {
        return None;
    };
    let config = load_config();
    if !config.auto_maintain {
        return Some(0);
    }

    let now = now_unix();
    let own_pid = std::process::id();
    let procs = process_snapshot();
    let proc_map: HashMap<u32, String> = procs.iter().cloned().collect();
    let mut actions: u64 = 0;
    let _ = enable_debug_privilege();

    // Forget processes that have exited so the restore list stays clean.
    state.suspended.retain(|suspended| {
        proc_map
            .get(&suspended.pid)
            .map(|name| name.eq_ignore_ascii_case(&suspended.name))
            .unwrap_or(false)
    });
    state.priorities.retain(|change| {
        proc_map
            .get(&change.pid)
            .map(|name| name.eq_ignore_ascii_case(&change.name))
            .unwrap_or(false)
    });

    if config.power_plan {
        match active_power_plan() {
            Some(current) if current == POWER_HIGH_GUID => {}
            Some(_) => {
                if set_power_plan(POWER_HIGH_GUID).is_ok() {
                    state.power_plan_high = true;
                    actions += 1;
                }
            }
            None => {}
        }
    }

    if config.visual_effects {
        if get_spi(SPI_GETUIEFFECTS).map(|value| value != 0).unwrap_or(false)
            && set_spi(SPI_SETUIEFFECTS, false)
        {
            actions += 1;
        }
        if get_spi(SPI_GETCLIENTAREAANIMATION)
            .map(|value| value != 0)
            .unwrap_or(false)
            && set_spi(SPI_SETCLIENTAREAANIMATION, false)
        {
            actions += 1;
        }
    }

    if config.game_dvr {
        if read_hkcu_dword(GAME_CONFIG_KEY, "GameDVR_Enabled") != Some(0)
            && write_hkcu_dword(GAME_CONFIG_KEY, "GameDVR_Enabled", 0).is_ok()
        {
            actions += 1;
        }
        if read_hkcu_dword(GAME_DVR_KEY, "AppCaptureEnabled") != Some(0)
            && write_hkcu_dword(GAME_DVR_KEY, "AppCaptureEnabled", 0).is_ok()
        {
            actions += 1;
        }
    }

    if config.game_priority {
        if let Some(target) = state.requested_game.clone() {
            for (pid, name) in &procs {
                if *pid == own_pid || name.to_ascii_lowercase() != target {
                    continue;
                }
                if state
                    .priorities
                    .iter()
                    .any(|change| change.pid == *pid && change.name.eq_ignore_ascii_case(name))
                {
                    state.game_found = true;
                    continue;
                }
                match raise_priority(*pid) {
                    PriorityOutcome::Changed(prev) => {
                        state.game_found = true;
                        state.priorities.push(PriorityChange {
                            pid: *pid,
                            name: name.clone(),
                            prev_class: prev,
                        });
                        actions += 1;
                    }
                    PriorityOutcome::AlreadyHigh => {
                        state.game_found = true;
                    }
                    PriorityOutcome::Failed => {}
                }
            }
        }
    }

    if config.background_apps {
        for (pid, name) in &procs {
            if *pid == own_pid || !SUSPEND_TARGETS.contains(&name.to_ascii_lowercase().as_str()) {
                continue;
            }
            if state
                .suspended
                .iter()
                .any(|suspended| suspended.pid == *pid && suspended.name.eq_ignore_ascii_case(name))
            {
                continue;
            }
            if suspend_process(*pid) {
                state.suspended.push(SuspendedProc {
                    pid: *pid,
                    name: name.clone(),
                });
                actions += 1;
            }
        }
    }

    if config.memory_optimize
        && config.periodic_memory_trim
        && now.saturating_sub(state.last_memory_trim) >= MEMORY_TRIM_INTERVAL_SECS
    {
        let mem = memopt::optimize_memory_excluding(&skip_for_memory(state.requested_game.as_deref()));
        state.memory_trimmed = mem.trimmed_ok;
        state.standby_purged = mem.standby_purged;
        let freed = mem.freed();
        if freed > 0 {
            state.memory_freed = state.memory_freed.saturating_add(freed as u64);
        }
        state.last_memory_trim = now;
        actions += 1;
    }

    if actions > 0 {
        state.auto_actions = state.auto_actions.saturating_add(actions);
    }
    state.maintenance_passes = state.maintenance_passes.saturating_add(1);
    state.last_maintained = now;
    let _ = write_state(&state);
    Some(actions as usize)
}

fn revert(state: &GameModeState) -> RestoreReport {
    let mut report = RestoreReport::default();
    let _ = enable_debug_privilege();
    let procs = process_map();

    // 1. Restore process priorities
    for change in &state.priorities {
        let name_matches = procs
            .get(&change.pid)
            .map(|current| current.eq_ignore_ascii_case(&change.name))
            .unwrap_or(false);
        if !name_matches {
            continue;
        }
        if restore_priority(change.pid, change.prev_class) {
            report.priorities_restored += 1;
        } else {
            report
                .notes
                .push(format!("Could not restore the priority of {}.", change.name));
        }
    }

    // 2. Resume suspended processes (only if the PID still belongs to the same program)
    for suspended in &state.suspended {
        let name_matches = procs
            .get(&suspended.pid)
            .map(|current| current.eq_ignore_ascii_case(&suspended.name))
            .unwrap_or(false);
        if !name_matches {
            continue;
        }
        if resume_process(suspended.pid) {
            report.resumed += 1;
        } else {
            report
                .notes
                .push(format!("Could not resume {}.", suspended.name));
        }
    }

    // 3. Restore Game DVR registry values
    let mut dvr_touched = false;
    for (path, name, prev) in [
        (GAME_CONFIG_KEY, "GameDVR_Enabled", &state.game_dvr_prev),
        (GAME_DVR_KEY, "AppCaptureEnabled", &state.app_capture_prev),
    ] {
        if let Some(prev) = prev {
            dvr_touched = true;
            let result = if prev.existed {
                write_hkcu_dword(path, name, prev.value)
            } else {
                delete_hkcu_value(path, name);
                Ok(())
            };
            if let Err(err) = result {
                report.notes.push(format!("Could not restore {name}: {err}"));
            }
        }
    }
    report.dvr_restored = dvr_touched;

    // 4. Restore window animations / visual effects
    if let Some(prev) = state.cli_anim_prev {
        if set_spi(SPI_SETCLIENTAREAANIMATION, prev != 0) {
            report.visual_restored = true;
        } else {
            report
                .notes
                .push("Could not restore window animations.".to_string());
        }
    }
    if let Some(prev) = state.ui_effects_prev {
        if set_spi(SPI_SETUIEFFECTS, prev != 0) {
            report.visual_restored = true;
        } else {
            report
                .notes
                .push("Could not restore visual effects.".to_string());
        }
    }

    // 5. Restore the previous power plan
    if let Some(prev) = &state.power_plan_prev {
        report.power_plan_was_changed = true;
        match set_power_plan(prev) {
            Ok(()) => report.power_plan_restored = true,
            Err(err) => report
                .notes
                .push(format!("Could not restore the previous power plan: {err}")),
        }
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_guid_in_localized_powercfg_output() {
        let text = "Power Scheme GUID: 381b4222-f694-41f0-9685-ff5bb260df2e  (Balanced)\r\n";
        assert_eq!(
            find_guid(text).as_deref(),
            Some("381b4222-f694-41f0-9685-ff5bb260df2e")
        );
        let braced = "Aktív séma GUID: {8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c} (Teljesítmény)";
        assert_eq!(
            find_guid(braced).as_deref(),
            Some(POWER_HIGH_GUID)
        );
    }

    #[test]
    fn rejects_text_without_guid() {
        assert!(find_guid("no guid here").is_none());
        assert!(find_guid("12345678-1234-1234-1234-12345678901").is_none());
    }

    #[test]
    fn normalizes_game_process_names() {
        assert_eq!(normalize_game_process("  CS2 ").as_deref(), Some("cs2.exe"));
        assert_eq!(
            normalize_game_process("cs2.EXE").as_deref(),
            Some("cs2.exe")
        );
        assert_eq!(normalize_game_process("   "), None);
    }

    #[test]
    fn golden_standard_config_is_all_on_and_detects_custom() {
        let golden = GameModeConfig::golden_standard();
        assert!(golden.is_golden_standard());
        assert!(golden.power_plan && golden.visual_effects && golden.game_dvr);
        assert!(golden.background_apps && golden.game_priority && golden.memory_optimize);
        assert!(golden.auto_maintain && golden.periodic_memory_trim);
        let mut custom = golden.clone();
        custom.periodic_memory_trim = false;
        assert!(!custom.is_golden_standard());
        assert_eq!(GameModeConfig::default(), golden);
    }

    #[test]
    fn config_json_fills_missing_fields_as_enabled() {
        let partial = r#"{"auto_maintain": false}"#;
        let config: GameModeConfig = serde_json::from_str(partial).unwrap();
        assert!(!config.auto_maintain);
        assert!(config.power_plan);
        assert!(config.periodic_memory_trim);
        assert!(!config.is_golden_standard());
        let round: GameModeConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(round, config);
    }

    #[test]
    fn state_roundtrip_serialization() {
        let state = GameModeState {
            power_plan_prev: Some("381b4222-f694-41f0-9685-ff5bb260df2e".into()),
            power_plan_high: true,
            ui_effects_prev: Some(1),
            suspended: vec![SuspendedProc { pid: 1234, name: "OneDrive.exe".into() }],
            priorities: vec![PriorityChange { pid: 99, name: "cs2.exe".into(), prev_class: 32 }],
            memory_freed: 1024,
            ..Default::default()
        };
        let json = serde_json::to_string(&state).unwrap();
        let back: GameModeState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.suspended, state.suspended);
        assert_eq!(back.priorities.len(), 1);
        assert_eq!(back.ui_effects_prev, Some(1));
    }
}
