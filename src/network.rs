// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::ffi::{c_void, CStr};
use std::fs;
use std::net::{Ipv4Addr, ToSocketAddrs};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use windows::core::{PSTR, PWSTR};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho, GAA_FLAG_INCLUDE_GATEWAYS,
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_MULTICAST, GET_ADAPTERS_ADDRESSES_FLAGS, ICMP_ECHO_REPLY,
    IF_TYPE_IEEE80211, IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH,
    IP_ADAPTER_DNS_SERVER_ADDRESS_XP, IP_ADAPTER_GATEWAY_ADDRESS_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR, SOCKADDR_IN};
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE};
use winreg::RegKey;

use crate::util::app_data_dir;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ERROR_BUFFER_OVERFLOW: u32 = 111;

#[derive(Clone, Debug)]
pub struct AdapterInfo {
    pub name: String,
    pub description: String,
    pub ipv4: Vec<String>,
    pub gateway: Option<String>,
    pub dns: Vec<String>,
    /// True when the adapter uses manually configured (static) DNS servers.
    pub dns_is_static: bool,
    pub is_wireless: bool,
    /// Interface GUID as used by the Tcpip registry keys (empty when unknown).
    pub guid: String,
}

#[derive(Clone, Debug, Default)]
pub struct NetworkStatus {
    pub adapters: Vec<AdapterInfo>,
}

impl NetworkStatus {
    pub fn gateway(&self) -> Option<Ipv4Addr> {
        for adapter in &self.adapters {
            if let Some(gw) = &adapter.gateway {
                if let Ok(addr) = gw.parse::<Ipv4Addr>() {
                    return Some(addr);
                }
            }
        }
        None
    }

    /// Returns the adapter matching a saved priority key (GUID or name).
    pub fn adapter_for(&self, priority: Option<&str>) -> Option<&AdapterInfo> {
        let key = priority?;
        self.adapters
            .iter()
            .find(|adapter| adapter.guid == key || adapter.name == key)
    }

    /// Gateway of the priority adapter, falling back to the first adapter with a gateway.
    pub fn gateway_for(&self, priority: Option<&str>) -> Option<Ipv4Addr> {
        if let Some(adapter) = self.adapter_for(priority) {
            if let Some(gw) = adapter.gateway.as_ref().and_then(|gw| gw.parse::<Ipv4Addr>().ok()) {
                return Some(gw);
            }
        }
        self.gateway()
    }
}

/// Saved choice of which adapter network tweaks focus on.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct PriorityAdapter {
    pub name: String,
    pub guid: String,
}

pub fn priority_adapter_path() -> PathBuf {
    app_data_dir().join("network_priority.json")
}

pub fn load_priority_adapter() -> Option<PriorityAdapter> {
    let data = fs::read(priority_adapter_path()).ok()?;
    let priority: PriorityAdapter = serde_json::from_slice(&data).ok()?;
    if priority.name.trim().is_empty() && priority.guid.trim().is_empty() {
        None
    } else {
        Some(priority)
    }
}

pub fn save_priority_adapter(priority: &PriorityAdapter) -> Result<(), String> {
    let path = priority_adapter_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Could not create settings folder: {err}"))?;
    }
    let data = serde_json::to_vec_pretty(priority).map_err(|err| err.to_string())?;
    fs::write(&path, data).map_err(|err| format!("Could not save the priority adapter: {err}"))
}

/// Picks the adapters an optimization should touch: only the prioritized one when a
/// priority key is given, otherwise every active adapter.
fn focused_adapters<'a>(
    adapters: &'a [AdapterInfo],
    priority: Option<&str>,
) -> Result<Vec<&'a AdapterInfo>, String> {
    match priority {
        None => Ok(adapters.iter().collect()),
        Some(key) => {
            let adapter = adapters
                .iter()
                .find(|adapter| adapter.guid == key || adapter.name == key)
                .ok_or_else(|| {
                    "The priority adapter is not active. Refresh the list and select it again."
                        .to_string()
                })?;
            Ok(vec![adapter])
        }
    }
}

// ------------------------------------------------------------------ helpers

fn run_command(program: &str, args: &[&str]) -> Result<String, String> {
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

unsafe fn pwstr_to_string(ptr: PWSTR) -> String {
    if ptr.0.is_null() {
        return String::new();
    }
    unsafe {
        let mut len = 0usize;
        while *ptr.0.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr.0, len))
    }
}

unsafe fn pstr_to_string(ptr: PSTR) -> String {
    if ptr.0.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr.0 as *const i8) }
        .to_string_lossy()
        .into_owned()
}

