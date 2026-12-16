// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::ffi::c_void;
use std::thread;
use std::time::Duration;

use sysinfo::{ProcessesToUpdate, System};
use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
    SE_PROF_SINGLE_PROCESS_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
};

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtSetSystemInformation(
        system_information_class: u32,
        system_information: *mut c_void,
        system_information_length: u32,
    ) -> i32;
}

const SYSTEM_MEMORY_LIST_INFORMATION: u32 = 0x50;
const MEMORY_EMPTY_WORKING_SETS: u32 = 2;
const MEMORY_PURGE_STANDBY_LIST: u32 = 4;

/// Processes we never trim: system critical ones and the shell (to avoid UI hiccups).
const SKIP_PROCESSES: &[&str] = &[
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
];

#[derive(Debug, Clone, Default)]
pub struct MemOptResult {
    pub before_used: u64,
    pub after_used: u64,
    pub trimmed_ok: usize,
    pub trimmed_attempted: usize,
    pub standby_purged: bool,
    pub system_working_sets_emptied: bool,
    pub privilege_enabled: bool,
    pub errors: Vec<String>,
}

impl MemOptResult {
    /// Bytes of physical memory freed (negative if usage went up during the operation).
    pub fn freed(&self) -> i64 {
        self.before_used as i64 - self.after_used as i64
    }
}

pub fn optimize_memory() -> MemOptResult {
    optimize_memory_excluding(&[])
}

/// Like `optimize_memory`, but never trims processes whose names are in `extra_skip`
/// (case-insensitive), for example the game process while Game Mode is active.
pub fn optimize_memory_excluding(extra_skip: &[String]) -> MemOptResult {
    let mut result = MemOptResult::default();
    result.before_used = used_physical_memory();
    result.privilege_enabled = unsafe { enable_privilege() };

    let Ok(mut sys) = System::new() else {
        result
            .errors
            .push("Could not enumerate running processes.".to_string());
        return result;
    };
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let own_pid = std::process::id();

    for (pid, process) in sys.processes() {
        let pid = pid.as_u32();
        if pid <= 4 || pid == own_pid {
            continue;
        }
        let name = process.name().to_string_lossy().to_ascii_lowercase();
        if SKIP_PROCESSES.contains(&name.as_str())
            || extra_skip.iter().any(|skip| skip.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        result.trimmed_attempted += 1;
        if trim_process(pid) {
            result.trimmed_ok += 1;
        }
    }

    let (working_sets, standby) = purge_memory_lists();
    result.system_working_sets_emptied = working_sets;
    result.standby_purged = standby;

    // Give Windows a moment to update its accounting.
    thread::sleep(Duration::from_millis(350));
    result.after_used = used_physical_memory();

    if result.before_used == 0 || result.after_used == 0 {
        result
            .errors
            .push("Could not read physical memory statistics.".to_string());
    }

    result
}

/// Returns (total physical memory, used physical memory) in bytes.
pub fn memory_status() -> (u64, u64) {
    unsafe {
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if GlobalMemoryStatusEx(&mut status).is_ok() {
            (
                status.ullTotalPhys,
                status.ullTotalPhys.saturating_sub(status.ullAvailPhys),
            )
        } else {
            (0, 0)
        }
    }
}

fn used_physical_memory() -> u64 {
    unsafe {
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        match GlobalMemoryStatusEx(&mut status) {
            Ok(()) => status.ullTotalPhys.saturating_sub(status.ullAvailPhys),
            Err(_) => 0,
        }
    }
}

/// Enables SeProfileSingleProcessPrivilege on our own token (we run elevated already).
unsafe fn enable_privilege() -> bool {
    unsafe {
        let mut token = HANDLE::default();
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
        if LookupPrivilegeValueW(None, SE_PROF_SINGLE_PROCESS_NAME, &mut luid).is_ok() {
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

fn trim_process(pid: u32) -> bool {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA, false, pid)
            .or_else(|_| {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA,
                    false,
                    pid,
                )
            });
        let Ok(handle) = handle else {
            return false;
        };
        let ok = EmptyWorkingSet(handle).is_ok();
        let _ = CloseHandle(handle);
        ok
    }
}

/// Returns (system_working_sets_emptied, standby_list_purged).
fn purge_memory_lists() -> (bool, bool) {
    unsafe {
        let mut empty_working_sets = MEMORY_EMPTY_WORKING_SETS;
        let working_sets = NtSetSystemInformation(
            SYSTEM_MEMORY_LIST_INFORMATION,
            (&mut empty_working_sets as *mut u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        ) >= 0;

        let mut purge_standby = MEMORY_PURGE_STANDBY_LIST;
        let standby = NtSetSystemInformation(
            SYSTEM_MEMORY_LIST_INFORMATION,
            (&mut purge_standby as *mut u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        ) >= 0;

        (working_sets, standby)
    }
}
