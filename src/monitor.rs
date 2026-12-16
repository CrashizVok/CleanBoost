// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use sysinfo::{Disks, Networks, ProcessesToUpdate, System};

#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub pid: u32,
    pub name: String,
    pub name_lower: String,
    pub cpu: f32,
    pub mem: u64,
    pub disk_bps: u64,
    pub exe: Option<PathBuf>,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub cpu_total: f32,
    pub cpu_count: usize,
    pub mem_total: u64,
    pub mem_used: u64,
    pub mem_available: u64,
    pub disk_total: u64,
    pub disk_free: u64,
    pub net_rx_bps: u64,
    pub net_tx_bps: u64,
    pub process_count: usize,
    pub uptime_secs: u64,
    pub processes: Vec<ProcInfo>,
}

pub struct MonitorHandle {
    pub latest: Arc<Mutex<Option<Snapshot>>>,
    pub active: Arc<AtomicBool>,
}

pub fn spawn(ctx: eframe::egui::Context) -> MonitorHandle {
    let latest: Arc<Mutex<Option<Snapshot>>> = Arc::new(Mutex::new(None));
    let active = Arc::new(AtomicBool::new(false));

    let latest_thread = Arc::clone(&latest);
    let active_thread = Arc::clone(&active);

    let _ = thread::Builder::new()
        .name("cleanboost-monitor".into())
        .spawn(move || sampler_loop(&ctx, &latest_thread, &active_thread));

    MonitorHandle { latest, active }
}

fn sampler_loop(
    ctx: &eframe::egui::Context,
    latest: &Arc<Mutex<Option<Snapshot>>>,
    active: &Arc<AtomicBool>,
) {
    let mut sys = loop {
        match System::new() {
            Ok(system) => break system,
            Err(_) => thread::sleep(Duration::from_millis(500)),
        }
    };
    let mut networks: Option<Networks> = Networks::new_with_refreshed_list().ok();
    let mut disks: Option<Disks> = Disks::new_with_refreshed_list().ok();
    let mut warmed_up = false;
    let mut last_sample = Instant::now();

    loop {
        if !active.load(Ordering::Relaxed) {
            warmed_up = false;
            thread::sleep(Duration::from_millis(150));
            continue;
        }

        if !warmed_up {
            // First refresh after becoming active: primes the counter deltas.
            sys.refresh_cpu_usage();
            sys.refresh_memory();
            sys.refresh_processes(ProcessesToUpdate::All, true);
            if let Some(networks) = &mut networks {
                networks.refresh(true);
            }
            if let Some(disks) = &mut disks {
                disks.refresh(true);
            }
            thread::sleep(Duration::from_millis(500));
            last_sample = Instant::now();
            warmed_up = true;
        }

        sys.refresh_cpu_usage();
        sys.refresh_memory();
        sys.refresh_processes(ProcessesToUpdate::All, true);
        if let Some(networks) = &mut networks {
            networks.refresh(true);
        }
        if let Some(disks) = &mut disks {
            disks.refresh(true);
        }

        let elapsed = last_sample.elapsed().as_secs_f64().max(0.05);
        last_sample = Instant::now();

        let cpu_count = sys.cpus().len().max(1);
        let mut processes = Vec::with_capacity(sys.processes().len());
        for (pid, process) in sys.processes() {
            let disk_usage = process.disk_usage();
            let disk_bps = ((disk_usage.read_bytes.saturating_add(disk_usage.written_bytes)) as f64
                / elapsed) as u64;
            let cpu = (process.cpu_usage() / cpu_count as f32).clamp(0.0, 100.0);
            let name = process.name().to_string_lossy().into_owned();
            let name_lower = name.to_lowercase();
            processes.push(ProcInfo {
                pid: pid.as_u32(),
                name,
                name_lower,
                cpu,
                mem: process.memory(),
                disk_bps,
                exe: process.exe().map(|path| path.to_path_buf()),
            });
        }

        let mut net_rx = 0u64;
        let mut net_tx = 0u64;
        if let Some(networks) = &networks {
            for (_, data) in networks.iter() {
                net_rx = net_rx.saturating_add(data.received());
                net_tx = net_tx.saturating_add(data.transmitted());
            }
        }

        let mut disk_total = 0u64;
        let mut disk_free = 0u64;
        if let Some(disks) = &disks {
            for disk in disks.iter() {
                disk_total = disk_total.saturating_add(disk.total_space());
                disk_free = disk_free.saturating_add(disk.available_space());
            }
        }

        let snapshot = Snapshot {
            cpu_total: sys.global_cpu_usage(),
            cpu_count,
            mem_total: sys.total_memory(),
            mem_used: sys.used_memory(),
            mem_available: sys.available_memory(),
            disk_total,
            disk_free,
            net_rx_bps: (net_rx as f64 / elapsed) as u64,
            net_tx_bps: (net_tx as f64 / elapsed) as u64,
            process_count: processes.len(),
            uptime_secs: System::uptime().unwrap_or(0),
            processes,
        };

        if let Ok(mut slot) = latest.lock() {
            *slot = Some(snapshot);
        }
        ctx.request_repaint();

        // Sleep ~1 s, but wake up quickly when the tab/window gets hidden.
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(100));
            if !active.load(Ordering::Relaxed) {
                warmed_up = false;
                break;
            }
        }
    }
}