unsafe fn sockaddr_ipv4(addr: *const SOCKADDR) -> Option<Ipv4Addr> {
    if addr.is_null() {
        return None;
    }
    let sin = unsafe { &*(addr as *const SOCKADDR_IN) };
    if sin.sin_family != AF_INET {
        return None;
    }
    Some(Ipv4Addr::from(u32::from_be(unsafe {
        sin.sin_addr.S_un.S_addr
    })))
}

fn dns_is_static(adapter_guid: &str) -> bool {
    if adapter_guid.is_empty() {
        return false;
    }
    let path = format!(
        r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\{adapter_guid}"
    );
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(&path, KEY_READ)
        .ok()
        .and_then(|key| key.get_value::<String, _>("NameServer").ok())
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

// ------------------------------------------------------------------ status

/// Reads all active IPv4 adapters with their addresses, gateways and DNS servers.
pub fn get_status() -> Result<NetworkStatus, String> {
    let flags = GET_ADAPTERS_ADDRESSES_FLAGS(
        GAA_FLAG_INCLUDE_GATEWAYS.0 | GAA_FLAG_SKIP_ANYCAST.0 | GAA_FLAG_SKIP_MULTICAST.0,
    );

    let mut buffer: Vec<u8> = Vec::new();
    let mut size: u32 = 16 * 1024;
    let mut success = false;

    for _ in 0..6 {
        buffer.clear();
        buffer.resize(size as usize, 0);
        let ret = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()),
                &mut size,
            )
        };
        if ret == 0 {
            success = true;
            break;
        }
        if ret == ERROR_BUFFER_OVERFLOW {
            if (size as usize) <= buffer.len() {
                size = (buffer.len() as u32).saturating_mul(2);
            }
            continue;
        }
        return Err(format!("GetAdaptersAddresses failed (error {ret})"));
    }
    if !success {
        return Err("Could not read the network adapter list.".to_string());
    }

    let mut adapters: Vec<AdapterInfo> = Vec::new();
    let mut current = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    unsafe {
        while !current.is_null() {
            let adapter = &*current;
            let next = adapter.Next;

            if adapter.OperStatus == IfOperStatusUp && adapter.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
                let mut ipv4 = Vec::new();
                let mut unicast = adapter.FirstUnicastAddress;
                while !unicast.is_null() {
                    let entry = &*unicast;
                    if let Some(addr) = sockaddr_ipv4(entry.Address.lpSockaddr) {
                        if !addr.is_loopback() && !addr.is_link_local() {
                            let text = addr.to_string();
                            if !ipv4.contains(&text) {
                                ipv4.push(text);
                            }
                        }
                    }
                    unicast = entry.Next;
                }

                if !ipv4.is_empty() {
                    let mut gateway = None;
                    let mut gw_entry = adapter.FirstGatewayAddress;
                    while !gw_entry.is_null() {
                        let entry: &IP_ADAPTER_GATEWAY_ADDRESS_LH = &*gw_entry;
                        if let Some(addr) = sockaddr_ipv4(entry.Address.lpSockaddr) {
                            if !addr.is_unspecified() {
                                gateway = Some(addr.to_string());
                                break;
                            }
                        }
                        gw_entry = entry.Next;
                    }

                    let mut dns = Vec::new();
                    let mut dns_entry = adapter.FirstDnsServerAddress;
                    while !dns_entry.is_null() {
                        let entry: &IP_ADAPTER_DNS_SERVER_ADDRESS_XP = &*dns_entry;
                        if let Some(addr) = sockaddr_ipv4(entry.Address.lpSockaddr) {
                            let text = addr.to_string();
                            if !dns.contains(&text) {
                                dns.push(text);
                            }
                        }
                        dns_entry = entry.Next;
                    }

                    let name = pwstr_to_string(adapter.FriendlyName);
                    if !name.is_empty() {
                        let description = pwstr_to_string(adapter.Description);
                        let guid = pstr_to_string(adapter.AdapterName);
                        adapters.push(AdapterInfo {
                            name,
                            description,
                            ipv4,
                            gateway,
                            dns,
                            dns_is_static: dns_is_static(&guid),
                            is_wireless: adapter.IfType == IF_TYPE_IEEE80211,
                            guid,
                        });
                    }
                }
            }

            current = next;
        }
    }

    // Prefer adapters that have a default gateway, then sort by name for stable UI.
    adapters.sort_by(|a, b| {
        b.gateway
            .is_some()
            .cmp(&a.gateway.is_some())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(NetworkStatus { adapters })
}

// ------------------------------------------------------------------ repairs

pub fn flush_dns() -> Result<(), String> {
    run_command("ipconfig", &["/flushdns"]).map(|_| ())
}

pub fn clear_arp() -> Result<(), String> {
    run_command("netsh", &["interface", "ip", "delete", "arpcache"]).map(|_| ())
}

/// Flushes the DNS resolver cache and clears the ARP cache. Safe and instant.
pub fn quick_repair() -> Result<String, String> {
    let dns = flush_dns();
    let arp = clear_arp();
    match (dns, arp) {
        (Ok(()), Ok(())) => Ok("DNS cache flushed and ARP cache cleared.".to_string()),
        (Err(err), Ok(())) => Err(format!("ARP cache cleared, but the DNS flush failed: {err}")),
        (Ok(()), Err(err)) => Err(format!("DNS cache flushed, but clearing the ARP cache failed: {err}")),
        (Err(dns_err), Err(arp_err)) => {
            Err(format!("DNS flush failed: {dns_err}; ARP cache clear failed: {arp_err}"))
        }
    }
}

pub fn reset_winsock() -> Result<(), String> {
    run_command("netsh", &["winsock", "reset"]).map(|_| ())
}

pub fn reset_tcpip() -> Result<(), String> {
    run_command("netsh", &["int", "ip", "reset"]).map(|_| ())
}

pub fn renew_dhcp() -> Result<(), String> {
    run_command("ipconfig", &["/renew"]).map(|_| ())
}

/// Disables and re-enables the given adapters. Always tries to re-enable what it disabled.
pub fn restart_adapters(names: &[String]) -> Result<usize, String> {
    if names.is_empty() {
        return Err("No active network adapter found.".to_string());
    }
    let mut disabled: Vec<&String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    for name in names {
        let name_arg = format!("name={name}");
        match run_command(
            "netsh",
            &["interface", "set", "interface", &name_arg, "admin=disable"],
        ) {
            Ok(_) => disabled.push(name),
            Err(err) => errors.push(format!("{name}: could not disable ({err})")),
        }
    }

    if !disabled.is_empty() {
        thread::sleep(Duration::from_millis(1200));
    }
    for name in &disabled {
        let name_arg = format!("name={name}");
        if let Err(err) = run_command(
            "netsh",
            &["interface", "set", "interface", &name_arg, "admin=enable"],
        ) {
            errors.push(format!("{name}: could not re-enable ({err})"));
        }
    }

    if errors.is_empty() {
        Ok(disabled.len())
    } else {
        Err(errors.join("; "))
    }
}

// ------------------------------------------------------------------ DNS presets

#[derive(Clone, Copy, Debug)]
pub struct DnsPreset {
    pub name: &'static str,
    pub primary: &'static str,
    pub secondary: &'static str,
    pub note: &'static str,
}

pub const DNS_PRESETS: &[DnsPreset] = &[
    DnsPreset {
        name: "Cloudflare",
        primary: "1.1.1.1",
        secondary: "1.0.0.1",
        note: "Fast, privacy-focused resolver",
    },
    DnsPreset {
        name: "Google",
        primary: "8.8.8.8",
        secondary: "8.8.4.4",
        note: "Reliable global resolver",
    },
    DnsPreset {
        name: "OpenDNS",
        primary: "208.67.222.222",
        secondary: "208.67.220.220",
        note: "Family/filtering-friendly resolver",
    },
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DnsBackupEntry {
    pub adapter: String,
    pub was_static: bool,
    pub servers: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct DnsBackup {
    pub entries: Vec<DnsBackupEntry>,
}

pub fn dns_backup_path() -> PathBuf {
    app_data_dir().join("network_dns_backup.json")
}

pub fn has_dns_backup() -> bool {
    dns_backup_path().exists()
}

pub fn apply_dns_preset(preset: &DnsPreset, priority: Option<&str>) -> Result<String, String> {
    let status = get_status()?;
    if status.adapters.is_empty() {
        return Err("No active IPv4 network adapter found.".to_string());
    }
    let targets = focused_adapters(&status.adapters, priority)?;

    let backup_path = dns_backup_path();
    if !backup_path.exists() {
        let backup = DnsBackup {
            entries: status
                .adapters
                .iter()
                .map(|adapter| DnsBackupEntry {
                    adapter: adapter.name.clone(),
                    was_static: adapter.dns_is_static,
                    servers: adapter.dns.clone(),
                })
                .collect(),
        };
        if let Some(parent) = backup_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("Could not create settings folder: {err}"))?;
        }
        let data = serde_json::to_vec_pretty(&backup).map_err(|err| err.to_string())?;
        fs::write(&backup_path, data)
            .map_err(|err| format!("Could not save the original DNS settings: {err}"))?;
    }

    let mut applied = 0usize;
    let mut errors: Vec<String> = Vec::new();

    for adapter in &targets {
        let name_arg = format!("name={}", adapter.name);
        let address_arg = format!("address={}", preset.primary);
        let primary = run_command(
            "netsh",
            &[
                "interface",
                "ipv4",
                "set",
                "dns",
                &name_arg,
                "source=static",
                &address_arg,
                "register=primary",
                "validate=no",
            ],
        );
        match primary {
            Ok(_) => {
                let secondary_arg = format!("address={}", preset.secondary);
                let _ = run_command(
                    "netsh",
                    &[
                        "interface",
                        "ipv4",
                        "add",
                        "dns",
                        &name_arg,
                        &secondary_arg,
                        "index=2",
                        "validate=no",
                    ],
                );
                applied += 1;
            }
            Err(err) => errors.push(format!("{}: {err}", adapter.name)),
        }
    }

    let _ = flush_dns();

    if applied == 0 {
        return Err(if errors.is_empty() {
            "Could not change the DNS settings.".to_string()
        } else {
            errors.join("; ")
        });
    }
    let target_desc = if targets.len() == 1 {
        targets[0].name.clone()
    } else {
        format!("{applied} adapter(s)")
    };
    if errors.is_empty() {
        Ok(format!(
            "DNS set to {} ({}, {}) on {target_desc}. Original settings saved - use Restore Original DNS to undo.",
            preset.name, preset.primary, preset.secondary
        ))
    } else {
        Ok(format!(
            "DNS set to {} on {target_desc}, but some changes failed: {}",
            preset.name,
            errors.join("; ")
        ))
    }
}

pub fn restore_dns_backup() -> Result<String, String> {
    let path = dns_backup_path();
    let data = fs::read(&path)
        .map_err(|_| "No saved DNS settings to restore.".to_string())?;
    let backup: DnsBackup =
        serde_json::from_slice(&data).map_err(|err| format!("Invalid DNS backup: {err}"))?;

    let mut restored = 0usize;
    let mut errors: Vec<String> = Vec::new();

    for entry in &backup.entries {
        let name_arg = format!("name={}", entry.adapter);
        let result: Result<(), String> = if entry.was_static && !entry.servers.is_empty() {
            let first_address = format!("address={}", entry.servers[0]);
            let first = run_command(
                "netsh",
                &[
                    "interface",
                    "ipv4",
                    "set",
                    "dns",
                    &name_arg,
                    "source=static",
                    &first_address,
                    "register=primary",
                    "validate=no",
                ],
            )
            .map(|_| ());
            match first {
                Ok(()) => {
                    for (idx, server) in entry.servers.iter().enumerate().skip(1) {
                        let address_arg = format!("address={server}");
                        let index_arg = format!("index={}", idx + 1);
                        let _ = run_command(
                            "netsh",
                            &[
                                "interface",
                                "ipv4",
                                "add",
                                "dns",
                                &name_arg,
                                &address_arg,
                                &index_arg,
                                "validate=no",
                            ],
                        );
                    }
                    Ok(())
                }
                Err(err) => Err(err),
            }
        } else {
            run_command(
                "netsh",
                &["interface", "ipv4", "set", "dns", &name_arg, "source=dhcp"],
            )
            .map(|_| ())
        };

        match result {
            Ok(()) => restored += 1,
            Err(err) => errors.push(format!("{}: {err}", entry.adapter)),
        }
    }

    let _ = flush_dns();

    if restored == 0 {
        return Err(if errors.is_empty() {
            "Could not restore the DNS settings.".to_string()
        } else {
            errors.join("; ")
        });
    }
    if errors.is_empty() {
        let _ = fs::remove_file(&path);
        Ok("Original DNS settings restored.".to_string())
    } else {
        Ok(format!(
            "Original DNS restored on {restored} adapter(s), but some failed: {}",
            errors.join("; ")
        ))
    }
}

// ------------------------------------------------------------------ gaming latency tweaks

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct RegBackup {
    pub existed: bool,
    pub value: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GamingTweakEntry {
    pub adapter: String,
    pub guid: String,
    pub ack_frequency: RegBackup,
    pub tcp_nodelay: RegBackup,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct GamingTweakBackup {
    pub entries: Vec<GamingTweakEntry>,
}

pub fn gaming_backup_path() -> PathBuf {
    app_data_dir().join("network_gaming_backup.json")
}

pub fn has_gaming_backup() -> bool {
    gaming_backup_path().exists()
}

fn tcpip_interface_key(guid: &str) -> String {
    format!(r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\{guid}")
}

fn read_hklm_dword(path: &str, name: &str) -> Option<u32> {
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(path, KEY_READ)
        .ok()?
        .get_value::<u32, _>(name)
        .ok()
}

fn write_hklm_dword(path: &str, name: &str, value: u32) -> Result<(), String> {
    let key = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(path, KEY_SET_VALUE)
        .map_err(|err| format!("{name}: {err}"))?;
    key.set_value(name, &value)
        .map_err(|err| format!("{name}: {err}"))
}

fn delete_hklm_value(path: &str, name: &str) {
    if let Ok(key) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(path, KEY_SET_VALUE)
    {
        let _ = key.delete_value(name);
    }
}

/// Disables TCP delayed ACK and Nagle's algorithm on the priority adapter, or on every
/// active adapter when no priority is selected (`TcpAckFrequency=1`, `TCPNoDelay=1`).
/// Reversible via the saved backup.
pub fn apply_gaming_tweaks(priority: Option<&str>) -> Result<String, String> {
    let backup_path = gaming_backup_path();
    if backup_path.exists() {
        return Err("Gaming latency tweaks are already applied. Restore them first.".to_string());
    }
    let status = get_status()?;
    let active: Vec<&AdapterInfo> = status
        .adapters
        .iter()
        .filter(|adapter| !adapter.guid.is_empty())
        .collect();
    if active.is_empty() {
        return Err("No active IPv4 network adapter found.".to_string());
    }
    let active: Vec<&AdapterInfo> = match priority {
        None => active,
        Some(key) => {
            let picked = focused_adapters(&status.adapters, Some(key))?
                .into_iter()
                .filter(|adapter| !adapter.guid.is_empty())
                .collect::<Vec<_>>();
            if picked.is_empty() {
                return Err("The priority adapter has no usable TCP/IP interface.".to_string());
            }
            picked
        }
    };

    let mut entries: Vec<GamingTweakEntry> = Vec::new();
    for adapter in &active {
        let path = tcpip_interface_key(&adapter.guid);
        let ack = read_hklm_dword(&path, "TcpAckFrequency");
        let nodelay = read_hklm_dword(&path, "TCPNoDelay");
        entries.push(GamingTweakEntry {
            adapter: adapter.name.clone(),
            guid: adapter.guid.clone(),
            ack_frequency: RegBackup {
                existed: ack.is_some(),
                value: ack.unwrap_or(2),
            },
            tcp_nodelay: RegBackup {
                existed: nodelay.is_some(),
                value: nodelay.unwrap_or(0),
            },
        });
    }

    let backup = GamingTweakBackup { entries };
    if let Some(parent) = backup_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Could not create settings folder: {err}"))?;
    }
    let data = serde_json::to_vec_pretty(&backup).map_err(|err| err.to_string())?;
    fs::write(&backup_path, data)
        .map_err(|err| format!("Could not save the original TCP settings: {err}"))?;

    let mut applied = 0usize;
    let mut errors: Vec<String> = Vec::new();
    for entry in &backup.entries {
        let path = tcpip_interface_key(&entry.guid);
        let ack = write_hklm_dword(&path, "TcpAckFrequency", 1);
        let nodelay = write_hklm_dword(&path, "TCPNoDelay", 1);
        match (ack, nodelay) {
            (Ok(()), Ok(())) => applied += 1,
            (ack, nodelay) => {
                if let Err(err) = ack {
                    errors.push(format!("{}: {err}", entry.adapter));
                }
                if let Err(err) = nodelay {
                    errors.push(format!("{}: {err}", entry.adapter));
                }
            }
        }
    }

    if applied == 0 {
        let _ = fs::remove_file(&backup_path);
        return Err(if errors.is_empty() {
            "Could not change the TCP settings.".to_string()
        } else {
            errors.join("; ")
        });
    }
    let names: Vec<&str> = active.iter().map(|adapter| adapter.name.as_str()).collect();
    let mut message = format!(
        "Gaming latency tweaks applied to {}: TcpAckFrequency=1 and TCPNoDelay=1. Restart your game or Windows to use them.",
        names.join(", ")
    );
    if !errors.is_empty() {
        message.push_str(&format!(" Some changes failed: {}", errors.join("; ")));
    }
    Ok(message)
}

pub fn restore_gaming_tweaks() -> Result<String, String> {
    let backup_path = gaming_backup_path();
    let data =
        fs::read(&backup_path).map_err(|_| "No saved gaming tweaks to restore.".to_string())?;
    let backup: GamingTweakBackup = serde_json::from_slice(&data)
        .map_err(|err| format!("Invalid gaming tweak backup: {err}"))?;

    let mut restored = 0usize;
    let mut errors: Vec<String> = Vec::new();
    for entry in &backup.entries {
        let path = tcpip_interface_key(&entry.guid);
        let mut ok = true;
        for (name, prev) in [
            ("TcpAckFrequency", &entry.ack_frequency),
            ("TCPNoDelay", &entry.tcp_nodelay),
        ] {
            let result = if prev.existed {
                write_hklm_dword(&path, name, prev.value)
            } else {
                delete_hklm_value(&path, name);
                Ok(())
            };
            if let Err(err) = result {
                ok = false;
                errors.push(format!("{}: {err}", entry.adapter));
            }
        }
        if ok {
            restored += 1;
        }
    }

    if restored > 0 {
        let _ = fs::remove_file(&backup_path);
    }
    if restored == 0 {
        return Err(if errors.is_empty() {
            "Could not restore the TCP settings.".to_string()
        } else {
            errors.join("; ")
        });
    }
    if errors.is_empty() {
        Ok("Gaming latency tweaks removed. Restart your game or Windows to apply.".to_string())
    } else {
        Ok(format!(
            "Tweaks removed from {restored} adapter(s); some failed: {}",
            errors.join("; ")
        ))
    }
}

// ------------------------------------------------------------------ experimental tweaks

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ExtraTweakBackup {
    pub disabled_components: RegBackup,
    pub throttling_index: RegBackup,
    pub system_responsiveness: RegBackup,
}

const TCPIP6_KEY_PATH: &str = r"SYSTEM\CurrentControlSet\Services\Tcpip6\Parameters";
const SYSTEM_PROFILE_KEY_PATH: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile";

pub fn extra_backup_path() -> PathBuf {
    app_data_dir().join("network_extra_backup.json")
}

pub fn has_extra_backup() -> bool {
    extra_backup_path().exists()
}

pub fn apply_extra_tweaks() -> Result<String, String> {
    let backup_path = extra_backup_path();
    if backup_path.exists() {
        return Err("Experimental network tweaks are already applied. Restore them first.".to_string());
    }
    let disabled = read_hklm_dword(TCPIP6_KEY_PATH, "DisabledComponents");
    let throttling = read_hklm_dword(SYSTEM_PROFILE_KEY_PATH, "NetworkThrottlingIndex");
    let responsiveness = read_hklm_dword(SYSTEM_PROFILE_KEY_PATH, "SystemResponsiveness");
    let backup = ExtraTweakBackup {
        disabled_components: RegBackup {
            existed: disabled.is_some(),
            value: disabled.unwrap_or(0),
        },
        throttling_index: RegBackup {
            existed: throttling.is_some(),
            value: throttling.unwrap_or(10),
        },
        system_responsiveness: RegBackup {
            existed: responsiveness.is_some(),
            value: responsiveness.unwrap_or(20),
        },
    };
    if let Some(parent) = backup_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Could not create settings folder: {err}"))?;
    }
    let data = serde_json::to_vec_pretty(&backup).map_err(|err| err.to_string())?;
    fs::write(&backup_path, data)
        .map_err(|err| format!("Could not save the original settings: {err}"))?;

    let mut errors: Vec<String> = Vec::new();
    let writes: [(&str, &str, u32); 3] = [
        // Prefer IPv4 over IPv6 (documented by Microsoft).
        (TCPIP6_KEY_PATH, "DisabledComponents", 0x20),
        (SYSTEM_PROFILE_KEY_PATH, "NetworkThrottlingIndex", 0xFFFF_FFFF),
        (SYSTEM_PROFILE_KEY_PATH, "SystemResponsiveness", 10),
    ];
    let mut applied = 0usize;
    for (path, name, value) in writes {
        match write_hklm_dword(path, name, value) {
            Ok(()) => applied += 1,
            Err(err) => errors.push(err),
        }
    }
    if applied == 0 {
        let _ = fs::remove_file(&backup_path);
        return Err(if errors.is_empty() {
            "Could not change the network settings.".to_string()
        } else {
            errors.join("; ")
        });
    }
    let mut message = "Experimental tweaks applied: prefer IPv4, network throttling disabled, multimedia network reservation lowered to 10. Restart Windows to apply.".to_string();
    if !errors.is_empty() {
        message.push_str(&format!(" Some changes failed: {}", errors.join("; ")));
    }
    Ok(message)
}

pub fn restore_extra_tweaks() -> Result<String, String> {
    let backup_path = extra_backup_path();
    let data = fs::read(&backup_path)
        .map_err(|_| "No saved experimental tweaks to restore.".to_string())?;
    let backup: ExtraTweakBackup = serde_json::from_slice(&data)
        .map_err(|err| format!("Invalid backup file: {err}"))?;
    let entries: [(&str, &str, &RegBackup); 3] = [
        (TCPIP6_KEY_PATH, "DisabledComponents", &backup.disabled_components),
        (SYSTEM_PROFILE_KEY_PATH, "NetworkThrottlingIndex", &backup.throttling_index),
        (SYSTEM_PROFILE_KEY_PATH, "SystemResponsiveness", &backup.system_responsiveness),
    ];
    let mut errors: Vec<String> = Vec::new();
    for (path, name, prev) in entries {
        let result = if prev.existed {
            write_hklm_dword(path, name, prev.value)
        } else {
            delete_hklm_value(path, name);
            Ok(())
        };
        if let Err(err) = result {
            errors.push(format!("{name}: {err}"));
        }
    }
    let _ = fs::remove_file(&backup_path);
    if errors.is_empty() {
        Ok("Experimental network tweaks restored. Restart Windows to apply.".to_string())
    } else {
        Err(format!("Some settings could not be restored: {}", errors.join("; ")))
    }
}

// ------------------------------------------------------------------ ping / jitter

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    Good,
    Fair,
    Poor,
}

impl Quality {
    pub fn label(self) -> &'static str {
        match self {
            Quality::Good => "Good",
            Quality::Fair => "Fair",
            Quality::Poor => "Poor",
        }
    }
}

