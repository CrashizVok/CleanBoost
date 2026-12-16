// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use sysinfo::{Disks, Networks, ProcessesToUpdate, System};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Threading::GetSystemTimes;

use crate::gamemode;
use crate::memopt;
use crate::network::{self, PingTarget};
use crate::util::{app_data_dir, format_bytes, now_unix};

pub const FPS_SECS: f32 = 5.0;
pub const TICKER_SECS: f32 = 3.0;

pub enum BenchEvent {
    Stage(String),
    PhaseDone(usize, PhaseResult),
    Finished(Result<BenchmarkReport, String>),
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct EnvSnapshot {
    pub power_plan: String,
    pub visual_effects: Option<bool>,
    pub background_apps_total: usize,
    pub background_apps_suspended: usize,
    pub mem_total: u64,
    pub mem_used: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct FpsStats {
    pub frames: u64,
    pub avg_fps: f64,
    pub avg_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub low1_fps: f64,
    pub low01_fps: f64,
    pub max_ms: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct SchedulerStats {
    pub samples: u64,
    pub avg_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub spikes: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DiskStats {
    pub write_mbps: f64,
    pub read_mbps: f64,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct NetTargetStats {
    pub label: String,
    pub host: String,
    pub sent: u32,
    pub received: u32,
    pub loss_pct: f32,
    pub avg_ms: f64,
    pub jitter_ms: f64,
    pub min_ms: f64,
    pub max_ms: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct NetStats {
    pub targets: Vec<NetTargetStats>,
    pub primary_label: String,
    pub primary_rtts_ms: Vec<f32>,
    pub dns_lookup_ms: f64,
    pub dns_ok: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct PhaseResult {
    pub label: String,
    pub env: EnvSnapshot,
    pub proc_count: u32,
    pub t_secs: Vec<f32>,
    pub cpu_pct: Vec<f32>,
    pub mem_used_bytes: Vec<f64>,
    pub net_rx_bps: Vec<f64>,
    pub net_tx_bps: Vec<f64>,
    pub disk_read_bps: Vec<f64>,
    pub disk_write_bps: Vec<f64>,
    pub cpu_avg: f64,
    pub mem_used_avg: f64,
    pub fps: FpsStats,
    pub frametimes_ms: Vec<f32>,
    pub scheduler: SchedulerStats,
    pub ticker_latency_ms: Vec<f32>,
    pub net: NetStats,
    pub disk: DiskStats,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BenchmarkReport {
    pub created: u64,
    pub phases: Vec<PhaseResult>,
    pub notes: Vec<String>,
    pub html_path: Option<String>,
    pub json_path: Option<String>,
}

// ------------------------------------------------------------------ measurement

fn cpu_times() -> Option<(u64, u64, u64)> {
    unsafe {
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_ok() {
            let ft = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
            Some((ft(idle), ft(kernel), ft(user)))
        } else {
            None
        }
    }
}

struct Sample {
    t: f32,
    cpu: f32,
    mem_used: u64,
    net_rx: f64,
    net_tx: f64,
    disk_read: f64,
    disk_write: f64,
}

fn sampler_loop(stop: Arc<AtomicBool>) -> Vec<Sample> {
    let mut samples = Vec::new();
    let start = Instant::now();
    let mut prev_cpu = cpu_times();
    let mut networks = Networks::new_with_refreshed_list().ok();
    let mut disks = Disks::new_with_refreshed_list().ok();
    let mut last = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        for _ in 0..3 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let now = Instant::now();
        let elapsed = now.duration_since(last).as_secs_f64().max(0.05);
        last = now;

        let cur_cpu = cpu_times();
        let cpu = match (prev_cpu, cur_cpu) {
            (Some((i0, k0, u0)), Some((i1, k1, u1))) => {
                let idle = i1.saturating_sub(i0);
                let total = k1.saturating_sub(k0) + u1.saturating_sub(u0);
                if total > 0 {
                    (100.0 * (1.0 - idle as f64 / total as f64)).clamp(0.0, 100.0) as f32
                } else {
                    0.0
                }
            }
            _ => 0.0,
        };
        prev_cpu = cur_cpu;

        let (_, mem_used) = memopt::memory_status();

        let mut rx = 0u64;
        let mut tx = 0u64;
        if let Some(networks) = &mut networks {
            networks.refresh(true);
            for (_, data) in networks.iter() {
                rx = rx.saturating_add(data.received());
                tx = tx.saturating_add(data.transmitted());
            }
        }
        let mut dr = 0u64;
        let mut dw = 0u64;
        if let Some(disks) = &mut disks {
            disks.refresh(true);
            for disk in disks.iter() {
                let usage = disk.usage();
                dr = dr.saturating_add(usage.read_bytes);
                dw = dw.saturating_add(usage.written_bytes);
            }
        }
        samples.push(Sample {
            t: start.elapsed().as_secs_f32(),
            cpu,
            mem_used,
            net_rx: rx as f64 / elapsed,
            net_tx: tx as f64 / elapsed,
            disk_read: dr as f64 / elapsed,
            disk_write: dw as f64 / elapsed,
        });
    }
    samples
}

fn environment_snapshot() -> EnvSnapshot {
    let (mem_total, mem_used) = memopt::memory_status();
    let apps = gamemode::background_apps();
    EnvSnapshot {
        power_plan: gamemode::active_power_plan()
            .map(|guid| gamemode::power_plan_label(&guid).to_string())
            .unwrap_or_else(|| "unknown".to_string()),
        visual_effects: gamemode::visual_effects_enabled(),
        background_apps_total: apps.len(),
        background_apps_suspended: apps.iter().filter(|a| a.suspended).count(),
        mem_total,
        mem_used,
    }
}

fn process_count() -> u32 {
    let Ok(mut sys) = System::new() else {
        return 0;
    };
    sys.refresh_processes(ProcessesToUpdate::All, true);
    sys.processes().len() as u32
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

fn percentile_f32(sorted: &[f32], fraction: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((sorted.len() - 1) as f32 * fraction).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn fps_stats_from_times(times: &[f32], elapsed_secs: f64) -> FpsStats {
    if times.is_empty() {
        return FpsStats::default();
    }
    let frames = times.len() as f64;
    let avg_ms = times.iter().map(|v| *v as f64).sum::<f64>() / frames;
    let mut sorted = times.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p95_ms = percentile_f32(&sorted, 0.95) as f64;
    let p99_ms = percentile_f32(&sorted, 0.99) as f64;
    let max_ms = *sorted.last().unwrap_or(&0.0) as f64;

    let slowest = |fraction: f64| -> f64 {
        let count = ((times.len() as f64 * fraction).ceil() as usize)
            .max(1)
            .min(times.len());
        let sum: f64 = sorted.iter().rev().take(count).map(|v| *v as f64).sum();
        (sum / count as f64).max(0.001)
    };

    FpsStats {
        frames: times.len() as u64,
        avg_fps: frames / elapsed_secs.max(1e-6),
        avg_ms,
        p95_ms,
        p99_ms,
        low1_fps: 1000.0 / slowest(0.01),
        low01_fps: 1000.0 / slowest(0.001),
        max_ms,
    }
}

/// One frame of the synthetic workload: 1280x720 pixels, four hash rounds per pixel,
/// which lands at a few milliseconds per frame on a desktop CPU (hundreds of FPS) so
/// scheduling delays and cache effects actually show up in the frame-time numbers.
fn render_frame(buffer: &mut [u32], frame: u32) {
    const W: usize = 1280;
    const H: usize = 720;
    const ROUNDS: u32 = 4;
    let frame_seed = frame.wrapping_mul(2_246_822_519);
    for y in 0..H {
        let row = y * W;
        let y_seed = (y as u32).wrapping_mul(668_265_263);
        for x in 0..W {
            let x_seed = (x as u32).wrapping_mul(374_761_393);
            let mut v = x_seed.wrapping_add(y_seed).wrapping_add(frame_seed);
            for _ in 0..ROUNDS {
                v = (v ^ (v >> 13)).wrapping_mul(1_274_126_177);
                v ^= v >> 16;
                v = v.wrapping_add(0x9E37_79B9);
            }
            buffer[row + x] = v;
        }
    }
}

/// Synthetic software renderer workload: frames are computed in a tight loop and the
/// frame times are recorded. Two warm-up frames are rendered before timing starts.
fn run_fps_workload(duration: Duration) -> (FpsStats, Vec<f32>) {
    const W: usize = 1280;
    const H: usize = 720;
    let mut buffer = vec![0u32; W * H];
    let mut acc: u32 = 0x1234_5678;

    for warm in 0..2u32 {
        render_frame(&mut buffer, warm);
        acc ^= buffer[(warm as usize * 7919) % buffer.len()];
        std::hint::black_box(&buffer);
    }

    let start = Instant::now();
    let mut frametimes: Vec<f32> = Vec::with_capacity(4096);
    let mut last = start;
    let mut frame: u32 = 0;

    while start.elapsed() < duration && frametimes.len() < 30_000 {
        frame = frame.wrapping_add(1);
        render_frame(&mut buffer, frame);
        acc ^= buffer[(frame as usize * 97) % buffer.len()];
        std::hint::black_box(&buffer);
        let now = Instant::now();
        let dt_ms = now.duration_since(last).as_secs_f32() * 1000.0;
        last = now;
        frametimes.push(dt_ms);
    }
    std::hint::black_box(acc);
    let elapsed = start.elapsed().as_secs_f64();
    (fps_stats_from_times(&frametimes, elapsed), frametimes)
}

/// Measures scheduler responsiveness: a 60 Hz ticker that sleeps most of the interval and
/// spin-waits the last 2 ms, recording how late each tick actually fires.
fn run_ticker_test(duration: Duration) -> (SchedulerStats, Vec<f32>) {
    let start = Instant::now();
    let target = Duration::from_millis(16);
    let spin_guard = Duration::from_millis(2);
    let mut next = start + target;
    let mut lateness: Vec<f32> = Vec::new();

    while start.elapsed() < duration {
        let now = Instant::now();
        if next > now + spin_guard {
            let sleep_for = (next - now) - spin_guard;
            thread::sleep(sleep_for);
        }
        while Instant::now() < next {
            std::hint::spin_loop();
        }
        let after = Instant::now();
        let late_ms = after.saturating_duration_since(next).as_secs_f32() * 1000.0;
        lateness.push(late_ms);
        next += target;
        if next < after {
            next = after + target;
        }
    }

    let mut sorted = lateness.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let stats = SchedulerStats {
        samples: lateness.len() as u64,
        avg_ms: mean(&lateness.iter().map(|v| *v as f64).collect::<Vec<_>>()),
        p95_ms: percentile_f32(&sorted, 0.95) as f64,
        p99_ms: percentile_f32(&sorted, 0.99) as f64,
        max_ms: sorted.last().copied().unwrap_or(0.0) as f64,
        spikes: lateness.iter().filter(|v| **v > 5.0).count() as u64,
    };
    (stats, lateness)
}

fn disk_microbench() -> DiskStats {
    let path = std::env::temp_dir().join(format!("cleanboost_bench_{}.tmp", std::process::id()));
    let size = 16 * 1024 * 1024usize;
    let data = vec![0xA5u8; size];
    let mb = size as f64 / (1024.0 * 1024.0);

    let write_start = Instant::now();
    let write_result = (|| -> std::io::Result<()> {
        let mut file = File::create(&path)?;
        for chunk in data.chunks(64 * 1024) {
            file.write_all(chunk)?;
        }
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = fs::remove_file(&path);
        return DiskStats {
            write_mbps: 0.0,
            read_mbps: 0.0,
            note: Some(format!("Write test failed: {err}")),
        };
    }
    let write_mbps = mb / write_start.elapsed().as_secs_f64().max(1e-6);

    let read_start = Instant::now();
    let read_result = (|| -> std::io::Result<u64> {
        let mut file = File::open(&path)?;
        let mut buffer = vec![0u8; 1024 * 1024];
        let mut total = 0u64;
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            total += read as u64;
        }
        Ok(total)
    })();
    let read_mbps = match read_result {
        Ok(_) => mb / read_start.elapsed().as_secs_f64().max(1e-6),
        Err(_) => 0.0,
    };
    let _ = fs::remove_file(&path);
    DiskStats {
        write_mbps,
        read_mbps,
        note: None,
    }
}

fn target_stats(label: &str, host: &str, samples: &[Option<f64>]) -> NetTargetStats {
    let sent = samples.len() as u32;
    let rtts: Vec<f64> = samples.iter().filter_map(|v| *v).collect();
    let received = rtts.len() as u32;
    let loss_pct = if sent > 0 {
        (sent.saturating_sub(received)) as f32 / sent as f32 * 100.0
    } else {
        0.0
    };
    let (avg_ms, min_ms, max_ms, jitter_ms) = if rtts.is_empty() {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        let avg = mean(&rtts);
        let min = rtts.iter().copied().fold(f64::INFINITY, f64::min);
        let max = rtts.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let jitter = if rtts.len() >= 2 {
            rtts.windows(2).map(|p| (p[1] - p[0]).abs()).sum::<f64>() / (rtts.len() - 1) as f64
        } else {
            0.0
        };
        (avg, min, max, jitter)
    };
    NetTargetStats {
        label: label.to_string(),
        host: host.to_string(),
        sent,
        received,
        loss_pct,
        avg_ms,
        jitter_ms,
        min_ms,
        max_ms,
    }
}

/// Cold-cache DNS latency: the resolver cache is flushed before each lookup and the
/// median of the successful lookups is reported, so a single slow/odd domain cannot
/// dominate and both phases measure the same cold-start behavior.
fn measure_dns() -> (f64, bool) {
    const HOSTS: [&str; 3] = ["www.cloudflare.com", "www.google.com", "www.microsoft.com"];
    let mut times: Vec<f64> = Vec::new();
    for host in HOSTS {
        let _ = network::flush_dns();
        let start = Instant::now();
        if network::resolve_host(host).is_ok() {
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
    }
    if times.is_empty() {
        return (0.0, false);
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    (times[times.len() / 2], true)
}

fn measure_network() -> NetStats {
    let mut targets: Vec<PingTarget> = Vec::new();
    if let Some(gateway) = network::get_status().ok().and_then(|status| status.gateway()) {
        targets.push(PingTarget {
            label: "Gateway".to_string(),
            host: gateway.to_string(),
            addr: gateway,
        });
    }
    targets.push(PingTarget {
        label: "Cloudflare".to_string(),
        host: "1.1.1.1".to_string(),
        addr: std::net::Ipv4Addr::new(1, 1, 1, 1),
    });
    targets.push(PingTarget {
        label: "Google".to_string(),
        host: "8.8.8.8".to_string(),
        addr: std::net::Ipv4Addr::new(8, 8, 8, 8),
    });

    let mut stats = Vec::new();
    let mut primary_label = String::new();
    let mut primary_rtts: Vec<f32> = Vec::new();
    for target in &targets {
        let samples = network::ping_collect(target, 10, Duration::from_millis(110), 600);
        let stat = target_stats(&target.label, &target.host, &samples);
        let rtts: Vec<f32> = samples
            .iter()
            .filter_map(|v| v.map(|ms| ms as f32))
            .collect();
        // Gateways and VPN endpoints often drop ICMP, so the primary target is the first
        // one that actually answered in this phase.
        if stat.received > 0 && primary_label.is_empty() {
            primary_label = target.label.clone();
            primary_rtts = rtts;
        }
        stats.push(stat);
    }

    let (dns_lookup_ms, dns_ok) = measure_dns();
    NetStats {
        targets: stats,
        primary_label,
        primary_rtts_ms: primary_rtts,
        dns_lookup_ms,
        dns_ok,
    }
}

fn run_phase(
    label: &str,
    emit: &mut dyn FnMut(BenchEvent),
) -> Result<PhaseResult, String> {
    emit(BenchEvent::Stage(format!("{label}: reading environment...")));
    let env = environment_snapshot();
    let proc_count = process_count();

    let stop = Arc::new(AtomicBool::new(false));
    let sampler_stop = Arc::clone(&stop);
    let sampler = thread::spawn(move || sampler_loop(sampler_stop));
    thread::sleep(Duration::from_millis(150));

    emit(BenchEvent::Stage(format!("{label}: network latency and DNS...")));
    let net = measure_network();

    emit(BenchEvent::Stage(format!("{label}: synthetic frame-rate workload..." )));
    let (fps, frametimes_ms) = run_fps_workload(Duration::from_secs_f32(FPS_SECS));

    emit(BenchEvent::Stage(format!("{label}: scheduler responsiveness...")));
    let (scheduler, ticker_latency_ms) = run_ticker_test(Duration::from_secs_f32(TICKER_SECS));

    emit(BenchEvent::Stage(format!("{label}: disk throughput...")));
    let disk = disk_microbench();

    stop.store(true, Ordering::Relaxed);
    let samples = sampler.join().unwrap_or_default();

    let mut t_secs = Vec::new();
    let mut cpu_pct = Vec::new();
    let mut mem_used_bytes = Vec::new();
    let mut net_rx_bps = Vec::new();
    let mut net_tx_bps = Vec::new();
    let mut disk_read_bps = Vec::new();
    let mut disk_write_bps = Vec::new();
    for sample in &samples {
        t_secs.push(sample.t);
        cpu_pct.push(sample.cpu);
        mem_used_bytes.push(sample.mem_used as f64);
        net_rx_bps.push(sample.net_rx);
        net_tx_bps.push(sample.net_tx);
        disk_read_bps.push(sample.disk_read);
        disk_write_bps.push(sample.disk_write);
    }
    let cpu_avg = mean(&cpu_pct.iter().map(|v| *v as f64).collect::<Vec<_>>());
    let mem_used_avg = mean(&mem_used_bytes);

    Ok(PhaseResult {
        label: label.to_string(),
        env,
        proc_count,
        t_secs,
        cpu_pct,
        mem_used_bytes,
        net_rx_bps,
        net_tx_bps,
        disk_read_bps,
        disk_write_bps,
        cpu_avg,
        mem_used_avg,
        fps,
        frametimes_ms,
        scheduler,
        ticker_latency_ms,
        net,
        disk,
        notes: Vec::new(),
    })
}

/// Runs the full two-phase benchmark. Game Mode is turned off for the first phase, enabled
/// for the second and always restored afterwards. The benchmark only measures its own
/// synthetic workload; no game process is targeted.
pub fn run<F: FnMut(BenchEvent) + Send>(mut emit: F) {
    let mut notes: Vec<String> = Vec::new();

    if gamemode::is_active() {
        emit(BenchEvent::Stage(
            "Turning off Game Mode for the baseline phase...".to_string(),
        ));
        if let Err(err) = gamemode::disable() {
            notes.push(format!(
                "Could not turn off Game Mode before the baseline: {err}"
            ));
        }
    }

    let baseline = match run_phase("Baseline (Game Mode off)", &mut emit) {
        Ok(result) => result,
        Err(err) => {
            emit(BenchEvent::Finished(Err(err)));
            return;
        }
    };
    emit(BenchEvent::PhaseDone(0, baseline.clone()));

    emit(BenchEvent::Stage(
        "Enabling Game Mode for the second phase...".to_string(),
    ));
    if let Err(err) = gamemode::enable(None, &gamemode::load_config()) {
        notes.push(format!("Game Mode could not be fully enabled: {err}"));
    }

    let second = run_phase("Game Mode on", &mut emit);

    if gamemode::is_active() {
        emit(BenchEvent::Stage("Restoring previous settings...".to_string()));
        if let Err(err) = gamemode::disable() {
            notes.push(format!(
                "Could not restore settings after the benchmark: {err}"
            ));
        }
    }

    let second = match second {
        Ok(result) => result,
        Err(err) => {
            emit(BenchEvent::Finished(Err(err)));
            return;
        }
    };
    emit(BenchEvent::PhaseDone(1, second.clone()));

    let mut report = BenchmarkReport {
        created: now_unix(),
        phases: vec![baseline, second],
        notes,
        html_path: None,
        json_path: None,
    };
    match save_report(&report) {
        Ok((html, json)) => {
            report.html_path = Some(html.to_string_lossy().into_owned());
            report.json_path = Some(json.to_string_lossy().into_owned());
        }
        Err(err) => report.notes.push(format!("Could not save the report files: {err}")),
    }
    emit(BenchEvent::Finished(Ok(report)));
}

// ------------------------------------------------------------------ report export

const REPORT_CSS: &str = r##"
:root { color-scheme: dark; }
* { box-sizing: border-box; }
body { margin: 0; background: #0b0e12; color: #dbe3ea; font: 14px/1.5 "Segoe UI", system-ui, sans-serif; }
.wrap { max-width: 980px; margin: 0 auto; padding: 34px 24px 60px; }
h1 { font-size: 26px; margin: 0 0 4px; letter-spacing: -0.01em; }
h2 { font-size: 16px; margin: 0 0 10px; padding-left: 10px; border-left: 3px solid #23c4da; letter-spacing: 0.01em; }
.meta { color: #8b98a5; font-size: 12.5px; margin-bottom: 22px; }
.meta b { color: #c7d1db; font-weight: 600; }
.card { background: #11151b; border: 1px solid #1e2630; border-radius: 12px; padding: 16px 18px; margin: 16px 0; }
table { width: 100%; border-collapse: collapse; }
th { text-align: left; color: #8b98a5; font-weight: 500; font-size: 11px; text-transform: uppercase; letter-spacing: 0.08em; padding: 6px 10px; }
td { padding: 7px 10px; border-top: 1px solid #1b222b; font-variant-numeric: tabular-nums; }
td.num, th.num { text-align: right; }
.good { color: #3fd68a; }
.bad { color: #ff6b6b; }
.flat { color: #8b98a5; }
.chart { margin: 14px 0 4px; }
.note { background: #1a1510; border: 1px solid #3a2c18; color: #e8c27a; border-radius: 8px; padding: 9px 12px; margin: 8px 0; font-size: 13px; }
.two { display: grid; grid-template-columns: minmax(0, 1fr); gap: 6px; }
svg text { font-family: "Segoe UI", system-ui, sans-serif; }
ul { margin: 6px 0 0 18px; padding: 0; color: #8b98a5; font-size: 12.5px; }
footer { color: #6b7885; font-size: 12px; margin-top: 26px; }
"##;

fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn fnum(value: f64, decimals: usize) -> String {
    format!("{:.*}", decimals, value)
}

fn fmt_axis(value: f64) -> String {
    if value.abs() >= 100.0 {
        format!("{value:.0}")
    } else if value.abs() >= 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    }
}

struct LineSeries {
    label: String,
    color: &'static str,
    points: Vec<(f32, f32)>,
}

fn downsample_max(points: &[(f32, f32)], max_points: usize) -> Vec<(f32, f32)> {
    if points.len() <= max_points || max_points == 0 {
        return points.to_vec();
    }
    let bucket = points.len().div_ceil(max_points);
    points
        .chunks(bucket)
        .map(|chunk| {
            let x = chunk.last().map(|p| p.0).unwrap_or(0.0);
            let y = chunk
                .iter()
                .map(|p| p.1)
                .fold(f32::NEG_INFINITY, f32::max);
            (x, y)
        })
        .collect()
}

fn svg_line_chart(title: &str, unit: &str, series: &[LineSeries]) -> String {
    let w = 900.0f32;
    let h = 250.0f32;
    let (ml, mr, mt, mb) = (62.0f32, 18.0f32, 34.0f32, 34.0f32);
    let pw = w - ml - mr;
    let ph = h - mt - mb;

    let mut x_max = 0.0f32;
    let mut y_max = 0.0f32;
    for s in series {
        for (x, y) in &s.points {
            x_max = x_max.max(*x);
            y_max = y_max.max(*y);
        }
    }
    if x_max <= 0.0 {
        x_max = 1.0;
    }
    if y_max <= 0.0 {
        y_max = 1.0;
    }
    let y_top = y_max * 1.15;

    let mut out = String::new();
    out.push_str(&format!(
        r##"<svg viewBox="0 0 {w} {h}" width="100%" preserveAspectRatio="xMidYMid meet" role="img" aria-label="{}">"##,
        esc(title)
    ));
    out.push_str(&format!(
        r##"<rect x="0" y="0" width="{w}" height="{h}" rx="10" fill="#0f1319"/>"##
    ));
    out.push_str(&format!(
        r##"<text x="16" y="21" fill="#e6edf3" font-size="12.5" font-weight="600">{} <tspan fill="#7f8c99" font-weight="400">({})</tspan></text>"##,
        esc(title),
        esc(unit)
    ));

    let mut lx = w - 16.0;
    for s in series.iter().rev() {
        let tw = s.label.chars().count() as f32 * 5.9 + 16.0;
        lx -= tw;
        out.push_str(&format!(
            r##"<rect x="{:.1}" y="12" width="8" height="8" rx="2" fill="{}"/>"##,
            lx, s.color
        ));
        out.push_str(&format!(
            r##"<text x="{:.1}" y="20" fill="#9aa7b4" font-size="10.5">{}</text>"##,
            lx + 12.0,
            esc(&s.label)
        ));
        lx -= 10.0;
    }

    for i in 0..=4 {
        let frac = i as f32 / 4.0;
        let y = mt + ph - ph * frac;
        let value = y_top * frac;
        out.push_str(&format!(
            r##"<line x1="{:.1}" y1="{:.1}" x2="{:.1}" y2="{:.1}" stroke="#1e2630" stroke-width="1"/>"##,
            ml,
            y,
            w - mr,
            y
        ));
        out.push_str(&format!(
            r##"<text x="{:.1}" y="{:.1}" fill="#7f8c99" font-size="10" text-anchor="end">{}</text>"##,
            ml - 8.0,
            y + 3.5,
            fmt_axis(value as f64)
        ));
    }
    for i in 0..=4 {
        let frac = i as f32 / 4.0;
        let x = ml + pw * frac;
        let value = x_max * frac;
        out.push_str(&format!(
            r##"<line x1="{:.1}" y1="{:.1}" x2="{:.1}" y2="{:.1}" stroke="#161d25" stroke-width="1"/>"##,
            x,
            mt,
            x,
            mt + ph
        ));
        out.push_str(&format!(
            r##"<text x="{:.1}" y="{:.1}" fill="#7f8c99" font-size="10" text-anchor="middle">{}</text>"##,
            x,
            h - mb + 17.0,
            fmt_axis(value as f64)
        ));
    }

    for s in series {
        if s.points.is_empty() {
            continue;
        }
        let points = downsample_max(&s.points, 600);
        if points.len() == 1 {
            let (px, py) = plot_point(points[0], ml, mt, pw, ph, x_max, y_top);
            out.push_str(&format!(
                r##"<circle cx="{px:.1}" cy="{py:.1}" r="3" fill="{}"/>"##,
                s.color
            ));
            continue;
        }
        let mut path = String::new();
        for (index, point) in points.iter().enumerate() {
            let (px, py) = plot_point(*point, ml, mt, pw, ph, x_max, y_top);
            if index > 0 {
                path.push(' ');
            }
            path.push_str(&format!("{px:.1},{py:.1}"));
        }
        out.push_str(&format!(
            r##"<polyline fill="none" stroke="{}" stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round" points="{}"/>"##,
            s.color, path
        ));
    }
    out.push_str("</svg>");
    out
}

fn plot_point(
    point: (f32, f32),
    ml: f32,
    mt: f32,
    pw: f32,
    ph: f32,
    x_max: f32,
    y_top: f32,
) -> (f32, f32) {
    let px = ml + (point.0.clamp(0.0, x_max) / x_max) * pw;
    let py = mt + ph - (point.1.clamp(0.0, y_top) / y_top) * ph;
    (px, py)
}

fn fmt_bar_value(value: f64) -> String {
    if value.abs() >= 100.0 {
        format!("{value:.0}")
    } else if value.abs() >= 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    }
}

fn svg_grouped_bars(
    title: &str,
    unit: &str,
    cats: &[(String, Vec<f64>)],
    colors: &[&'static str],
) -> String {
    let w = 900.0f32;
    let h = 250.0f32;
    let (ml, mr, mt, mb) = (62.0f32, 18.0f32, 42.0f32, 42.0f32);
    let pw = w - ml - mr;
    let ph = h - mt - mb;

    let mut max_value = 0.0f64;
    let mut series_count = 0usize;
    for (_, values) in cats {
        series_count = series_count.max(values.len());
        for value in values {
            max_value = max_value.max(*value);
        }
    }
    if max_value <= 0.0 {
        max_value = 1.0;
    }
    let y_top = max_value * 1.18;

    let mut out = String::new();
    out.push_str(&format!(
        r##"<svg viewBox="0 0 {w} {h}" width="100%" preserveAspectRatio="xMidYMid meet" role="img" aria-label="{}">"##,
        esc(title)
    ));
    out.push_str(&format!(
        r##"<rect x="0" y="0" width="{w}" height="{h}" rx="10" fill="#0f1319"/>"##
    ));
    out.push_str(&format!(
        r##"<text x="16" y="21" fill="#e6edf3" font-size="12.5" font-weight="600">{} <tspan fill="#7f8c99" font-weight="400">({})</tspan></text>"##,
        esc(title),
        esc(unit)
    ));

    for i in 0..=4 {
        let frac = i as f32 / 4.0;
        let y = mt + ph - ph * frac;
        out.push_str(&format!(
            r##"<line x1="{:.1}" y1="{:.1}" x2="{:.1}" y2="{:.1}" stroke="#1e2630" stroke-width="1"/>"##,
            ml,
            y,
            w - mr,
            y
        ));
        out.push_str(&format!(
            r##"<text x="{:.1}" y="{:.1}" fill="#7f8c99" font-size="10" text-anchor="end">{}</text>"##,
            ml - 8.0,
            y + 3.5,
            fmt_axis(y_top * frac as f64)
        ));
    }

    if !cats.is_empty() && series_count > 0 {
        let group = pw / cats.len() as f32;
        let inner = (group * 0.68).max(4.0);
        let bar_w = (inner / series_count as f32 - 2.0).max(2.0);
        let total_bars = inner;
        let base_x_offset = (group - total_bars) / 2.0;

        for (ci, (label, values)) in cats.iter().enumerate() {
            let gx = ml + group * ci as f32 + base_x_offset;
            for (si, value) in values.iter().enumerate() {
                let color = colors.get(si).copied().unwrap_or("#23c4da");
                let bh = ((value.max(0.0) / y_top) as f32 * ph).max(0.8);
                let x = gx + si as f32 * (bar_w + 2.0);
                let y = mt + ph - bh;
                out.push_str(&format!(
                    r##"<rect x="{x:.1}" y="{y:.1}" width="{bar_w:.1}" height="{bh:.1}" rx="2" fill="{color}"/>"##
                ));
                if cats.len() <= 10 {
                    out.push_str(&format!(
                        r##"<text x="{:.1}" y="{:.1}" fill="#b9c4cf" font-size="9" text-anchor="middle">{}</text>"##,
                        x + bar_w / 2.0,
                        y - 4.0,
                        fmt_bar_value(*value)
                    ));
                }
            }
            let short: String = label.chars().take(16).collect();
            out.push_str(&format!(
                r##"<text x="{:.1}" y="{:.1}" fill="#9aa7b4" font-size="10.5" text-anchor="middle">{}</text>"##,
                ml + group * (ci as f32 + 0.5),
                h - mb + 18.0,
                esc(&short)
            ));
        }
    }
    out.push_str("</svg>");
    out
}

fn line_points(xs: &[f32], ys: &[f32]) -> Vec<(f32, f32)> {
    xs.iter()
        .zip(ys.iter())
        .map(|(x, y)| (*x, *y))
        .collect()
}

fn index_points(ys: &[f32]) -> Vec<(f32, f32)> {
    ys.iter()
        .enumerate()
        .map(|(i, y)| (i as f32, *y))
        .collect()
}

fn frametime_histogram(
    base: &[f32],
    gm: &[f32],
) -> (Vec<(String, Vec<f64>)>, f64, f64) {
    let bins = 16usize;
    let all_min = base
        .iter()
        .chain(gm.iter())
        .copied()
        .filter(|v| v.is_finite())
        .fold(f32::INFINITY, f32::min);
    let all_max = base
        .iter()
        .chain(gm.iter())
        .copied()
        .filter(|v| v.is_finite())
        .fold(f32::NEG_INFINITY, f32::max);
    if !all_min.is_finite() || !all_max.is_finite() {
        return (Vec::new(), 0.0, 0.0);
    }
    let lo = all_min;
    let hi = if (all_max - lo).abs() < 0.01 {
        lo + 0.01
    } else {
        all_max
    };
    let width = (hi - lo) / bins as f32;
    let mut base_counts = vec![0.0f64; bins];
    let mut gm_counts = vec![0.0f64; bins];
    for value in base {
        let idx = (((value - lo) / width).floor() as isize).clamp(0, bins as isize - 1) as usize;
        base_counts[idx] += 1.0;
    }
    for value in gm {
        let idx = (((value - lo) / width).floor() as isize).clamp(0, bins as isize - 1) as usize;
        gm_counts[idx] += 1.0;
    }
    let cats = (0..bins)
        .map(|i| (format!("{:.1}", lo + width * i as f32), vec![base_counts[i], gm_counts[i]]))
        .collect();
    (cats, lo as f64, hi as f64)
}

pub struct DeltaRow {
    pub name: String,
    pub unit: &'static str,
    pub base: f64,
    pub gm: f64,
    pub lower_is_better: bool,
    pub decimals: usize,
    pub flat_abs: f64,
}

impl DeltaRow {
    pub fn sign(&self) -> i8 {
        verdict_sign(self.base, self.gm, self.lower_is_better, self.flat_abs)
    }

    pub fn change_text(&self) -> String {
        let diff = self.gm - self.base;
        let arrow = match self.sign() {
            1 => "better",
            -1 => "worse",
            _ => "even",
        };
        let show_pct = self.base.abs() > self.flat_abs.max(1e-9) * 2.0;
        if show_pct {
            let pct = diff / self.base.abs() * 100.0;
            format!("{:+.dec$} ({:+.1}%) {arrow}", diff, pct, dec = self.decimals)
        } else {
            format!("{:+.dec$} {arrow}", diff, dec = self.decimals)
        }
    }
}

/// First ping target that actually answered in this phase. Gateways and VPN endpoints
/// often drop ICMP, so a 100% loss target is never used as the summary ping.
pub fn responding_target(net: &NetStats) -> Option<&NetTargetStats> {
    net.targets.iter().find(|target| target.received > 0)
}

fn row(
    name: &str,
    unit: &'static str,
    base: f64,
    gm: f64,
    lower_is_better: bool,
    decimals: usize,
    flat_abs: f64,
) -> DeltaRow {
    DeltaRow {
        name: name.to_string(),
        unit,
        base,
        gm,
        lower_is_better,
        decimals,
        flat_abs,
    }
}

pub fn delta_rows(a: &PhaseResult, b: &PhaseResult) -> Vec<DeltaRow> {
    let mut rows = vec![
        row("Average FPS", "fps", a.fps.avg_fps, b.fps.avg_fps, false, 1, 1.0),
        row("1% low FPS", "fps", a.fps.low1_fps, b.fps.low1_fps, false, 1, 2.0),
        row("0.1% low FPS", "fps", a.fps.low01_fps, b.fps.low01_fps, false, 1, 3.0),
        row("Average frame time", "ms", a.fps.avg_ms, b.fps.avg_ms, true, 2, 0.01),
        row("Frame time P95", "ms", a.fps.p95_ms, b.fps.p95_ms, true, 2, 0.02),
        row("Frame time P99", "ms", a.fps.p99_ms, b.fps.p99_ms, true, 2, 0.02),
        row("Frame time max", "ms", a.fps.max_ms, b.fps.max_ms, true, 2, 0.05),
        row("Scheduler avg lateness", "ms", a.scheduler.avg_ms, b.scheduler.avg_ms, true, 3, 0.01),
        row("Scheduler P95 lateness", "ms", a.scheduler.p95_ms, b.scheduler.p95_ms, true, 3, 0.02),
        row("Scheduler P99 lateness", "ms", a.scheduler.p99_ms, b.scheduler.p99_ms, true, 3, 0.05),
        row("Scheduler max lateness", "ms", a.scheduler.max_ms, b.scheduler.max_ms, true, 3, 0.10),
        row("Scheduler spikes (>5 ms)", "count", a.scheduler.spikes as f64, b.scheduler.spikes as f64, true, 0, 0.5),
        row("Average CPU usage", "%", a.cpu_avg, b.cpu_avg, true, 1, 0.2),
        row("Average memory used", "GB", a.mem_used_avg / 1e9, b.mem_used_avg / 1e9, true, 2, 0.05),
        row("Processes", "count", a.proc_count as f64, b.proc_count as f64, true, 0, 1.0),
        row("Background apps suspended", "count", a.env.background_apps_suspended as f64, b.env.background_apps_suspended as f64, false, 0, 0.5),
        row("Disk sequential write", "MB/s", a.disk.write_mbps, b.disk.write_mbps, false, 1, 5.0),
        row("Disk sequential read", "MB/s", a.disk.read_mbps, b.disk.read_mbps, false, 1, 20.0),
    ];
    if a.net.dns_ok && b.net.dns_ok {
        rows.push(row("DNS lookup (cold cache)", "ms", a.net.dns_lookup_ms, b.net.dns_lookup_ms, true, 1, 1.0));
    }
    if let (Some(na), Some(nb)) = (responding_target(&a.net), responding_target(&b.net)) {
        let label = if na.label == nb.label {
            na.label.clone()
        } else {
            "primary".to_string()
        };
        rows.push(row(&format!("Ping average ({label})"), "ms", na.avg_ms, nb.avg_ms, true, 1, 0.5));
        rows.push(row(&format!("Ping jitter ({label})"), "ms", na.jitter_ms, nb.jitter_ms, true, 1, 0.5));
        rows.push(row(&format!("Ping loss ({label})"), "%", na.loss_pct as f64, nb.loss_pct as f64, true, 0, 1.0));
    }
    rows
}

/// Returns +1 when Game Mode on is better, -1 when it is worse, 0 when the difference is
/// within the relative threshold (2%) or below the absolute noise floor for that metric.
pub fn verdict_sign(base: f64, gm: f64, lower_is_better: bool, flat_abs: f64) -> i8 {
    let diff = gm - base;
    if diff.abs() <= flat_abs {
        return 0;
    }
    let relative = if base.abs() > 1e-9 { diff / base.abs() } else { diff };
    let improved = if lower_is_better { relative < -0.02 } else { relative > 0.02 };
    let worsened = if lower_is_better { relative > 0.02 } else { relative < -0.02 };
    if improved {
        1
    } else if worsened {
        -1
    } else {
        0
    }
}

fn delta_table_html(a: &PhaseResult, b: &PhaseResult) -> String {
    let mut out = String::new();
    out.push_str(r##"<table><thead><tr><th>Metric</th><th class="num">Baseline (Game Mode off)</th><th class="num">Game Mode on</th><th class="num">Change</th></tr></thead><tbody>"##);
    for row in delta_rows(a, b) {
        let class = match row.sign() {
            1 => "good",
            -1 => "bad",
            _ => "flat",
        };
        let unit_html = if row.unit == "fps" || row.unit == "count" {
            String::new()
        } else {
            format!(" {}", esc(row.unit))
        };
        out.push_str(&format!(
            r##"<tr><td>{}</td><td class="num">{}{}</td><td class="num">{}{}</td><td class="num {class}">{}</td></tr>"##,
            esc(&row.name),
            fnum(row.base, row.decimals),
            unit_html,
            fnum(row.gm, row.decimals),
            unit_html,
            esc(&row.change_text())
        ));
    }
    out.push_str("</tbody></table>");
    out
}

fn target_table_html(a: &PhaseResult, b: &PhaseResult) -> String {
    let mut out = String::new();
    out.push_str(r##"<table><thead><tr><th>Phase</th><th>Target</th><th class="num">Sent</th><th class="num">Received</th><th class="num">Loss</th><th class="num">Avg</th><th class="num">Jitter</th><th class="num">Min</th><th class="num">Max</th></tr></thead><tbody>"##);
    for phase in [a, b] {
        for target in &phase.net.targets {
            out.push_str(&format!(
                r##"<tr><td>{}</td><td>{} <span class="flat">({})</span></td><td class="num">{}</td><td class="num">{}</td><td class="num">{:.0}%</td><td class="num">{:.1} ms</td><td class="num">{:.1} ms</td><td class="num">{:.1} ms</td><td class="num">{:.1} ms</td></tr>"##,
                esc(&phase.label),
                esc(&target.label),
                esc(&target.host),
                target.sent,
                target.received,
                target.loss_pct,
                target.avg_ms,
                target.jitter_ms,
                target.min_ms,
                target.max_ms
            ));
        }
    }
    out.push_str("</tbody></table>");
    out
}

fn env_table_html(a: &PhaseResult, b: &PhaseResult) -> String {
    let effects = |value: Option<bool>| match value {
        Some(true) => "On",
        Some(false) => "Off",
        None => "Unknown",
    };
    let rows = [
        ("Power plan".to_string(), esc(&a.env.power_plan), esc(&b.env.power_plan)),
        (
            "Visual effects".to_string(),
            effects(a.env.visual_effects).to_string(),
            effects(b.env.visual_effects).to_string(),
        ),
        (
            "Background apps running / suspended".to_string(),
            format!("{} / {}", a.env.background_apps_total, a.env.background_apps_suspended),
            format!("{} / {}", b.env.background_apps_total, b.env.background_apps_suspended),
        ),
        (
            "Processes".to_string(),
            format!("{}", a.proc_count),
            format!("{}", b.proc_count),
        ),
        (
            "Memory".to_string(),
            format!("{} used of {}", format_bytes(a.env.mem_used), format_bytes(a.env.mem_total)),
            format!("{} used of {}", format_bytes(b.env.mem_used), format_bytes(b.env.mem_total)),
        ),
    ];
    let mut out = String::new();
    out.push_str(r##"<table><thead><tr><th>Setting</th><th>Baseline</th><th>Game Mode on</th></tr></thead><tbody>"##);
    for (name, left, right) in rows {
        out.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
            esc(&name),
            left,
            right
        ));
    }
    out.push_str("</tbody></table>");
    out
}

fn phase_system_charts(a: &PhaseResult, b: &PhaseResult, colors: [&'static str; 2]) -> String {
    let mut out = String::new();
    let [ca, cb] = colors;

    let series = |label_base: &str,
                  label_gm: &str,
                  color_base: &'static str,
                  color_gm: &'static str,
                  extract: &dyn Fn(&PhaseResult) -> Vec<(f32, f32)>|
     -> Vec<LineSeries> {
        vec![
            LineSeries { label: label_base.to_string(), color: color_base, points: extract(a) },
            LineSeries { label: label_gm.to_string(), color: color_gm, points: extract(b) },
        ]
    };

    let cpu_series = series(
        &format!("{} CPU", a.label),
        &format!("{} CPU", b.label),
        ca,
        cb,
        &|p| line_points(&p.t_secs, &p.cpu_pct),
    );
    out.push_str(&format!(
        r##"<div class="chart">{}</div>"##,
        svg_line_chart("CPU usage over time", "%", &cpu_series)
    ));

    let mem_series = series(
        &format!("{} memory", a.label),
        &format!("{} memory", b.label),
        ca,
        cb,
        &|p| {
            let gb: Vec<f32> = p.mem_used_bytes.iter().map(|v| (v / 1e9) as f32).collect();
            line_points(&p.t_secs, &gb)
        },
    );
    out.push_str(&format!(
        r##"<div class="chart">{}</div>"##,
        svg_line_chart("Memory used over time", "GB", &mem_series)
    ));

    let net_series = series(
        &format!("{} receive", a.label),
        &format!("{} receive", b.label),
        ca,
        cb,
        &|p| line_points(&p.t_secs, &p.net_rx_bps.iter().map(|v| (v / 1024.0) as f32).collect::<Vec<_>>()),
    );
    let mut net_all = net_series;
    let net_tx_a: Vec<(f32, f32)> = line_points(&a.t_secs, &a.net_tx_bps.iter().map(|v| (v / 1024.0) as f32).collect::<Vec<_>>());
    let net_tx_b: Vec<(f32, f32)> = line_points(&b.t_secs, &b.net_tx_bps.iter().map(|v| (v / 1024.0) as f32).collect::<Vec<_>>());
    net_all.push(LineSeries { label: format!("{} send", a.label), color: "#e2b341", points: net_tx_a });
    net_all.push(LineSeries { label: format!("{} send", b.label), color: "#8a6bd8", points: net_tx_b });
    out.push_str(&format!(
        r##"<div class="chart">{}</div>"##,
        svg_line_chart("Network throughput over time", "KB/s", &net_all)
    ));

    let mut disk_series = series(
        &format!("{} read", a.label),
        &format!("{} read", b.label),
        ca,
        cb,
        &|p| line_points(&p.t_secs, &p.disk_read_bps.iter().map(|v| (v / 1_048_576.0) as f32).collect::<Vec<_>>()),
    );
    let disk_w_a: Vec<(f32, f32)> = line_points(&a.t_secs, &a.disk_write_bps.iter().map(|v| (v / 1_048_576.0) as f32).collect::<Vec<_>>());
    let disk_w_b: Vec<(f32, f32)> = line_points(&b.t_secs, &b.disk_write_bps.iter().map(|v| (v / 1_048_576.0) as f32).collect::<Vec<_>>());
    disk_series.push(LineSeries { label: format!("{} write", a.label), color: "#e2b341", points: disk_w_a });
    disk_series.push(LineSeries { label: format!("{} write", b.label), color: "#8a6bd8", points: disk_w_b });
    out.push_str(&format!(
        r##"<div class="chart">{}</div>"##,
        svg_line_chart("Disk activity over time", "MB/s", &disk_series)
    ));
    out
}

fn report_html(report: &BenchmarkReport) -> String {
    let mut body = String::new();
    body.push_str(&format!(
        "<h1>CleanBoost Game Mode benchmark</h1><div class=\"meta\">Generated <b>{}</b> &middot; measured with the CleanBoost built-in benchmark (synthetic frame-rate workload, scheduler, network, disk and system monitoring)</div>",
        esc(&crate::util::format_timestamp(report.created))
    ));

    for note in &report.notes {
        body.push_str(&format!(r##"<div class="note">{}</div>"##, esc(note)));
    }

    if report.phases.len() < 2 {
        body.push_str(r##"<div class="card">The report does not contain two complete phases, so no comparison is available.</div>"##);
    } else {
        let a = &report.phases[0];
        let b = &report.phases[1];
        let colors = ["#23c4da", "#f0883e"];

        body.push_str("<div class=\"card\"><h2>Summary: Baseline vs Game Mode</h2>");
        body.push_str(&delta_table_html(a, b));
        body.push_str(r##"<ul><li>Green means Game Mode on measured better for that metric, red means worse, grey means the change is within noise (under 2%, or under the absolute tolerance for that metric).</li><li>FPS and frame times come from the same deterministic single-thread workload in each phase (1280x720, several ms per frame); 1% and 0.1% low FPS are averages of the slowest 1% / 0.1% of frames.</li><li>Scheduler lateness is how late a 60 Hz ticker fired compared to a 16 ms target (the ticker sleeps, then spin-waits the last 2 ms).</li><li>DNS lookup latency is measured with a flushed resolver cache before every lookup and reported as a median, so both phases measure cold lookups.</li><li>Game Mode only affects system/process settings; network latency is measured for information and is not tuned by Game Mode. The ping summary uses the first target that answered (gateways/VPNs often drop ICMP); 100% loss targets stay visible in the target table but are left out of the ping charts.</li></ul></div>"##);

        body.push_str("<div class=\"card\"><h2>Frame rate &amp; frame times</h2>");
        let fps_bars = vec![
            ("Average FPS".to_string(), vec![a.fps.avg_fps, b.fps.avg_fps]),
            ("1% low".to_string(), vec![a.fps.low1_fps, b.fps.low1_fps]),
            ("0.1% low".to_string(), vec![a.fps.low01_fps, b.fps.low01_fps]),
        ];
        body.push_str(&format!("<div class=\"chart\">{}</div>", svg_grouped_bars("Frame rate (higher is better)", "frames per second", &fps_bars, &colors)));

        let ft_bars = vec![
            ("Average".to_string(), vec![a.fps.avg_ms, b.fps.avg_ms]),
            ("P95".to_string(), vec![a.fps.p95_ms, b.fps.p95_ms]),
            ("P99".to_string(), vec![a.fps.p99_ms, b.fps.p99_ms]),
            ("Max".to_string(), vec![a.fps.max_ms, b.fps.max_ms]),
        ];
        body.push_str(&format!("<div class=\"chart\">{}</div>", svg_grouped_bars("Frame time (lower is better)", "milliseconds", &ft_bars, &colors)));

        let ft_series = vec![
            LineSeries { label: a.label.clone(), color: colors[0], points: index_points(&a.frametimes_ms) },
            LineSeries { label: b.label.clone(), color: colors[1], points: index_points(&b.frametimes_ms) },
        ];
        body.push_str(&format!("<div class=\"chart\">{}</div>", svg_line_chart("Frame times per frame (spikes shown, downsampled peaks kept)", "ms / frame", &ft_series)));

        let (hist, lo, hi) = frametime_histogram(&a.frametimes_ms, &b.frametimes_ms);
        if !hist.is_empty() {
            body.push_str(&format!(
                "<div class=\"chart\">{}</div>",
                svg_grouped_bars(
                    &format!("Frame time distribution ({:.1} - {:.1} ms, 16 bins)", lo, hi),
                    "frames per bin",
                    &hist,
                    &colors
                )
            ));
        }
        body.push_str("</div>");

        body.push_str("<div class=\"card\"><h2>Scheduler responsiveness</h2>");
        let sched_bars = vec![
            ("Average".to_string(), vec![a.scheduler.avg_ms, b.scheduler.avg_ms]),
            ("P95".to_string(), vec![a.scheduler.p95_ms, b.scheduler.p95_ms]),
            ("P99".to_string(), vec![a.scheduler.p99_ms, b.scheduler.p99_ms]),
            ("Max".to_string(), vec![a.scheduler.max_ms, b.scheduler.max_ms]),
            ("Spikes >5ms".to_string(), vec![a.scheduler.spikes as f64, b.scheduler.spikes as f64]),
        ];
        body.push_str(&format!("<div class=\"chart\">{}</div>", svg_grouped_bars("Ticker lateness (lower is better)", "milliseconds / spikes", &sched_bars, &colors)));
        let ticker_series = vec![
            LineSeries { label: a.label.clone(), color: colors[0], points: index_points(&a.ticker_latency_ms) },
            LineSeries { label: b.label.clone(), color: colors[1], points: index_points(&b.ticker_latency_ms) },
        ];
        body.push_str(&format!("<div class=\"chart\">{}</div>", svg_line_chart("Ticker lateness per tick", "ms late vs 16 ms target", &ticker_series)));
        body.push_str("</div>");

        body.push_str("<div class=\"card\"><h2>Network</h2>");
        let mut ping_labels: Vec<String> = Vec::new();
        for target in a.net.targets.iter().chain(b.net.targets.iter()) {
            if !ping_labels.iter().any(|label| label == &target.label) {
                ping_labels.push(target.label.clone());
            }
        }
        let mut ping_bars: Vec<(String, Vec<f64>)> = Vec::new();
        for label in &ping_labels {
            let base = a.net.targets.iter().find(|t| &t.label == label);
            let gm = b.net.targets.iter().find(|t| &t.label == label);
            let base_responds = base.map(|t| t.received > 0).unwrap_or(false);
            let gm_responds = gm.map(|t| t.received > 0).unwrap_or(false);
            if !base_responds && !gm_responds {
                continue;
            }
            ping_bars.push((
                format!("{label} avg"),
                vec![
                    base.map(|t| t.avg_ms).unwrap_or(0.0),
                    gm.map(|t| t.avg_ms).unwrap_or(0.0),
                ],
            ));
            ping_bars.push((
                format!("{label} jitter"),
                vec![
                    base.map(|t| t.jitter_ms).unwrap_or(0.0),
                    gm.map(|t| t.jitter_ms).unwrap_or(0.0),
                ],
            ));
        }
        if !ping_bars.is_empty() {
            body.push_str(&format!("<div class=\"chart\">{}</div>", svg_grouped_bars("Ping latency and jitter (Game Mode does not tune network)", "milliseconds", &ping_bars, &colors)));
        }
        let rtt_series = vec![
            LineSeries { label: a.label.clone(), color: colors[0], points: index_points(&a.net.primary_rtts_ms) },
            LineSeries { label: b.label.clone(), color: colors[1], points: index_points(&b.net.primary_rtts_ms) },
        ];
        if !a.net.primary_rtts_ms.is_empty() || !b.net.primary_rtts_ms.is_empty() {
            body.push_str(&format!("<div class=\"chart\">{}</div>", svg_line_chart(&format!("Ping RTT per echo reply: {}", a.net.primary_label), "milliseconds", &rtt_series)));
        }
        body.push_str(&target_table_html(a, b));
        body.push_str("</div>");

        body.push_str("<div class=\"card\"><h2>Disk throughput</h2>");
        let disk_bars = vec![
            ("Write MB/s".to_string(), vec![a.disk.write_mbps, b.disk.write_mbps]),
            ("Read MB/s".to_string(), vec![a.disk.read_mbps, b.disk.read_mbps]),
        ];
        body.push_str(&format!("<div class=\"chart\">{}</div>", svg_grouped_bars("Sequential 16 MB write + flush / read (higher is better)", "MB/s", &disk_bars, &colors)));
        for (phase, disk) in [(a, &a.disk), (b, &b.disk)] {
            if let Some(note) = &disk.note {
                body.push_str(&format!(r##"<div class="note">{}: {}</div>"##, esc(&phase.label), esc(note)));
            }
        }
        body.push_str("</div>");

        body.push_str("<div class=\"card\"><h2>System activity during the run</h2>");
        body.push_str(&phase_system_charts(a, b, colors));
        body.push_str("</div>");

        body.push_str("<div class=\"card\"><h2>Environment</h2>");
        body.push_str(&env_table_html(a, b));
        body.push_str("</div>");
    }

    body.push_str(&format!(
        "<footer>CleanBoost benchmark &middot; {}. Raw numbers: {}.</footer>",
        esc(&crate::util::format_timestamp(report.created)),
        esc(report.json_path.as_deref().unwrap_or("see the JSON file next to this report"))
    ));

    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>CleanBoost Game Mode benchmark</title><style>{REPORT_CSS}</style></head><body><div class=\"wrap\">{body}</div></body></html>"
    )
}

fn report_stamp(unix: u64) -> String {
    use time::OffsetDateTime;
    match OffsetDateTime::from_unix_timestamp(unix as i64) {
        Ok(dt) => {
            let local = dt.to_offset(
                time::UtcOffset::local_offset_at(dt).unwrap_or(time::UtcOffset::UTC),
            );
            format!(
                "{:04}{:02}{:02}-{:02}{:02}{:02}",
                local.year(),
                u8::from(local.month()),
                local.day(),
                local.hour(),
                local.minute(),
                local.second()
            )
        }
        Err(_) => format!("{unix}"),
    }
}

fn documents_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .map(|profile| profile.join("Documents"))
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(app_data_dir)
}

/// Writes the HTML report (with graphs) and the raw JSON next to it into Documents.
pub fn save_report(report: &BenchmarkReport) -> Result<(PathBuf, PathBuf), String> {
    let dir = documents_dir();
    fs::create_dir_all(&dir).map_err(|err| format!("Could not create {}: {err}", dir.display()))?;
    let stem = format!("CleanBoost-benchmark-{}", report_stamp(report.created));
    let html_path = dir.join(format!("{stem}.html"));
    let json_path = dir.join(format!("{stem}.json"));
    fs::write(&html_path, report_html(report))
        .map_err(|err| format!("Could not write {}: {err}", html_path.display()))?;
    let json = serde_json::to_vec_pretty(report)
        .map_err(|err| format!("Could not serialize the report: {err}"))?;
    fs::write(&json_path, json)
        .map_err(|err| format!("Could not write {}: {err}", json_path.display()))?;
    Ok((html_path, json_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_phase(label: &str, base: bool) -> PhaseResult {
        let times = vec![16.0f32, 17.0, 16.5, 21.0, 16.0, 90.0, 16.2, 16.1];
        let stats = fps_stats_from_times(&times, 0.25);
        let mut net = NetStats::default();
        net.primary_label = "Cloudflare".to_string();
        net.primary_rtts_ms = vec![12.0, 13.0, 11.0];
        net.dns_ok = true;
        net.dns_lookup_ms = if base { 30.0 } else { 28.0 };
        net.targets.push(NetTargetStats {
            label: "Cloudflare".to_string(),
            host: "1.1.1.1".to_string(),
            sent: 3,
            received: 3,
            loss_pct: 0.0,
            avg_ms: if base { 12.0 } else { 11.5 },
            jitter_ms: 1.0,
            min_ms: 11.0,
            max_ms: 13.0,
        });
        PhaseResult {
            label: label.to_string(),
            env: EnvSnapshot {
                power_plan: if base { "Balanced" } else { "High performance" }.to_string(),
                visual_effects: Some(!base),
                background_apps_total: 2,
                background_apps_suspended: if base { 0 } else { 2 },
                mem_total: 16_000_000_000,
                mem_used: 8_000_000_000,
            },
            proc_count: 120,
            t_secs: vec![0.2, 0.5, 0.8],
            cpu_pct: vec![10.0, 20.0, 15.0],
            mem_used_bytes: vec![8.0e9, 8.1e9, 8.0e9],
            net_rx_bps: vec![1024.0, 2048.0, 1024.0],
            net_tx_bps: vec![512.0, 512.0, 1024.0],
            disk_read_bps: vec![0.0; 3],
            disk_write_bps: vec![1_048_576.0, 0.0, 0.0],
            cpu_avg: 15.0,
            mem_used_avg: 8.03e9,
            fps: stats,
            frametimes_ms: times,
            scheduler: SchedulerStats {
                samples: 10,
                avg_ms: if base { 0.8 } else { 0.4 },
                p95_ms: 2.0,
                p99_ms: 3.0,
                max_ms: 4.0,
                spikes: if base { 2 } else { 0 },
            },
            ticker_latency_ms: vec![0.2, 0.4, 2.0, 3.0, 4.0],
            net,
            disk: DiskStats {
                write_mbps: if base { 400.0 } else { 420.0 },
                read_mbps: 900.0,
                note: None,
            },
            notes: Vec::new(),
        }
    }

    #[test]
    fn percentile_handles_sorted_data() {
        let sorted = [1.0f32, 2.0, 3.0, 4.0, 100.0];
        assert_eq!(percentile_f32(&sorted, 0.0), 1.0);
        assert_eq!(percentile_f32(&sorted, 0.5), 3.0);
        assert_eq!(percentile_f32(&sorted, 1.0), 100.0);
        assert_eq!(percentile_f32(&[], 0.95), 0.0);
    }

    #[test]
    fn fps_stats_compute_lows() {
        let times = vec![16.0f32; 99];
        let mut with_spike = times.clone();
        with_spike.push(80.0);
        let stats = fps_stats_from_times(&with_spike, 1.68);
        assert_eq!(stats.frames, 100);
        assert!(stats.avg_fps > 55.0 && stats.avg_fps < 65.0);
        assert!(stats.low1_fps < stats.avg_fps);
        assert!(stats.low01_fps < stats.avg_fps);
        assert_eq!(stats.max_ms, 80.0);
        assert!(stats.p99_ms >= 16.0);
    }

    #[test]
    fn fps_stats_with_no_frames() {
        let stats = fps_stats_from_times(&[], 1.0);
        assert_eq!(stats.frames, 0);
        assert_eq!(stats.avg_fps, 0.0);
    }

    #[test]
    fn verdict_sign_uses_relative_and_absolute_tolerance() {
        assert_eq!(verdict_sign(10.0, 12.0, false, 0.0), 1);
        assert_eq!(verdict_sign(10.0, 8.0, false, 0.0), -1);
        assert_eq!(verdict_sign(10.0, 10.0, true, 0.0), 0);
        assert_eq!(verdict_sign(10.0, 9.0, true, 0.0), 1);
        assert_eq!(verdict_sign(10.0, 11.0, true, 0.0), -1);
        // Within 2% relative change is noise.
        assert_eq!(verdict_sign(100.0, 101.5, false, 0.0), 0);
        assert_eq!(verdict_sign(100.0, 103.0, false, 0.0), 1);
        // Tiny scheduler numbers are ignored by the absolute floor.
        assert_eq!(verdict_sign(0.001, 0.025, true, 0.05), 0);
        assert_eq!(verdict_sign(0.2, 0.4, true, 0.05), -1);
    }

    #[test]
    fn render_frame_is_deterministic_and_frame_dependent() {
        let mut first = vec![0u32; 1280 * 720];
        let mut second = vec![0u32; 1280 * 720];
        render_frame(&mut first, 7);
        render_frame(&mut first, 7);
        render_frame(&mut second, 8);
        let mut repeat = vec![0u32; 1280 * 720];
        render_frame(&mut repeat, 7);
        assert_eq!(first, repeat);
        assert_ne!(first, second);
        assert!(first.iter().any(|px| *px != 0));
    }

    #[test]
    fn ping_summary_uses_first_responding_target() {
        let mut base = sample_phase("Baseline (Game Mode off)", true);
        let mut dead = NetTargetStats::default();
        dead.label = "Gateway".to_string();
        dead.host = "10.0.0.1".to_string();
        dead.sent = 10;
        dead.received = 0;
        dead.loss_pct = 100.0;
        base.net.targets.insert(0, dead);
        base.net.primary_label = "Cloudflare".to_string();

        let gm = sample_phase("Game Mode on", false);
        assert_eq!(responding_target(&base.net).map(|t| t.label.as_str()), Some("Cloudflare"));
        let rows = delta_rows(&base, &gm);
        assert!(rows.iter().any(|r| r.name == "Ping average (Cloudflare)"));
        assert!(!rows.iter().any(|r| r.name.contains("Gateway")));
        assert!(rows.iter().any(|r| r.name == "DNS lookup (cold cache)"));

        let mut lost = base.clone();
        for target in &mut lost.net.targets {
            target.received = 0;
            target.sent = 10;
            target.loss_pct = 100.0;
        }
        assert!(responding_target(&lost.net).is_none());
        let rows = delta_rows(&lost, &gm);
        assert!(!rows.iter().any(|r| r.name.starts_with("Ping ")));
    }

    #[test]
    fn change_text_hides_percentage_for_tiny_baseline() {
        let tiny = row("Scheduler P99 lateness", "ms", 0.001, 0.025, true, 3, 0.05);
        assert_eq!(tiny.sign(), 0);
        assert_eq!(tiny.change_text(), "+0.024 even");
        let normal = row("Average FPS", "fps", 300.0, 330.0, false, 1, 1.0);
        assert_eq!(normal.sign(), 1);
        assert!(normal.change_text().contains("(+10.0%) better"));
    }

    #[test]
    fn downsample_preserves_peaks() {
        let points: Vec<(f32, f32)> = (0..100).map(|i| (i as f32, if i == 57 { 50.0 } else { 1.0 })).collect();
        let reduced = downsample_max(&points, 10);
        assert!(reduced.len() <= 10);
        assert!(reduced.iter().any(|p| p.1 == 50.0));
    }

    #[test]
    fn report_html_contains_charts_and_tables() {
        let report = BenchmarkReport {
            created: 1_700_000_000,
            phases: vec![sample_phase("Baseline (Game Mode off)", true), sample_phase("Game Mode on", false)],
            notes: vec!["Game Mode <test> & notes".to_string()],
            html_path: None,
            json_path: Some("C:\\Users\\test\\Documents\\CleanBoost-benchmark.json".to_string()),
        };
        let html = report_html(&report);
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<svg"));
        assert!(html.contains("</svg>"));
        assert!(html.contains("Baseline (Game Mode off)"));
        assert!(html.contains("Game Mode on"));
        assert!(html.contains("Game Mode &lt;test&gt; &amp; notes"));
        assert!(!html.contains("<test>"));
        assert!(html.contains("Average FPS"));
        assert!(html.contains("Scheduler responsiveness"));
        assert!(html.contains("Disk throughput"));
        assert!(html.contains("Frame time distribution"));
    }

    #[test]
    fn report_json_roundtrip() {
        let report = BenchmarkReport {
            created: 1_700_000_000,
            phases: vec![sample_phase("Baseline (Game Mode off)", true), sample_phase("Game Mode on", false)],
            notes: Vec::new(),
            html_path: None,
            json_path: None,
        };
        let json = serde_json::to_string(&report).expect("serialize");
        let value: serde_json::Value = serde_json::from_str(&json).expect("parse");
        assert_eq!(value["phases"].as_array().map(|a| a.len()), Some(2));
        assert_eq!(value["phases"][1]["fps"]["frames"], 8);
    }

    #[test]
    fn html_export_writes_a_file() {
        let report = BenchmarkReport {
            created: 1_700_000_000,
            phases: vec![sample_phase("Baseline (Game Mode off)", true), sample_phase("Game Mode on", false)],
            notes: Vec::new(),
            html_path: None,
            json_path: None,
        };
        let path = std::env::temp_dir().join(format!("cleanboost_report_test_{}.html", std::process::id()));
        fs::write(&path, report_html(&report)).expect("write temporary report");
        let written = fs::read_to_string(&path).expect("read temporary report");
        let _ = fs::remove_file(&path);
        assert!(written.contains("CleanBoost Game Mode benchmark"));
        assert!(written.len() > 5_000);
    }

    #[test]
    fn histogram_sums_to_frame_counts() {
        let base = vec![16.0f32; 40];
        let gm: Vec<f32> = vec![15.0f32; 60];
        let (hist, _, _) = frametime_histogram(&base, &gm);
        let base_total: f64 = hist.iter().map(|(_, v)| v[0]).sum();
        let gm_total: f64 = hist.iter().map(|(_, v)| v[1]).sum();
        assert_eq!(base_total, 40.0);
        assert_eq!(gm_total, 60.0);
        assert!(frametime_histogram(&[], &[]).0.is_empty());
    }

    #[test]
    fn report_stamp_is_deterministic_shape() {
        let stamp = report_stamp(1_700_000_000);
        assert!(stamp.len() >= 15, "stamp was {stamp}");
    }
}