#[derive(Clone, Debug)]
pub struct PingTarget {
    pub label: String,
    pub host: String,
    pub addr: Ipv4Addr,
}

#[derive(Clone, Debug, Default)]
pub struct PingStats {
    pub label: String,
    pub host: String,
    pub received: u32,
    pub loss_pct: f32,
    pub min_ms: f64,
    pub avg_ms: f64,
    pub max_ms: f64,
    pub jitter_ms: f64,
}

impl PingStats {
    pub fn quality(&self) -> Quality {
        if self.received == 0
            || self.loss_pct >= 2.0
            || self.avg_ms >= 100.0
            || self.jitter_ms >= 30.0
        {
            Quality::Poor
        } else if self.loss_pct > 0.0 || self.avg_ms >= 50.0 || self.jitter_ms >= 15.0 {
            Quality::Fair
        } else {
            Quality::Good
        }
    }
}

fn summarize(sent: u32, rtts: &[f64]) -> (u32, f32, f64, f64, f64, f64) {
    let received = rtts.len() as u32;
    let loss_pct = if sent > 0 {
        (sent.saturating_sub(received)) as f32 / sent as f32 * 100.0
    } else {
        0.0
    };
    if rtts.is_empty() {
        return (received, loss_pct, 0.0, 0.0, 0.0, 0.0);
    }
    let min_ms = rtts.iter().copied().fold(f64::INFINITY, f64::min);
    let max_ms = rtts.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let avg_ms = rtts.iter().sum::<f64>() / rtts.len() as f64;
    let jitter_ms = if rtts.len() >= 2 {
        rtts.windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .sum::<f64>()
            / (rtts.len() - 1) as f64
    } else {
        0.0
    };
    (received, loss_pct, min_ms, avg_ms, max_ms, jitter_ms)
}

/// Sends `count` ICMP echo requests to `target`. Blocking - call from a worker thread.
pub fn ping_target(target: &PingTarget, count: u32, interval: Duration, timeout_ms: u32) -> PingStats {
    let mut stats = PingStats {
        label: target.label.clone(),
        host: target.host.clone(),
        ..Default::default()
    };
    let mut rtts: Vec<f64> = Vec::new();

    #[repr(align(8))]
    struct AlignedReply([u8; 512]);

    unsafe {
        let Ok(handle) = IcmpCreateFile() else {
            return stats;
        };
        let destination = u32::from_be_bytes(target.addr.octets());
        let request = [0x42u8; 32];
        let mut reply_buffer = AlignedReply([0u8; 512]);

        for i in 0..count {
            let sent = IcmpSendEcho(
                handle,
                destination,
                request.as_ptr().cast::<c_void>(),
                request.len() as u16,
                None,
                reply_buffer.0.as_mut_ptr().cast::<c_void>(),
                reply_buffer.0.len() as u32,
                timeout_ms,
            );
            if sent > 0 {
                let reply = &*(reply_buffer.0.as_ptr() as *const ICMP_ECHO_REPLY);
                if reply.Status == 0 {
                    rtts.push(reply.RoundTripTime as f64);
                }
            }
            if i + 1 < count {
                thread::sleep(interval);
            }
        }
        let _ = IcmpCloseHandle(handle);
    }

    let (received, loss_pct, min_ms, avg_ms, max_ms, jitter_ms) = summarize(count, &rtts);
    stats.received = received;
    stats.loss_pct = loss_pct;
    stats.min_ms = min_ms;
    stats.avg_ms = avg_ms;
    stats.max_ms = max_ms;
    stats.jitter_ms = jitter_ms;
    stats
}

/// Sends `count` ICMP echo requests and returns the round-trip time in ms per ping
/// (`None` when a reply was lost).
pub fn ping_collect(
    target: &PingTarget,
    count: u32,
    interval: Duration,
    timeout_ms: u32,
) -> Vec<Option<f64>> {
    #[repr(align(8))]
    struct AlignedReply([u8; 512]);

    let mut out: Vec<Option<f64>> = Vec::with_capacity(count as usize);
    unsafe {
        let Ok(handle) = IcmpCreateFile() else {
            return vec![None; count as usize];
        };
        let destination = u32::from_be_bytes(target.addr.octets());
        let request = [0x42u8; 32];
        let mut reply_buffer = AlignedReply([0u8; 512]);
        for i in 0..count {
            let sent = IcmpSendEcho(
                handle,
                destination,
                request.as_ptr().cast::<c_void>(),
                request.len() as u16,
                None,
                reply_buffer.0.as_mut_ptr().cast::<c_void>(),
                reply_buffer.0.len() as u32,
                timeout_ms,
            );
            if sent > 0 {
                let reply = &*(reply_buffer.0.as_ptr() as *const ICMP_ECHO_REPLY);
                if reply.Status == 0 {
                    out.push(Some(reply.RoundTripTime as f64));
                } else {
                    out.push(None);
                }
            } else {
                out.push(None);
            }
            if i + 1 < count {
                thread::sleep(interval);
            }
        }
        let _ = IcmpCloseHandle(handle);
    }
    out
}

/// Resolves an IPv4 address or hostname typed by the user.
pub fn resolve_host(input: &str) -> Result<Ipv4Addr, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Enter a hostname or IPv4 address first.".to_string());
    }
    if let Ok(addr) = trimmed.parse::<Ipv4Addr>() {
        return Ok(addr);
    }
    let host = trimmed
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .split('/')
        .next()
        .unwrap_or(trimmed)
        .split(':')
        .next()
        .unwrap_or(trimmed);
    if host.is_empty() {
        return Err("Enter a valid hostname or IPv4 address.".to_string());
    }
    let addrs = (host, 0u16)
        .to_socket_addrs()
        .map_err(|err| format!("Could not resolve {host}: {err}"))?;
    for addr in addrs {
        if let std::net::IpAddr::V4(v4) = addr.ip() {
            return Ok(v4);
        }
    }
    Err(format!("No IPv4 address found for {host}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_computes_loss_range_and_jitter() {
        let (received, loss, min, avg, max, jitter) = summarize(6, &[10.0, 12.0, 11.0, 15.0]);
        assert_eq!(received, 4);
        assert!((loss - 33.3333).abs() < 0.01);
        assert_eq!(min, 10.0);
        assert_eq!(max, 15.0);
        assert!((avg - 12.0).abs() < 0.001);
        assert!((jitter - (2.0 + 1.0 + 4.0) / 3.0).abs() < 0.001);
    }

    #[test]
    fn summarize_handles_total_loss() {
        let (received, loss, min, avg, max, jitter) = summarize(6, &[]);
        assert_eq!(received, 0);
        assert_eq!(loss, 100.0);
        assert_eq!((min, avg, max, jitter), (0.0, 0.0, 0.0, 0.0));
    }

    #[test]
    fn quality_thresholds() {
        let mut stats = PingStats { received: 6, avg_ms: 20.0, jitter_ms: 3.0, ..Default::default() };
        assert_eq!(stats.quality(), Quality::Good);
        stats.jitter_ms = 20.0;
        assert_eq!(stats.quality(), Quality::Fair);
        stats.loss_pct = 5.0;
        assert_eq!(stats.quality(), Quality::Poor);
        stats.loss_pct = 0.0;
        stats.received = 0;
        assert_eq!(stats.quality(), Quality::Poor);
    }

    #[test]
    fn resolve_host_accepts_ip_literals_and_rejects_empty() {
        assert_eq!(resolve_host("1.1.1.1").unwrap(), Ipv4Addr::new(1, 1, 1, 1));
        assert!(resolve_host("   ").is_err());
    }

    #[test]
    fn presets_are_unique() {
        let mut names: Vec<&str> = DNS_PRESETS.iter().map(|p| p.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), DNS_PRESETS.len());
    }

    #[test]
    fn pings_localhost() {
        let target = PingTarget {
            label: "Loopback".to_string(),
            host: "127.0.0.1".to_string(),
            addr: Ipv4Addr::LOCALHOST,
        };
        let stats = ping_target(&target, 4, Duration::from_millis(80), 1000);
        assert!(stats.received >= 1, "no ICMP reply from loopback");
        assert!(stats.loss_pct < 100.0);
        if stats.received > 0 {
            assert!(stats.avg_ms < 100.0);
        }
    }
}
