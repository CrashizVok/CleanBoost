// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::collections::HashMap;
use std::ffi::c_void;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{self, Align, Color32, CornerRadius, FontId, Layout, Margin, RichText, Stroke, TextStyle};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR,
    DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, GetWindowRect, SetWindowLongPtrW, SetWindowPos, SystemParametersInfoW,
    GWL_EXSTYLE, SPI_GETWORKAREA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};

use crate::appicon;
use crate::benchmark::{self, BenchEvent, BenchmarkReport, PhaseResult};
use crate::cleaner::{self, CATEGORIES, ScanResult};
use crate::gamemode::{self, BgApp, GameModeOutcome, GameModeState, RestoreReport};
use crate::gamelib;
use crate::icon;
use crate::memopt::{self, MemOptResult};
use crate::monitor::{self, MonitorHandle, ProcInfo, Snapshot};
use crate::network::{self, NetworkStatus, PingStats, PingTarget, Quality};
use crate::quarantine::{self, CleanOutcome, FileBatch, QuarantineSession, RestoreOutcome};
use crate::util::{format_bytes, format_rate, format_timestamp, format_uptime};
use crate::{registry, sleeper, startup, tools};

// Gunmetal instrument palette: graphite surfaces, brushed-steel text, electric cyan accent.
const INK: Color32 = Color32::from_rgb(13, 17, 21); // main canvas
const SURFACE: Color32 = Color32::from_rgb(21, 26, 32); // panels
const SURFACE_2: Color32 = Color32::from_rgb(30, 37, 45); // raised / hover
const RAIL: Color32 = Color32::from_rgb(16, 20, 25); // navigation rail
const DEEP: Color32 = Color32::from_rgb(8, 11, 14); // inset display wells
const HAIRLINE: Color32 = Color32::from_rgb(45, 54, 64);
const HAIRLINE_SOFT: Color32 = Color32::from_rgb(34, 41, 50);
const TEXT: Color32 = Color32::from_rgb(231, 236, 240); // steel white
const TEXT_2: Color32 = Color32::from_rgb(154, 167, 180); // secondary steel
const TEXT_3: Color32 = Color32::from_rgb(108, 121, 134); // muted
const ACCENT: Color32 = Color32::from_rgb(35, 196, 218); // electric cyan
const ACCENT_HOVER: Color32 = Color32::from_rgb(79, 219, 236);
const ACCENT_INK: Color32 = Color32::from_rgb(4, 28, 34); // text on cyan
const ACCENT_TEXT: Color32 = Color32::from_rgb(111, 229, 242); // cyan text on dark
const ACCENT_SOFT: Color32 = Color32::from_rgb(13, 45, 54);
const SUCCESS: Color32 = Color32::from_rgb(72, 200, 152);
const WARN: Color32 = Color32::from_rgb(224, 163, 70);
const DANGER: Color32 = Color32::from_rgb(240, 106, 94);
const DANGER_FILL: Color32 = Color32::from_rgb(178, 48, 40);
const RAIL_TEXT: Color32 = Color32::from_rgb(232, 237, 241);
const RAIL_MUTED: Color32 = Color32::from_rgb(138, 151, 164);
const RAIL_LINE: Color32 = Color32::from_rgb(39, 47, 57);
const READOUT_MUTED: Color32 = Color32::from_rgb(146, 160, 174);
const READOUT_TRACK: Color32 = Color32::from_rgb(31, 39, 48);

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Cleaner,
    Monitor,
    Sleeper,
    Network,
    GameMode,
    Startup,
    Tools,
    Benchmark,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NoticeKind {
    Info,
    Success,
    Warn,
    Error,
}

struct Notice {
    text: String,
    kind: NoticeKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortCol {
    Name,
    Pid,
    Cpu,
    Mem,
    Disk,
}

#[derive(Clone, Copy)]
enum TrayMsg {
    TrayClick,
}

const FLYOUT_W: f32 = 356.0;
const FLYOUT_H: f32 = 448.0;

/// Flyout height grows just enough to fit a notice (wrapped up to four lines); the body
/// scrolls if anything still does not fit, and the footer stays pinned to the bottom.
fn flyout_desired_height(notice: &Option<(String, NoticeKind)>) -> f32 {
    match notice {
        Some((text, _)) => {
            let chars = text.chars().count() as f32;
            let lines = (chars / 40.0).ceil().clamp(1.0, 4.0);
            FLYOUT_H + (14.0 + lines * 17.0).min(76.0)
        }
        None => FLYOUT_H,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NetAction {
    ResetWinsock,
    ResetTcpIp,
    RenewDhcp,
    RestartAdapter,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolsTab {
    Uninstaller,
    Disk,
    Duplicates,
    Updater,
    Registry,
}

enum WingetEvent {
    Listed(Result<Vec<tools::WingetPackage>, String>),
    Upgraded {
        id: String,
        result: Result<String, String>,
    },
}

struct StartupUi {
    items: Vec<startup::StartupItem>,
    notice: Option<Notice>,
}

struct ToolsUi {
    sub: ToolsTab,
    apps: Vec<tools::InstalledApp>,
    apps_loaded: bool,
    app_filter: String,
    confirm_uninstall: Option<String>,
    uninstall_notice: Option<Notice>,
    disk_root: String,
    disk_scanning: bool,
    disk_rx: Option<Receiver<Result<tools::DiskAnalysis, String>>>,
    disk_progress: Arc<AtomicU64>,
    disk_result: Option<tools::DiskAnalysis>,
    disk_notice: Option<Notice>,
    dup_root: String,
    dup_scanning: bool,
    dup_rx: Option<Receiver<Result<Vec<tools::DuplicateGroup>, String>>>,
    dup_progress: Arc<AtomicU64>,
    dup_groups: Vec<tools::DuplicateGroup>,
    dup_notice: Option<Notice>,
    winget_checking: bool,
    winget_rx: Option<Receiver<WingetEvent>>,
    packages: Vec<tools::WingetPackage>,
    pending_upgrades: usize,
    updater_notice: Option<Notice>,
    reg_issues: Vec<registry::RegIssue>,
    reg_scanned: bool,
    reg_notice: Option<Notice>,
    reg_backup_available: bool,
}

#[derive(Clone, PartialEq, Eq)]
enum JobKind {
    QuickRepair,
    ApplyDns(usize),
    RestoreDns,
    ApplyGamingTweaks,
    RestoreGamingTweaks,
    ApplyExtraTweaks,
    RestoreExtraTweaks,
    ResetWinsock,
    ResetTcpIp,
    RenewDhcp,
    RestartAdapter,
}

enum NetJob {
    QuickRepair,
    ApplyDns(usize, Option<String>),
    RestoreDns,
    ApplyGamingTweaks(Option<String>),
    RestoreGamingTweaks,
    ApplyExtraTweaks,
    RestoreExtraTweaks,
    ResetWinsock,
    ResetTcpIp,
    RenewDhcp,
    RestartAdapter(Vec<String>),
}

impl NetJob {
    fn kind(&self) -> JobKind {
        match self {
            NetJob::QuickRepair => JobKind::QuickRepair,
            NetJob::ApplyDns(idx, _) => JobKind::ApplyDns(*idx),
            NetJob::RestoreDns => JobKind::RestoreDns,
            NetJob::ApplyGamingTweaks(_) => JobKind::ApplyGamingTweaks,
            NetJob::RestoreGamingTweaks => JobKind::RestoreGamingTweaks,
            NetJob::ApplyExtraTweaks => JobKind::ApplyExtraTweaks,
            NetJob::RestoreExtraTweaks => JobKind::RestoreExtraTweaks,
            NetJob::ResetWinsock => JobKind::ResetWinsock,
            NetJob::ResetTcpIp => JobKind::ResetTcpIp,
            NetJob::RenewDhcp => JobKind::RenewDhcp,
            NetJob::RestartAdapter(_) => JobKind::RestartAdapter,
        }
    }

    fn run(self) -> Result<String, String> {
        match self {
            NetJob::QuickRepair => network::quick_repair(),
            NetJob::ApplyDns(idx, priority) => {
                network::apply_dns_preset(&network::DNS_PRESETS[idx], priority.as_deref())
            }
            NetJob::RestoreDns => network::restore_dns_backup(),
            NetJob::ApplyGamingTweaks(priority) => {
                network::apply_gaming_tweaks(priority.as_deref())
            }
            NetJob::RestoreGamingTweaks => network::restore_gaming_tweaks(),
            NetJob::ApplyExtraTweaks => network::apply_extra_tweaks(),
            NetJob::RestoreExtraTweaks => network::restore_extra_tweaks(),
            NetJob::ResetWinsock => network::reset_winsock()
                .map(|_| "Winsock catalog reset. Restart Windows to finish applying it.".to_string()),
            NetJob::ResetTcpIp => network::reset_tcpip()
                .map(|_| "TCP/IP stack reset. Restart Windows to finish applying it.".to_string()),
            NetJob::RenewDhcp => network::renew_dhcp().map(|_| "DHCP lease renewed.".to_string()),
            NetJob::RestartAdapter(names) => network::restart_adapters(&names)
                .map(|count| format!("Restarted {count} network adapter(s).")),
        }
    }
}

fn job_label(kind: &JobKind) -> String {
    match kind {
        JobKind::QuickRepair => "Flushing DNS and clearing ARP cache...".to_string(),
        JobKind::ApplyDns(idx) => format!(
            "Setting DNS to {}...",
            network::DNS_PRESETS
                .get(*idx)
                .map(|p| p.name)
                .unwrap_or("preset")
        ),
        JobKind::RestoreDns => "Restoring original DNS settings...".to_string(),
        JobKind::ApplyGamingTweaks => "Applying gaming latency tweaks...".to_string(),
        JobKind::RestoreGamingTweaks => "Restoring original TCP settings...".to_string(),
        JobKind::ApplyExtraTweaks => "Applying experimental network tweaks...".to_string(),
        JobKind::RestoreExtraTweaks => "Restoring experimental network tweaks...".to_string(),
        JobKind::ResetWinsock => "Resetting Winsock catalog...".to_string(),
        JobKind::ResetTcpIp => "Resetting TCP/IP stack...".to_string(),
        JobKind::RenewDhcp => "Renewing IP address (DHCP)...".to_string(),
        JobKind::RestartAdapter => "Restarting network adapter(s)...".to_string(),
    }
}

enum PingEvent {
    Started { index: usize, total: usize, label: String },
    Done(PingStats),
    Finished { error: Option<String> },
}

struct NetworkUi {
    status: Option<NetworkStatus>,
    status_error: Option<String>,
    notice: Option<Notice>,
    dns_backup_available: bool,
    gaming_backup_available: bool,
    extra_backup_available: bool,
    confirm: Option<NetAction>,
    action_running: Option<JobKind>,
    action_rx: Option<Receiver<Result<String, String>>>,
    ping_running: bool,
    ping_rx: Option<Receiver<PingEvent>>,
    ping_results: Vec<PingStats>,
    ping_progress: Option<String>,
    ping_notice: Option<Notice>,
    custom_host: String,
    priority_adapter: Option<network::PriorityAdapter>,
}

struct GameModeUi {
    enabled: bool,
    busy: bool,
    rx: Option<Receiver<GameModeOutcome>>,
    summary: Option<GameModeState>,
    game_process: String,
    notice: Option<Notice>,
    bg_apps: Vec<BgApp>,
    next_bg_refresh: std::time::Instant,
    game_library: Vec<gamelib::GameEntry>,
    running_procs: Vec<gamelib::RunningProc>,
    detected_running: Option<String>,
    proc_filter: String,
    auto_select: bool,
    config: gamemode::GameModeConfig,
}

struct CleanerState {
    checked: Vec<bool>,
    results: HashMap<&'static str, ScanResult>,
    scanning: bool,
    scan_rx: Option<Receiver<ScanResult>>,
    scanned_once: bool,
    notice: Option<Notice>,
    cleaning: bool,
    clean_rx: Option<Receiver<CleanOutcome>>,
    restoring: bool,
    restore_rx: Option<Receiver<RestoreOutcome>>,
    sessions: Vec<QuarantineSession>,
    confirm_empty: bool,
}

struct MonitorUi {
    handle: MonitorHandle,
    snapshot: Option<Snapshot>,
    sort_col: SortCol,
    sort_desc: bool,
    filter: String,
    memopt_running: bool,
    memopt_rx: Option<Receiver<MemOptResult>>,
    memopt_last: Option<MemOptResult>,
    memopt_error: Option<String>,
}

struct SleeperUi {
    apps: Vec<sleeper::AppUsage>,
    scanning: bool,
    rx: Option<Receiver<Vec<sleeper::AppUsage>>>,
    last_scan: Option<std::time::Instant>,
    notice: Option<Notice>,
    config: sleeper::SleeperConfig,
}

struct BenchUi {
    running: bool,
    stage: String,
    rx: Option<Receiver<BenchEvent>>,
    baseline: Option<PhaseResult>,
    second: Option<PhaseResult>,
    report: Option<BenchmarkReport>,
    notice: Option<Notice>,
}

struct FlyoutUi {
    mode: bool,
    visible: bool,
    shown_at: std::time::Instant,
    last_tray_click: Option<std::time::Instant>,
    mem_total: u64,
    mem_used: u64,
    last_mem_refresh: Option<std::time::Instant>,
    notice: Option<(String, NoticeKind)>,
    prev_main_rect: Option<(i32, i32, i32, i32)>,
    restore_main_pending: bool,
    was_focused: bool,
    hwnd: isize,
    preview_pending: bool,
    requested_height: f32,
}

pub struct CleanBoostApp {
    tab: Tab,
    hidden: bool,
    exiting: bool,
    tray: Option<TrayIcon>,
    flyout: FlyoutUi,
    tray_rx: Receiver<TrayMsg>,
    cleaner: CleanerState,
    monitor: MonitorUi,
    sleeper: SleeperUi,
    network: NetworkUi,
    gamemode: GameModeUi,
    startup: StartupUi,
    tools: ToolsUi,
    bench: BenchUi,
    logo_tex: egui::TextureHandle,
    fallback_icon: egui::TextureHandle,
    icon_cache: HashMap<PathBuf, Option<egui::TextureHandle>>,
    disp_cpu: f32,
    disp_mem: f32,
    disp_disk: f32,
}

impl CleanBoostApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        crate::util::migrate_legacy_data();
        setup_style(&cc.egui_ctx);
        apply_window_chrome(cc);
        let ctx = cc.egui_ctx.clone();

        let logo_pixels = icon::make_rgba(128);
        let logo_tex = ctx.load_texture(
            "cleanboost_logo",
            egui::ColorImage::from_rgba_unmultiplied([128, 128], &logo_pixels),
            egui::TextureOptions::LINEAR,
        );
        let fallback_pixels = appicon::fallback_rgba(32);
        let fallback_icon = ctx.load_texture(
            "cleanboost_fallback_icon",
            egui::ColorImage::from_rgba_unmultiplied([32, 32], &fallback_pixels),
            egui::TextureOptions::LINEAR,
        );

        let (tray_tx, tray_rx) = mpsc::channel::<TrayMsg>();
        let tray_tx = Arc::new(Mutex::new(tray_tx));

        {
            let tx = Arc::clone(&tray_tx);
            let ctx = ctx.clone();
            TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
                let fire = matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } | TrayIconEvent::Click {
                        button: MouseButton::Right,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                ) || matches!(event, TrayIconEvent::DoubleClick { .. });
                if fire {
                    if let Ok(tx) = tx.lock() {
                        let _ = tx.send(TrayMsg::TrayClick);
                    }
                    ctx.request_repaint();
                }
            }));
        }

        let tray = build_tray().ok();
        let monitor_handle = monitor::spawn(ctx.clone());
        // Keeps Game Mode optimizations in place automatically while it is active, even
        // when the window is hidden in the tray.
        let _ = std::thread::Builder::new()
            .name("cleanboost-gamemode-maint".into())
            .spawn(|| loop {
                std::thread::sleep(Duration::from_secs(5));
                let _ = gamemode::maintain_if_active();
            });
        // Background Sleeper loop: detects high (and optionally medium) usage background
        // apps and puts them to sleep automatically.
        let _ = std::thread::Builder::new()
            .name("cleanboost-sleeper".into())
            .spawn(|| loop {
                std::thread::sleep(Duration::from_secs(8));
                let _ = sleeper::auto_tick();
            });

        let cleaner = CleanerState {
            checked: CATEGORIES.iter().map(|c| c.default_checked).collect(),
            results: HashMap::new(),
            scanning: false,
            scan_rx: None,
            scanned_once: false,
            notice: None,
            cleaning: false,
            clean_rx: None,
            restoring: false,
            restore_rx: None,
            sessions: quarantine::list_sessions(),
            confirm_empty: false,
        };

        let monitor = MonitorUi {
            handle: monitor_handle,
            snapshot: None,
            sort_col: SortCol::Cpu,
            sort_desc: true,
            filter: String::new(),
            memopt_running: false,
            memopt_rx: None,
            memopt_last: None,
            memopt_error: None,
        };

        let (status, status_error) = match network::get_status() {
            Ok(status) => (Some(status), None),
            Err(err) => (None, Some(err)),
        };
        let priority_adapter = status
            .as_ref()
            .and_then(|s| resolve_priority_adapter(s, network::load_priority_adapter()));
        let network = NetworkUi {
            status,
            status_error,
            notice: None,
            dns_backup_available: network::has_dns_backup(),
            gaming_backup_available: network::has_gaming_backup(),
            extra_backup_available: network::has_extra_backup(),
            confirm: None,
            action_running: None,
            action_rx: None,
            ping_running: false,
            ping_rx: None,
            ping_results: Vec::new(),
            ping_progress: None,
            ping_notice: None,
            custom_host: String::new(),
            priority_adapter,
        };

        let gamemode_notice = match gamemode::recover_on_startup() {
            None => None,
            Some(Ok(report)) => Some(Notice {
                text: game_mode_recovered_text(&report),
                kind: if report.notes.is_empty() {
                    NoticeKind::Info
                } else {
                    NoticeKind::Warn
                },
            }),
            Some(Err(err)) => Some(Notice {
                text: format!("A previous Game Mode session could not be restored: {err}"),
                kind: NoticeKind::Error,
            }),
        };
        let gamemode = GameModeUi {
            enabled: false,
            busy: false,
            rx: None,
            summary: None,
            game_process: String::new(),
            notice: gamemode_notice,
            bg_apps: gamemode::background_apps(),
            next_bg_refresh: std::time::Instant::now() + Duration::from_millis(2000),
            game_library: gamelib::load(),
            running_procs: Vec::new(),
            detected_running: None,
            proc_filter: String::new(),
            auto_select: true,
            config: gamemode::load_config(),
        };

        let startup_ui = StartupUi {
            items: startup::list(),
            notice: None,
        };
        let profile_dir = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\"));
        let profile_text = profile_dir.to_string_lossy().into_owned();
        let downloads = profile_dir.join("Downloads");
        let dup_root = if downloads.is_dir() {
            downloads.to_string_lossy().into_owned()
        } else {
            profile_text.clone()
        };
        let tools_ui = ToolsUi {
            sub: ToolsTab::Uninstaller,
            apps: Vec::new(),
            apps_loaded: false,
            app_filter: String::new(),
            confirm_uninstall: None,
            uninstall_notice: None,
            disk_root: profile_text,
            disk_scanning: false,
            disk_rx: None,
            disk_progress: Arc::new(AtomicU64::new(0)),
            disk_result: None,
            disk_notice: None,
            dup_root,
            dup_scanning: false,
            dup_rx: None,
            dup_progress: Arc::new(AtomicU64::new(0)),
            dup_groups: Vec::new(),
            dup_notice: None,
            winget_checking: false,
            winget_rx: None,
            packages: Vec::new(),
            pending_upgrades: 0,
            updater_notice: None,
            reg_issues: Vec::new(),
            reg_scanned: false,
            reg_notice: None,
            reg_backup_available: registry::has_backup(),
        };
        let sleeper_recovered = sleeper::recover_on_startup();
        let sleeper_ui = SleeperUi {
            apps: Vec::new(),
            scanning: false,
            rx: None,
            last_scan: None,
            notice: if sleeper_recovered > 0 {
                Some(Notice {
                    text: format!(
                        "Resumed {sleeper_recovered} app(s) that were left asleep by a previous session."
                    ),
                    kind: NoticeKind::Info,
                })
            } else {
                None
            },
            config: sleeper::load_config(),
        };
        let bench = BenchUi {
            running: false,
            stage: String::new(),
            rx: None,
            baseline: None,
            second: None,
            report: None,
            notice: None,
        };

        let hwnd = cc
            .window_handle()
            .ok()
            .and_then(|handle| match handle.as_raw() {
                RawWindowHandle::Win32(win32) => Some(win32.hwnd.get() as isize),
                _ => None,
            })
            .unwrap_or(0);
        let flyout = FlyoutUi {
            mode: false,
            visible: false,
            shown_at: std::time::Instant::now(),
            last_tray_click: None,
            mem_total: 0,
            mem_used: 0,
            last_mem_refresh: None,
            notice: None,
            prev_main_rect: None,
            restore_main_pending: false,
            was_focused: false,
            hwnd,
            preview_pending: std::env::args().any(|arg| arg == "--flyout"),
            requested_height: FLYOUT_H,
        };

        Self {
            tab: Tab::GameMode,
            hidden: false,
            exiting: false,
            tray,
            flyout,
            tray_rx,
            cleaner,
            monitor,
            sleeper: sleeper_ui,
            network,
            gamemode,
            startup: startup_ui,
            tools: tools_ui,
            bench,
            logo_tex,
            fallback_icon,
            icon_cache: HashMap::new(),
            disp_cpu: 0.0,
            disp_mem: 0.0,
            disp_disk: 0.0,
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.tray_rx.try_recv() {
            match msg {
                TrayMsg::TrayClick => {
                    let now = std::time::Instant::now();
                    let debounce_ok = self
                        .flyout
                        .last_tray_click
                        .map(|t| now.duration_since(t) > Duration::from_millis(350))
                        .unwrap_or(true);
                    if debounce_ok {
                        self.flyout.last_tray_click = Some(now);
                        self.handle_tray_click(ctx);
                    }
                }
            }
        }

        if self.flyout.preview_pending {
            self.flyout.preview_pending = false;
            self.hidden = true;
            self.show_flyout(ctx);
        }

        // Closing the window hides it to the tray (or the tray panel, when in flyout mode).
        if ctx.input(|i| i.viewport().close_requested()) && !self.exiting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            if self.flyout.mode {
                self.flyout.visible = false;
            } else {
                self.hidden = true;
            }
        }

        self.poll_flyout(ctx);

        let visible = ctx.input(|i| i.viewport().visible()).unwrap_or(true);
        let monitor_active = !self.hidden
            && !self.flyout.mode
            && visible
            && self.tab == Tab::Monitor;
        self.monitor
            .handle
            .active
            .store(monitor_active, Ordering::Relaxed);

        if let Ok(mut slot) = self.monitor.handle.latest.lock() {
            if let Some(snapshot) = slot.take() {
                self.monitor.snapshot = Some(snapshot);
            }
        }

        self.poll_scan();
        self.poll_clean(ctx);
        self.poll_restore();
        self.poll_memopt();
        self.poll_network();
        self.poll_gamemode();
        self.poll_tools();
        self.poll_bench();
        self.poll_sleeper();

        if self.tab == Tab::Sleeper && !self.hidden && !self.flyout.mode && visible {
            let due = self
                .sleeper
                .last_scan
                .map(|t| t.elapsed() >= Duration::from_millis(2500))
                .unwrap_or(true);
            if due && !self.sleeper.scanning {
                self.start_sleeper_scan(ctx);
            }
        }

        if self.tab == Tab::GameMode
            && !self.gamemode.busy
            && std::time::Instant::now() >= self.gamemode.next_bg_refresh
        {
            self.gamemode.bg_apps = gamemode::background_apps();
            let procs = gamelib::running_processes();
            let detected = gamelib::detect_running_in(&self.gamemode.game_library, &procs);
            self.gamemode.detected_running = detected.as_ref().map(|entry| entry.name.clone());
            if self.gamemode.auto_select && self.gamemode.game_process.trim().is_empty() {
                if let Some(entry) = detected {
                    self.gamemode.game_process = entry.name;
                }
            }
            self.gamemode.running_procs = procs;
            if self.gamemode.enabled {
                if let Some(state) = gamemode::current_state() {
                    self.gamemode.summary = Some(state);
                }
            }
            self.gamemode.next_bg_refresh =
                std::time::Instant::now() + Duration::from_millis(2000);
        }

        if self.cleaner.scanning
            || self.cleaner.cleaning
            || self.cleaner.restoring
            || self.monitor.memopt_running
            || self.network.action_running.is_some()
            || self.network.ping_running
            || self.gamemode.busy
            || self.tools.disk_scanning
            || self.tools.dup_scanning
            || self.tools.winget_checking
            || self.tools.pending_upgrades > 0
            || self.bench.running
            || self.sleeper.scanning
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    // ------------------------------------------------------------------ network & game mode actions

    fn refresh_network_status(&mut self) {
        match network::get_status() {
            Ok(status) => {
                self.network.status = Some(status);
                self.network.status_error = None;
            }
            Err(err) => {
                self.network.status_error = Some(err);
            }
        }
        let saved = self
            .network
            .priority_adapter
            .clone()
            .or_else(network::load_priority_adapter);
        self.network.priority_adapter = self
            .network
            .status
            .as_ref()
            .and_then(|status| resolve_priority_adapter(status, saved));
        self.network.dns_backup_available = network::has_dns_backup();
        self.network.gaming_backup_available = network::has_gaming_backup();
        self.network.extra_backup_available = network::has_extra_backup();
    }

    /// Key (GUID when available, otherwise name) of the priority adapter for network jobs.
    fn priority_key(&self) -> Option<String> {
        self.network.priority_adapter.as_ref().map(|priority| {
            if priority.guid.is_empty() {
                priority.name.clone()
            } else {
                priority.guid.clone()
            }
        })
    }

    fn start_network_job(&mut self, ctx: &egui::Context, job: NetJob) {
        if self.network.action_running.is_some() {
            return;
        }
        let kind = job.kind();
        self.network.action_running = Some(kind);
        self.network.confirm = None;
        self.network.notice = None;
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        self.network.action_rx = Some(rx);
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("cleanboost-network".into())
            .spawn(move || {
                let result = job.run();
                let _ = tx.send(result);
                ctx.request_repaint();
            });
        if spawned.is_err() {
            self.network.action_rx = None;
            self.network.action_running = None;
            self.network.notice = Some(Notice {
                text: "Could not start the network worker thread.".to_string(),
                kind: NoticeKind::Error,
            });
        }
        self.update_tray_tooltip();
    }

    fn poll_network(&mut self) {
        let next = match &self.network.action_rx {
            Some(rx) => Some(rx.try_recv()),
            None => None,
        };
        match next {
            Some(Ok(result)) => {
                self.network.action_rx = None;
                self.network.action_running = None;
                match result {
                    Ok(text) => {
                        self.flyout.notice = Some((text.clone(), NoticeKind::Success));
                        self.network.notice = Some(Notice {
                            text,
                            kind: NoticeKind::Success,
                        });
                    }
                    Err(err) => {
                        self.flyout.notice = Some((err.clone(), NoticeKind::Error));
                        self.network.notice = Some(Notice {
                            text: err,
                            kind: NoticeKind::Error,
                        });
                    }
                }
                self.refresh_network_status();
                self.update_tray_tooltip();
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.network.action_rx = None;
                self.network.action_running = None;
                self.network.notice = Some(Notice {
                    text: "Network action stopped unexpectedly.".to_string(),
                    kind: NoticeKind::Error,
                });
                self.refresh_network_status();
                self.update_tray_tooltip();
            }
            _ => {}
        }

        loop {
            let next = match &self.network.ping_rx {
                Some(rx) => Some(rx.try_recv()),
                None => None,
            };
            match next {
                Some(Ok(PingEvent::Started { index, total, label })) => {
                    self.network.ping_progress =
                        Some(format!("Testing {label} ({}/{total})...", index + 1));
                }
                Some(Ok(PingEvent::Done(stats))) => {
                    self.network.ping_results.push(stats);
                }
                Some(Ok(PingEvent::Finished { error })) => {
                    self.network.ping_rx = None;
                    self.network.ping_running = false;
                    self.network.ping_progress = None;
                    if let Some(err) = error {
                        self.network.ping_notice = Some(Notice {
                            text: err,
                            kind: NoticeKind::Error,
                        });
                    }
                    break;
                }
                Some(Err(mpsc::TryRecvError::Empty)) => break,
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    self.network.ping_rx = None;
                    self.network.ping_running = false;
                    self.network.ping_progress = None;
                    break;
                }
                None => break,
            }
        }
    }

    fn start_ping_test(&mut self, ctx: &egui::Context) {
        if self.network.ping_running {
            return;
        }
        self.network.ping_results.clear();
        self.network.ping_notice = None;
        self.network.ping_progress = Some("Preparing...".to_string());

        let mut targets: Vec<PingTarget> = Vec::new();
        let priority = self.priority_key();
        if let Some(gateway) = self
            .network
            .status
            .as_ref()
            .and_then(|s| s.gateway_for(priority.as_deref()))
        {
            targets.push(PingTarget {
                label: "Gateway".to_string(),
                host: gateway.to_string(),
                addr: gateway,
            });
        }
        targets.push(PingTarget {
            label: "Cloudflare".to_string(),
            host: "1.1.1.1".to_string(),
            addr: Ipv4Addr::new(1, 1, 1, 1),
        });
        targets.push(PingTarget {
            label: "Google".to_string(),
            host: "8.8.8.8".to_string(),
            addr: Ipv4Addr::new(8, 8, 8, 8),
        });

        let custom = self.network.custom_host.trim().to_string();
        if !custom.is_empty() {
            match network::resolve_host(&custom) {
                Ok(addr) => {
                    let host = if custom == addr.to_string() {
                        custom
                    } else {
                        format!("{custom} ({addr})")
                    };
                    targets.push(PingTarget {
                        label: "Custom".to_string(),
                        host,
                        addr,
                    });
                }
                Err(err) => {
                    self.network.ping_notice = Some(Notice {
                        text: err,
                        kind: NoticeKind::Warn,
                    });
                }
            }
        }

        self.network.ping_running = true;
        let (tx, rx) = mpsc::channel::<PingEvent>();
        self.network.ping_rx = Some(rx);
        let ctx = ctx.clone();
        let total = targets.len();
        let spawned = std::thread::Builder::new()
            .name("cleanboost-ping".into())
            .spawn(move || {
                for (index, target) in targets.iter().enumerate() {
                    let _ = tx.send(PingEvent::Started {
                        index,
                        total,
                        label: target.label.clone(),
                    });
                    ctx.request_repaint();
                    let stats = network::ping_target(target, 6, Duration::from_millis(200), 700);
                    let _ = tx.send(PingEvent::Done(stats));
                    ctx.request_repaint();
                }
                let _ = tx.send(PingEvent::Finished { error: None });
                ctx.request_repaint();
            });
        if spawned.is_err() {
            self.network.ping_rx = None;
            self.network.ping_running = false;
            self.network.ping_progress = None;
            self.network.ping_notice = Some(Notice {
                text: "Could not start the ping test.".to_string(),
                kind: NoticeKind::Error,
            });
        }
    }

    fn toggle_gamemode(&mut self, ctx: &egui::Context) {
        if self.gamemode.busy {
            return;
        }
        let enabling = !self.gamemode.enabled;
        self.gamemode.busy = true;
        self.gamemode.notice = None;
        let (tx, rx) = mpsc::channel::<GameModeOutcome>();
        self.gamemode.rx = Some(rx);
        let mut game_process = self.gamemode.game_process.trim().to_string();
        if enabling && game_process.is_empty() {
            let detected = if self.gamemode.running_procs.is_empty() {
                gamelib::detect_running(&self.gamemode.game_library)
            } else {
                gamelib::detect_running_in(&self.gamemode.game_library, &self.gamemode.running_procs)
            };
            if let Some(entry) = detected {
                game_process = entry.name.clone();
                self.gamemode.game_process = game_process.clone();
            }
        }
        let config = self.gamemode.config.clone();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("cleanboost-gamemode".into())
            .spawn(move || {
                let outcome = if enabling {
                    let arg = if game_process.is_empty() {
                        None
                    } else {
                        Some(game_process.as_str())
                    };
                    match gamemode::enable(arg, &config) {
                        Ok(state) => GameModeOutcome::Enabled(state),
                        Err(err) => GameModeOutcome::Failed(err),
                    }
                } else {
                    match gamemode::disable() {
                        Ok(report) => GameModeOutcome::Disabled(report),
                        Err(err) => GameModeOutcome::Failed(err),
                    }
                };
                let _ = tx.send(outcome);
                ctx.request_repaint();
            });
        if spawned.is_err() {
            self.gamemode.rx = None;
            self.gamemode.busy = false;
            self.gamemode.notice = Some(Notice {
                text: "Could not start the Game Mode worker thread.".to_string(),
                kind: NoticeKind::Error,
            });
        }
    }

    fn poll_gamemode(&mut self) {
        let next = match &self.gamemode.rx {
            Some(rx) => Some(rx.try_recv()),
            None => None,
        };
        match next {
            Some(Ok(outcome)) => {
                self.gamemode.rx = None;
                self.gamemode.busy = false;
                match outcome {
                    GameModeOutcome::Enabled(state) => {
                        self.gamemode.enabled = true;
                        let text = game_mode_enabled_text(&state);
                        let kind = if state.notes.is_empty() {
                            NoticeKind::Success
                        } else {
                            NoticeKind::Warn
                        };
                        self.gamemode.notice = Some(Notice { text: text.clone(), kind });
                        self.flyout.notice = Some((text, kind));
                        self.gamemode.summary = Some(state);
                    }
                    GameModeOutcome::Disabled(report) => {
                        self.gamemode.enabled = false;
                        self.gamemode.summary = None;
                        let text = game_mode_disabled_text(&report);
                        let kind = if report.notes.is_empty() {
                            NoticeKind::Success
                        } else {
                            NoticeKind::Warn
                        };
                        self.gamemode.notice = Some(Notice { text: text.clone(), kind });
                        self.flyout.notice = Some((text, kind));
                    }
                    GameModeOutcome::Failed(err) => {
                        self.flyout.notice = Some((err.clone(), NoticeKind::Error));
                        self.gamemode.notice = Some(Notice {
                            text: err,
                            kind: NoticeKind::Error,
                        });
                    }
                }
                self.sync_tray_gamemode();
                self.gamemode.next_bg_refresh = std::time::Instant::now();
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.gamemode.rx = None;
                self.gamemode.busy = false;
                self.gamemode.notice = Some(Notice {
                    text: "Game Mode action stopped unexpectedly.".to_string(),
                    kind: NoticeKind::Error,
                });
                self.sync_tray_gamemode();
            }
            _ => {}
        }
    }

    fn sync_tray_gamemode(&self) {
        self.update_tray_tooltip();
    }

    fn update_tray_tooltip(&self) {
        let Some(tray) = &self.tray else {
            return;
        };
        let mut status = String::from("CleanBoost");
        if self.gamemode.enabled {
            status.push_str(" - Game Mode ON");
        }
        if self.cleaner.cleaning {
            status.push_str(" - cleaning");
        }
        if self.monitor.memopt_running {
            status.push_str(" - optimizing memory");
        }
        if self.network.action_running.is_some() {
            status.push_str(" - network repair");
        }
        let _ = tray.set_tooltip(Some(status));
    }

    // ------------------------------------------------------------------ tray flyout panel

    fn handle_tray_click(&mut self, ctx: &egui::Context) {
        let visible = !self.hidden && ctx.input(|i| i.viewport().visible()).unwrap_or(true);
        if !self.flyout.mode && visible {
            // The main window is already open: just bring it to the front.
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            return;
        }
        if self.flyout.mode && self.flyout.visible {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.flyout.visible = false;
            return;
        }
        self.show_flyout(ctx);
    }

    fn show_flyout(&mut self, ctx: &egui::Context) {
        let now = std::time::Instant::now();
        if !self.flyout.mode {
            if self.flyout.hwnd != 0 {
                unsafe {
                    let handle = HWND(self.flyout.hwnd as *mut c_void);
                    let mut rect = RECT::default();
                    if GetWindowRect(handle, &mut rect).is_ok() {
                        self.flyout.prev_main_rect =
                            Some((rect.left, rect.top, rect.right, rect.bottom));
                    }
                }
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop));
            ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(false));
            self.flyout.mode = true;
        }
        let target_height = flyout_desired_height(&self.flyout.notice);
        self.flyout.requested_height = target_height;
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
            FLYOUT_W,
            target_height,
        )));
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        self.hidden = false;
        self.flyout.visible = true;
        self.flyout.was_focused = false;
        self.flyout.shown_at = now;
        self.flyout.last_mem_refresh = None;
        self.refresh_flyout_memory();
        ctx.request_repaint();
    }

    fn open_main_window(&mut self, ctx: &egui::Context) {
        if self.flyout.mode {
            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(egui::WindowLevel::Normal));
            ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(true));
            set_tool_window(self.flyout.hwnd, false);
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(1120.0, 760.0)));
            self.flyout.restore_main_pending = true;
            self.flyout.mode = false;
            self.flyout.visible = false;
        }
        self.hidden = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    fn refresh_flyout_memory(&mut self) {
        let (total, used) = memopt::memory_status();
        self.flyout.mem_total = total;
        self.flyout.mem_used = used;
        self.flyout.last_mem_refresh = Some(std::time::Instant::now());
    }

    /// Docks the borderless panel just above the taskbar (bottom-right of the work area) and
    /// keeps it out of the taskbar. Uses the actual window DPI derived from its size.
    fn place_flyout(&mut self) {
        if self.flyout.hwnd == 0 {
            return;
        }
        unsafe {
            let handle = HWND(self.flyout.hwnd as *mut c_void);
            let mut rect = RECT::default();
            if GetWindowRect(handle, &mut rect).is_err() {
                return;
            }
            let w = (rect.right - rect.left).max(1);
            let h = (rect.bottom - rect.top).max(1);
            let mut work = RECT::default();
            let ok = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&mut work as *mut RECT).cast::<c_void>()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok();
            if ok && work.right > work.left && work.bottom > work.top && w <= (FLYOUT_W * 2.0) as i32 {
                let scale = (w as f32 / FLYOUT_W).max(1.0);
                let margin = (10.0 * scale) as i32;
                let target_x = (work.right - w - margin).max(work.left + margin);
                let target_y = (work.bottom - h - margin).max(work.top + margin);
                if (rect.left - target_x).abs() > 2 || (rect.top - target_y).abs() > 2 {
                    let topmost = HWND(-1isize as *mut c_void);
                    let _ = SetWindowPos(
                        handle,
                        Some(topmost),
                        target_x,
                        target_y,
                        w,
                        h,
                        SWP_NOACTIVATE,
                    );
                }
            }
        }
        set_tool_window(self.flyout.hwnd, true);
    }

    fn poll_flyout(&mut self, ctx: &egui::Context) {
        if self.flyout.visible {
            let desired = flyout_desired_height(&self.flyout.notice);
            if (desired - self.flyout.requested_height).abs() > 0.5 {
                self.flyout.requested_height = desired;
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                    FLYOUT_W, desired,
                )));
            }
            self.place_flyout();
            let refresh_due = self
                .flyout
                .last_mem_refresh
                .map(|t| t.elapsed() >= Duration::from_millis(600))
                .unwrap_or(true);
            if refresh_due {
                self.refresh_flyout_memory();
            }
            if self.flyout.mem_total > 0 {
                let target =
                    (self.flyout.mem_used as f32 / self.flyout.mem_total as f32).clamp(0.0, 1.0);
                self.disp_mem += (target - self.disp_mem) * 0.2;
                if (target - self.disp_mem).abs() < 0.002 {
                    self.disp_mem = target;
                }
            }
            let focused = ctx.input(|i| i.viewport().focused);
            if focused == Some(true) {
                self.flyout.was_focused = true;
            }
            if self.flyout.was_focused
                && self.flyout.shown_at.elapsed() > Duration::from_millis(450)
                && focused == Some(false)
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.flyout.visible = false;
            }
        }
        if self.flyout.restore_main_pending && !self.flyout.mode {
            self.flyout.restore_main_pending = false;
            if self.flyout.hwnd != 0 {
                if let Some((left, top, right, bottom)) = self.flyout.prev_main_rect {
                    unsafe {
                        let handle = HWND(self.flyout.hwnd as *mut c_void);
                        let _ = SetWindowPos(
                            handle,
                            None,
                            left,
                            top,
                            right - left,
                            bottom - top,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
            }
        }
    }

    /// Blocks until a running Game Mode action finishes, then restores everything if needed.
    /// Used on exit so optimizations are never left behind.
    fn restore_gamemode_blocking(&mut self) {
        if self.gamemode.busy {
            if let Some(rx) = self.gamemode.rx.take() {
                let deadline = std::time::Instant::now() + Duration::from_secs(6);
                loop {
                    let now = std::time::Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let wait = (deadline - now).min(Duration::from_millis(250));
                    match rx.recv_timeout(wait) {
                        Ok(GameModeOutcome::Enabled(_)) => {
                            self.gamemode.enabled = true;
                            break;
                        }
                        Ok(GameModeOutcome::Disabled(_)) => {
                            self.gamemode.enabled = false;
                            break;
                        }
                        Ok(GameModeOutcome::Failed(_)) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            }
            self.gamemode.busy = false;
            self.gamemode.rx = None;
        }
        if self.gamemode.enabled || gamemode::is_active() {
            if gamemode::disable().is_ok() {
                self.gamemode.enabled = false;
                self.gamemode.summary = None;
            }
        }
        let _ = sleeper::wake_all();
    }

    fn poll_scan(&mut self) {
        loop {
            let next = match &self.cleaner.scan_rx {
                Some(rx) => Some(rx.try_recv()),
                None => None,
            };
            match next {
                Some(Ok(result)) => {
                    self.cleaner.results.insert(result.id, result);
                }
                Some(Err(mpsc::TryRecvError::Empty)) => break,
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    self.cleaner.scan_rx = None;
                    self.cleaner.scanning = false;
                    self.cleaner.scanned_once = true;
                    break;
                }
                None => break,
            }
        }
    }

    fn poll_clean(&mut self, ctx: &egui::Context) {
        let next = match &self.cleaner.clean_rx {
            Some(rx) => Some(rx.try_recv()),
            None => None,
        };
        match next {
            Some(Ok(outcome)) => {
                self.cleaner.clean_rx = None;
                self.cleaner.cleaning = false;
                self.cleaner.sessions = quarantine::list_sessions();
                self.cleaner.confirm_empty = false;

                let mut text = if outcome.moved > 0 {
                    format!(
                        "Moved {} files ({}) to Quarantine.",
                        outcome.moved,
                        format_bytes(outcome.bytes)
                    )
                } else if let Some(first_error) = outcome.errors.first() {
                    format!("Could not clean: {first_error}")
                } else if outcome.failed > 0 {
                    "No files could be moved. They may be in use by another program.".to_string()
                } else {
                    "No files were found to clean.".to_string()
                };
                if outcome.moved > 0 && outcome.failed > 0 {
                    text.push_str(&format!(
                        " {} files were in use or could not be moved and were left untouched.",
                        outcome.failed
                    ));
                }
                let kind = if outcome.moved > 0 {
                    if outcome.failed > 0 {
                        NoticeKind::Warn
                    } else {
                        NoticeKind::Success
                    }
                } else {
                    NoticeKind::Warn
                };
                self.cleaner.notice = Some(Notice { text: text.clone(), kind });
                self.flyout.notice = Some((text, kind));
                self.update_tray_tooltip();

                // Refresh sizes/contents right away.
                self.start_scan(ctx);
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.cleaner.clean_rx = None;
                self.cleaner.cleaning = false;
                self.cleaner.notice = Some(Notice {
                    text: "Cleaning stopped unexpectedly.".to_string(),
                    kind: NoticeKind::Error,
                });
                self.update_tray_tooltip();
            }
            _ => {}
        }
    }

    fn poll_restore(&mut self) {
        let next = match &self.cleaner.restore_rx {
            Some(rx) => Some(rx.try_recv()),
            None => None,
        };
        match next {
            Some(Ok(outcome)) => {
                self.cleaner.restore_rx = None;
                self.cleaner.restoring = false;
                self.cleaner.sessions = quarantine::list_sessions();

                let mut text = if outcome.restored > 0 {
                    format!(
                        "Restored {} files ({}) to their original folders.",
                        outcome.restored,
                        format_bytes(outcome.bytes)
                    )
                } else {
                    "No files could be restored.".to_string()
                };
                if outcome.failed > 0 {
                    text.push_str(&format!(
                        " {} files failed to restore (original location unavailable or file in use).",
                        outcome.failed
                    ));
                }
                let kind = if outcome.restored > 0 {
                    if outcome.failed > 0 {
                        NoticeKind::Warn
                    } else {
                        NoticeKind::Success
                    }
                } else {
                    NoticeKind::Error
                };
                self.cleaner.notice = Some(Notice { text, kind });
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.cleaner.restore_rx = None;
                self.cleaner.restoring = false;
                self.cleaner.notice = Some(Notice {
                    text: "Restore stopped unexpectedly.".to_string(),
                    kind: NoticeKind::Error,
                });
            }
            _ => {}
        }
    }

    fn poll_memopt(&mut self) {
        let next = match &self.monitor.memopt_rx {
            Some(rx) => Some(rx.try_recv()),
            None => None,
        };
        match next {
            Some(Ok(result)) => {
                self.monitor.memopt_rx = None;
                self.monitor.memopt_running = false;
                let freed = result.freed();
                let (text, kind) = if freed > 0 {
                    (
                        format!(
                            "Memory optimized: freed {}, trimmed {} processes{}.",
                            format_bytes(freed as u64),
                            result.trimmed_ok,
                            if result.standby_purged { ", standby list purged" } else { "" }
                        ),
                        NoticeKind::Success,
                    )
                } else {
                    (
                        format!("Memory optimized: trimmed {} processes.", result.trimmed_ok),
                        NoticeKind::Info,
                    )
                };
                self.flyout.notice = Some((text, kind));
                self.monitor.memopt_last = Some(result);
                self.monitor.memopt_error = None;
                self.update_tray_tooltip();
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.monitor.memopt_rx = None;
                self.monitor.memopt_running = false;
                self.monitor.memopt_error =
                    Some("Memory optimization did not finish.".to_string());
                self.update_tray_tooltip();
            }
            _ => {}
        }
    }

    fn start_quick_clean(&mut self, ctx: &egui::Context) {
        if self.cleaner.cleaning || self.cleaner.scanning || self.cleaner.restoring {
            return;
        }
        let selected_ids: Vec<&'static str> = CATEGORIES
            .iter()
            .enumerate()
            .filter(|(idx, _)| self.cleaner.checked.get(*idx).copied().unwrap_or(false))
            .map(|(_, category)| category.id)
            .collect();
        if selected_ids.is_empty() {
            self.cleaner.notice = Some(Notice {
                text: "No categories are ticked for cleaning. Open CleanBoost and tick at least one category."
                    .to_string(),
                kind: NoticeKind::Warn,
            });
            return;
        }
        self.cleaner.results.clear();
        self.cleaner.cleaning = true;
        self.cleaner.confirm_empty = false;
        self.cleaner.notice = None;
        let (tx, rx) = mpsc::channel::<CleanOutcome>();
        self.cleaner.clean_rx = Some(rx);
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("cleanboost-quickclean".into())
            .spawn(move || {
                let mut batches: Vec<FileBatch> = Vec::new();
                for id in selected_ids {
                    let result = cleaner::scan(id);
                    if !result.files.is_empty() {
                        batches.push(FileBatch {
                            category: id.to_string(),
                            files: result.files.into_iter().map(|f| f.path).collect(),
                        });
                    }
                }
                let outcome = quarantine::quarantine_files(&batches);
                let _ = tx.send(outcome);
                ctx.request_repaint();
            });
        if spawned.is_err() {
            self.cleaner.clean_rx = None;
            self.cleaner.cleaning = false;
            self.cleaner.notice = Some(Notice {
                text: "Could not start the Quick Clean worker thread.".to_string(),
                kind: NoticeKind::Error,
            });
        }
        self.update_tray_tooltip();
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        if self.cleaner.scanning || self.cleaner.cleaning {
            return;
        }
        self.cleaner.results.clear();
        self.cleaner.scanning = true;
        let (tx, rx) = mpsc::channel::<ScanResult>();
        self.cleaner.scan_rx = Some(rx);
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("cleanboost-scan".into())
            .spawn(move || {
                for category in CATEGORIES {
                    let result = cleaner::scan(category.id);
                    if tx.send(result).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
    }

    fn start_clean(&mut self, ctx: &egui::Context) {
        if self.cleaner.cleaning || self.cleaner.scanning {
            return;
        }
        let mut batches: Vec<FileBatch> = Vec::new();
        let mut file_count = 0usize;
        for (idx, category) in CATEGORIES.iter().enumerate() {
            if !self.cleaner.checked.get(idx).copied().unwrap_or(false) {
                continue;
            }
            if let Some(result) = self.cleaner.results.get(category.id) {
                if !result.files.is_empty() {
                    file_count += result.files.len();
                    batches.push(FileBatch {
                        category: category.id.to_string(),
                        files: result.files.iter().map(|f| f.path.clone()).collect(),
                    });
                }
            }
        }
        if file_count == 0 {
            self.cleaner.notice = Some(Notice {
                text: "Nothing selected to clean. Run a scan first or tick a category that has files."
                    .to_string(),
                kind: NoticeKind::Warn,
            });
            return;
        }

        self.cleaner.cleaning = true;
        self.cleaner.confirm_empty = false;
        let (tx, rx) = mpsc::channel::<CleanOutcome>();
        self.cleaner.clean_rx = Some(rx);
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("cleanboost-clean".into())
            .spawn(move || {
                let outcome = quarantine::quarantine_files(&batches);
                let _ = tx.send(outcome);
                ctx.request_repaint();
            });
        self.update_tray_tooltip();
    }

    fn start_restore(&mut self, ctx: &egui::Context, session_id: String) {
        if self.cleaner.restoring {
            return;
        }
        self.cleaner.restoring = true;
        self.cleaner.confirm_empty = false;
        let (tx, rx) = mpsc::channel::<RestoreOutcome>();
        self.cleaner.restore_rx = Some(rx);
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("cleanboost-restore".into())
            .spawn(move || {
                let outcome = quarantine::restore_session(&session_id);
                let _ = tx.send(outcome);
                ctx.request_repaint();
            });
    }

    fn empty_quarantine_now(&mut self) {
        if self.cleaner.cleaning || self.cleaner.restoring {
            return;
        }
        self.cleaner.confirm_empty = false;
        match quarantine::empty_quarantine() {
            Ok(()) => {
                self.cleaner.sessions = quarantine::list_sessions();
                self.cleaner.notice = Some(Notice {
                    text: "Quarantine emptied. Those files can no longer be restored.".to_string(),
                    kind: NoticeKind::Info,
                });
            }
            Err(err) => {
                self.cleaner.notice = Some(Notice {
                    text: err,
                    kind: NoticeKind::Error,
                });
            }
        }
    }

    fn start_memopt(&mut self, ctx: &egui::Context) {
        if self.monitor.memopt_running {
            return;
        }
        self.monitor.memopt_running = true;
        self.monitor.memopt_error = None;
        let (tx, rx) = mpsc::channel::<MemOptResult>();
        self.monitor.memopt_rx = Some(rx);
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("cleanboost-memopt".into())
            .spawn(move || {
                let result = memopt::optimize_memory();
                let _ = tx.send(result);
                ctx.request_repaint();
            });
        self.update_tray_tooltip();
    }

    // ------------------------------------------------------------------ startup & tools actions

    fn startup_action(&mut self, id: String, enable: bool) {
        let result = if enable {
            startup::enable(&id)
        } else {
            startup::disable(&id)
        };
        self.startup.notice = Some(match result {
            Ok(()) => Notice {
                text: if enable {
                    "Startup item enabled.".to_string()
                } else {
                    "Startup item disabled. You can re-enable it here at any time.".to_string()
                },
                kind: NoticeKind::Success,
            },
            Err(err) => Notice {
                text: err,
                kind: NoticeKind::Error,
            },
        });
        self.startup.items = startup::list();
    }

    fn ensure_tools_loaded(&mut self) {
        if !self.tools.apps_loaded {
            self.tools.apps = tools::installed_apps();
            self.tools.apps_loaded = true;
        }
        self.tools.reg_backup_available = registry::has_backup();
    }

    fn poll_tools(&mut self) {
        let next = match &self.tools.disk_rx {
            Some(rx) => Some(rx.try_recv()),
            None => None,
        };
        match next {
            Some(Ok(result)) => {
                self.tools.disk_rx = None;
                self.tools.disk_scanning = false;
                match result {
                    Ok(analysis) => {
                        self.tools.disk_result = Some(analysis);
                        self.tools.disk_notice = None;
                    }
                    Err(err) => {
                        self.tools.disk_notice = Some(Notice {
                            text: err,
                            kind: NoticeKind::Error,
                        });
                    }
                }
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.tools.disk_rx = None;
                self.tools.disk_scanning = false;
            }
            _ => {}
        }

        let next = match &self.tools.dup_rx {
            Some(rx) => Some(rx.try_recv()),
            None => None,
        };
        match next {
            Some(Ok(result)) => {
                self.tools.dup_rx = None;
                self.tools.dup_scanning = false;
                match result {
                    Ok(groups) => {
                        let empty = groups.is_empty();
                        self.tools.dup_groups = groups;
                        self.tools.dup_notice = if empty {
                            Some(Notice {
                                text: "No duplicates of 1 MB or larger were found.".to_string(),
                                kind: NoticeKind::Info,
                            })
                        } else {
                            None
                        };
                    }
                    Err(err) => {
                        self.tools.dup_notice = Some(Notice {
                            text: err,
                            kind: NoticeKind::Error,
                        });
                    }
                }
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.tools.dup_rx = None;
                self.tools.dup_scanning = false;
            }
            _ => {}
        }

        loop {
            let next = match &self.tools.winget_rx {
                Some(rx) => Some(rx.try_recv()),
                None => None,
            };
            match next {
                Some(Ok(WingetEvent::Listed(result))) => {
                    self.tools.winget_rx = None;
                    self.tools.winget_checking = false;
                    match result {
                        Ok(packages) => {
                            let count = packages.len();
                            self.tools.packages = packages;
                            self.tools.updater_notice = Some(Notice {
                                text: if count == 0 {
                                    "Everything winget manages is up to date.".to_string()
                                } else {
                                    format!("{count} update(s) available via winget.")
                                },
                                kind: NoticeKind::Info,
                            });
                        }
                        Err(err) => {
                            self.tools.updater_notice = Some(Notice {
                                text: err,
                                kind: NoticeKind::Error,
                            });
                        }
                    }
                }
                Some(Ok(WingetEvent::Upgraded { id, result })) => {
                    match result {
                        Ok(text) => {
                            self.tools.packages.retain(|pkg| pkg.id != id);
                            self.tools.updater_notice = Some(Notice {
                                text,
                                kind: NoticeKind::Success,
                            });
                        }
                        Err(err) => {
                            self.tools.updater_notice = Some(Notice {
                                text: err,
                                kind: NoticeKind::Error,
                            });
                        }
                    }
                    self.tools.pending_upgrades = self.tools.pending_upgrades.saturating_sub(1);
                    if self.tools.pending_upgrades == 0 {
                        self.tools.winget_rx = None;
                        break;
                    }
                }
                Some(Err(mpsc::TryRecvError::Empty)) => break,
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    self.tools.winget_checking = false;
                    self.tools.pending_upgrades = 0;
                    self.tools.winget_rx = None;
                    break;
                }
                None => break,
            }
        }
    }

    fn start_disk_scan(&mut self, ctx: &egui::Context) {
        if self.tools.disk_scanning {
            return;
        }
        let root = PathBuf::from(self.tools.disk_root.trim());
        if self.tools.disk_root.trim().is_empty() {
            self.tools.disk_notice = Some(Notice {
                text: "Enter a folder to analyze.".to_string(),
                kind: NoticeKind::Warn,
            });
            return;
        }
        self.tools.disk_scanning = true;
        self.tools.disk_notice = None;
        self.tools.disk_progress.store(0, Ordering::Relaxed);
        let progress = Arc::clone(&self.tools.disk_progress);
        let (tx, rx) = mpsc::channel::<Result<tools::DiskAnalysis, String>>();
        self.tools.disk_rx = Some(rx);
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("cleanboost-disk".into())
            .spawn(move || {
                let result = tools::analyze_disk(&root, &progress);
                let _ = tx.send(result);
                ctx.request_repaint();
            });
    }

    fn start_dup_scan(&mut self, ctx: &egui::Context) {
        if self.tools.dup_scanning {
            return;
        }
        if self.tools.dup_root.trim().is_empty() {
            self.tools.dup_notice = Some(Notice {
                text: "Enter a folder to scan.".to_string(),
                kind: NoticeKind::Warn,
            });
            return;
        }
        let root = PathBuf::from(self.tools.dup_root.trim());
        self.tools.dup_scanning = true;
        self.tools.dup_notice = None;
        self.tools.dup_groups.clear();
        self.tools.dup_progress.store(0, Ordering::Relaxed);
        let progress = Arc::clone(&self.tools.dup_progress);
        let (tx, rx) = mpsc::channel::<Result<Vec<tools::DuplicateGroup>, String>>();
        self.tools.dup_rx = Some(rx);
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("cleanboost-dupes".into())
            .spawn(move || {
                let result = tools::find_duplicates(&root, 1024 * 1024, &progress);
                let _ = tx.send(result);
                ctx.request_repaint();
            });
    }

    fn start_winget_check(&mut self, ctx: &egui::Context) {
        if self.tools.winget_checking || self.tools.pending_upgrades > 0 {
            return;
        }
        self.tools.winget_checking = true;
        self.tools.updater_notice = None;
        let (tx, rx) = mpsc::channel::<WingetEvent>();
        self.tools.winget_rx = Some(rx);
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("cleanboost-winget".into())
            .spawn(move || {
                let result = tools::list_upgrades();
                let _ = tx.send(WingetEvent::Listed(result));
                ctx.request_repaint();
            });
    }

    fn start_winget_upgrade(&mut self, ctx: &egui::Context, ids: Vec<String>) {
        if ids.is_empty() || self.tools.pending_upgrades > 0 || self.tools.winget_checking {
            return;
        }
        self.tools.pending_upgrades = ids.len();
        self.tools.updater_notice = None;
        let (tx, rx) = mpsc::channel::<WingetEvent>();
        self.tools.winget_rx = Some(rx);
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("cleanboost-upgrade".into())
            .spawn(move || {
                for id in ids {
                    let result = tools::upgrade(&id);
                    if tx
                        .send(WingetEvent::Upgraded { id, result })
                        .is_err()
                    {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
    }

    // ------------------------------------------------------------------ sleeper

    fn poll_sleeper(&mut self) {
        let next = match &self.sleeper.rx {
            Some(rx) => Some(rx.try_recv()),
            None => None,
        };
        match next {
            Some(Ok(apps)) => {
                self.sleeper.rx = None;
                self.sleeper.scanning = false;
                self.sleeper.apps = apps;
                self.sleeper.last_scan = Some(std::time::Instant::now());
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.sleeper.rx = None;
                self.sleeper.scanning = false;
                self.sleeper.last_scan = Some(std::time::Instant::now());
            }
            _ => {}
        }
    }

    fn start_sleeper_scan(&mut self, ctx: &egui::Context) {
        if self.sleeper.scanning {
            return;
        }
        self.sleeper.scanning = true;
        let (tx, rx) = mpsc::channel::<Vec<sleeper::AppUsage>>();
        self.sleeper.rx = Some(rx);
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("cleanboost-sleeper-scan".into())
            .spawn(move || {
                let apps = sleeper::scan_usage();
                let _ = tx.send(apps);
                ctx.request_repaint();
            });
        if spawned.is_err() {
            self.sleeper.scanning = false;
            self.sleeper.rx = None;
            self.sleeper.notice = Some(Notice {
                text: "Could not start the Sleeper scan.".to_string(),
                kind: NoticeKind::Error,
            });
        }
    }

    fn sleeper_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let time = ui.ctx().input(|i| i.time) as f32;
        let mut do_scan = false;
        let mut sleep_target: Option<String> = None;
        let mut wake_target: Option<String> = None;
        let mut wake_all = false;
        let mut config = self.sleeper.config.clone();
        let mut icon_cache = std::mem::take(&mut self.icon_cache);
        let fallback_icon = self.fallback_icon.id();
        let sleeping = sleeper::sleeping_count();

        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                page_header(
                    ui,
                    time,
                    "Sleeper",
                    "Detects background applications using high or medium resources and puts them to sleep (suspends them) so they stop using CPU, memory and disk until you wake them.",
                );
                if let Some(notice) = &self.sleeper.notice {
                    notice_bar(ui, notice);
                    ui.add_space(12.0);
                }
                panel_pad(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(display_text("Automatic sleep", 14.5, TEXT));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if button(ui, "Wake all", Btn::Secondary, sleeping > 0).clicked() {
                                wake_all = true;
                            }
                            ui.add_space(4.0);
                            if button(
                                ui,
                                if self.sleeper.scanning { "Scanning..." } else { "Scan now" },
                                Btn::Ghost,
                                !self.sleeper.scanning,
                            )
                            .clicked()
                            {
                                do_scan = true;
                            }
                        });
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        checkbox(ui, &mut config.auto_sleep);
                        ui.label(
                            RichText::new("Auto-sleep windowless high usage apps in the background (every 8 seconds)")
                                .size(12.5)
                                .color(TEXT),
                        );
                    });
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        let mut medium = config.include_medium;
                        ui.add_enabled_ui(config.auto_sleep, |ui| {
                            checkbox(ui, &mut medium);
                            ui.label(
                                RichText::new("Also auto-sleep medium usage apps")
                                    .size(12.5)
                                    .color(if config.auto_sleep { TEXT } else { TEXT_3 }),
                            );
                        });
                        config.include_medium = medium;
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!(
                            "{sleeping} process(es) asleep  ·  auto-sleep only targets windowless background apps; the foreground app, system processes and the Game Mode game are never slept"
                        ))
                        .size(11.5)
                        .color(TEXT_3),
                    );
                });
                ui.add_space(12.0);
                panel_plain(ui, |ui| {
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(16, 12))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(display_text("Background apps", 14.5, TEXT));
                                if self.sleeper.scanning {
                                    ui.add_space(6.0);
                                    ui.spinner();
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let high = self
                                        .sleeper
                                        .apps
                                        .iter()
                                        .filter(|a| a.tier == sleeper::UsageTier::High)
                                        .count();
                                    let medium = self
                                        .sleeper
                                        .apps
                                        .iter()
                                        .filter(|a| a.tier == sleeper::UsageTier::Medium)
                                        .count();
                                    ui.label(
                                        RichText::new(format!("{high} high  ·  {medium} medium"))
                                            .size(11.5)
                                            .family(mono_family())
                                            .color(TEXT_2),
                                    );
                                });
                            });
                        });
                    if self.sleeper.apps.is_empty() {
                        hairline_soft(ui);
                        egui::Frame::NONE
                            .inner_margin(Margin::symmetric(16, 12))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(
                                    RichText::new(if self.sleeper.scanning {
                                        "Scanning background apps..."
                                    } else {
                                        "No high or medium usage background apps detected."
                                    })
                                    .size(12.5)
                                    .color(TEXT_3),
                                );
                            });
                    } else {
                        for (i, app) in self.sleeper.apps.iter().enumerate() {
                            if i > 0 {
                                hairline_soft(ui);
                            }
                            egui::Frame::NONE
                                .inner_margin(Margin::symmetric(16, 8))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let (icon_rect, _) = ui.allocate_exact_size(
                                            egui::vec2(20.0, 20.0),
                                            egui::Sense::hover(),
                                        );
                                        let tex = exe_icon_texture(
                                            &ctx,
                                            &mut icon_cache,
                                            app.exe.as_deref(),
                                        );
                                        draw_icon(
                                            ui.painter(),
                                            icon_rect.shrink(1.0),
                                            tex,
                                            fallback_icon,
                                        );
                                        ui.add_space(2.0);
                                        ui.label(display_text(
                                            &app.name,
                                            13.0,
                                            if app.sleeping { TEXT_2 } else { TEXT },
                                        ));
                                        ui.label(
                                            RichText::new(if app.pids.len() > 1 {
                                                format!("{} processes", app.pids.len())
                                            } else {
                                                format!("PID {}", app.pid)
                                            })
                                            .size(11.5)
                                            .family(mono_family())
                                            .color(TEXT_3),
                                        );
                                        let tier_color = match app.tier {
                                            sleeper::UsageTier::High => WARN,
                                            sleeper::UsageTier::Medium => ACCENT_TEXT,
                                            sleeper::UsageTier::Low => TEXT_3,
                                        };
                                        let tier_text = app.tier.label();
                                        ui.label(RichText::new(tier_text).size(11.0).color(tier_color));
                                        if app.sleeping {
                                            ui.label(
                                                RichText::new("Sleeping")
                                                    .size(11.0)
                                                    .color(ACCENT_TEXT),
                                            );
                                        } else if app.has_window {
                                            ui.label(
                                                RichText::new("window")
                                                    .size(11.0)
                                                    .color(TEXT_3),
                                            );
                                        }
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if app.sleeping {
                                                if button(ui, "Wake", Btn::Secondary, true).clicked() {
                                                    wake_target = Some(app.name.clone());
                                                }
                                            } else if button(ui, "Sleep", Btn::Ghost, true).clicked() {
                                                sleep_target = Some(app.name.clone());
                                            }
                                            ui.add_space(8.0);
                                            ui.label(
                                                RichText::new(format!(
                                                    "{:.1}% CPU  ·  {}  ·  {}",
                                                    app.cpu_pct,
                                                    format_bytes(app.mem),
                                                    format_rate(app.disk_bps)
                                                ))
                                                .size(11.5)
                                                .family(mono_family())
                                                .color(TEXT_2),
                                            );
                                        });
                                    });
                                });
                        }
                    }
                });
            });

        self.icon_cache = icon_cache;
        if config != self.sleeper.config {
            if let Err(err) = sleeper::save_config(&config) {
                self.sleeper.notice = Some(Notice {
                    text: err,
                    kind: NoticeKind::Error,
                });
            }
            self.sleeper.config = config;
        }
        if do_scan {
            self.sleeper.last_scan = None;
            self.start_sleeper_scan(&ctx);
        }
        if wake_all {
            let resumed = sleeper::wake_all();
            self.sleeper.notice = Some(Notice {
                text: if resumed > 0 {
                    format!("Woke {resumed} app(s).")
                } else {
                    "No sleeping apps to wake.".to_string()
                },
                kind: if resumed > 0 {
                    NoticeKind::Success
                } else {
                    NoticeKind::Info
                },
            });
            self.sleeper.last_scan = None;
        }
        if let Some(name) = sleep_target {
            match sleeper::sleep_app(&name) {
                Ok(count) => {
                    self.sleeper.notice = Some(Notice {
                        text: format!(
                            "Slept {name} ({} process{}).",
                            count,
                            if count == 1 { "" } else { "es" }
                        ),
                        kind: NoticeKind::Success,
                    });
                }
                Err(err) => {
                    self.sleeper.notice = Some(Notice {
                        text: err,
                        kind: NoticeKind::Error,
                    });
                }
            }
            self.sleeper.last_scan = None;
        }
        if let Some(name) = wake_target {
            let resumed = sleeper::wake_app(&name);
            self.sleeper.notice = Some(Notice {
                text: if resumed > 0 {
                    format!(
                        "Woke {name} ({} process{}).",
                        resumed,
                        if resumed == 1 { "" } else { "es" }
                    )
                } else {
                    format!("{name} is no longer running.")
                },
                kind: NoticeKind::Success,
            });
            self.sleeper.last_scan = None;
        }
    }

    // ------------------------------------------------------------------ benchmark

    fn benchmark_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let time = ui.ctx().input(|i| i.time) as f32;
        let mut start = false;

        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                page_header(
                    ui,
                    time,
                    "Benchmark",
                    "Compares this PC with Game Mode off and on. Measures a synthetic frame-rate workload, frame times, scheduler responsiveness, network latency, DNS, disk throughput and system activity, then saves a report with graphs to Documents.",
                );
                ui.horizontal(|ui| {
                    let label = if self.bench.running {
                        "Benchmark running..."
                    } else if self.bench.report.is_some() {
                        "Run benchmark again"
                    } else {
                        "Run Game Mode benchmark"
                    };
                    if button(ui, label, Btn::Primary, !self.bench.running).clicked() {
                        start = true;
                    }
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Takes about a minute. Game Mode is switched on for the second phase and your previous settings are always restored afterwards. Avoid heavy tasks while it measures.",
                    )
                    .size(11.5)
                    .color(TEXT_3),
                );

                if self.bench.running {
                    ui.add_space(14.0);
                    panel_pad(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.add_space(4.0);
                            let stage = if self.bench.stage.is_empty() {
                                "Working..."
                            } else {
                                self.bench.stage.as_str()
                            };
                            ui.label(RichText::new(stage).size(13.5).color(TEXT));
                        });
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            let phases = [
                                ("Baseline", self.bench.baseline.is_some(), true),
                                (
                                    "Game Mode on",
                                    self.bench.second.is_some(),
                                    self.bench.baseline.is_some(),
                                ),
                            ];
                            for (label, done, started) in phases {
                                let (state, color) = if done {
                                    ("done", SUCCESS)
                                } else if started {
                                    ("running", ACCENT)
                                } else {
                                    ("waiting", TEXT_3)
                                };
                                status_line(
                                    ui,
                                    color,
                                    &format!("{label} ({state})"),
                                    if done || started { TEXT } else { TEXT_3 },
                                );
                                ui.add_space(16.0);
                            }
                        });
                        if let Some(base) = &self.bench.baseline {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(format!(
                                    "Baseline so far: {:.1} FPS avg, {:.1} FPS 1% low, scheduler P99 {:.2} ms, ping {:.1} ms",
                                    base.fps.avg_fps,
                                    base.fps.low1_fps,
                                    base.scheduler.p99_ms,
                                    base.net.targets.first().map(|t| t.avg_ms).unwrap_or(0.0)
                                ))
                                .size(12.0)
                                .family(mono_family())
                                .color(TEXT_2),
                            );
                        }
                        ui.add_space(8.0);
                        activity_bar(ui, time, 0.04);
                    });
                }

                if let Some(notice) = &self.bench.notice {
                    ui.add_space(12.0);
                    notice_bar(ui, notice);
                }

                if let Some(report) = &self.bench.report {
                    bench_report_ui(ui, report);
                } else if !self.bench.running {
                    ui.add_space(14.0);
                    panel_pad(ui, |ui| {
                        ui.label(RichText::new("What gets measured in each phase").size(13.0).color(TEXT));
                        ui.add_space(6.0);
                        for line in [
                            "Synthetic frame-rate workload: average FPS, 1% / 0.1% low FPS, frame-time P95 / P99 / max and a frame-time histogram.",
                            "Scheduler responsiveness: how late a 60 Hz ticker fires against a 16 ms target, including spikes above 5 ms.",
                            "Network: ICMP ping (gateway, 1.1.1.1, 8.8.8.8) with average, jitter, loss, min / max; the summary uses the first target that answers. DNS lookup is measured cold-cache (resolver cache flushed before every lookup, median of 3 hosts). Game Mode does not tune the network.",
                            "Disk: sequential 16 MB write with flush and read throughput.",
                            "System: CPU usage, memory used, process count and network / disk activity sampled every 300 ms.",
                            "Environment: active power plan, visual effects state and suspended background apps.",
                        ] {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("•").size(12.0).color(ACCENT));
                                ui.label(RichText::new(line).size(12.0).color(TEXT_2));
                            });
                        }
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "Results are shown below, saved as an HTML report with graphs and as raw JSON in Documents.",
                            )
                            .size(11.5)
                            .color(TEXT_3),
                        );
                    });
                }
            });

        if start {
            self.start_benchmark(&ctx);
        }
    }

    fn poll_bench(&mut self) {
        loop {
            let Some(rx) = self.bench.rx.as_ref() else {
                break;
            };
            let msg = rx.try_recv();
            match msg {
                Ok(BenchEvent::Stage(stage)) => {
                    self.bench.stage = stage;
                }
                Ok(BenchEvent::PhaseDone(index, result)) => {
                    if index == 0 {
                        self.bench.baseline = Some(result);
                    } else {
                        self.bench.second = Some(result);
                    }
                    self.bench.stage = "Phase complete, continuing...".to_string();
                }
                Ok(BenchEvent::Finished(result)) => {
                    self.bench.running = false;
                    self.bench.rx = None;
                    self.bench.stage.clear();
                    match result {
                        Ok(report) => {
                            let mut text = match &report.html_path {
                                Some(html) => format!(
                                    "Benchmark finished. HTML report with graphs saved to {html} (raw data in the matching .json file next to it)."
                                ),
                                None => "Benchmark finished, but the report files could not be saved.".to_string(),
                            };
                            for note in &report.notes {
                                text.push(' ');
                                text.push_str(note);
                            }
                            let kind = if report.notes.is_empty() && report.html_path.is_some() {
                                NoticeKind::Success
                            } else {
                                NoticeKind::Warn
                            };
                            self.bench.notice = Some(Notice { text, kind });
                            self.bench.report = Some(report);
                            self.gamemode.enabled = gamemode::is_active();
                            self.gamemode.summary = None;
                            self.gamemode.next_bg_refresh = std::time::Instant::now();
                            self.sync_tray_gamemode();
                        }
                        Err(err) => {
                            self.bench.notice = Some(Notice {
                                text: format!("Benchmark failed: {err}"),
                                kind: NoticeKind::Error,
                            });
                        }
                    }
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.bench.running = false;
                    self.bench.rx = None;
                    self.bench.stage.clear();
                    if self.bench.report.is_none() {
                        self.bench.notice = Some(Notice {
                            text: "The benchmark stopped unexpectedly.".to_string(),
                            kind: NoticeKind::Error,
                        });
                    }
                    self.gamemode.enabled = gamemode::is_active();
                    self.gamemode.next_bg_refresh = std::time::Instant::now();
                    self.sync_tray_gamemode();
                    break;
                }
            }
        }
    }

    fn start_benchmark(&mut self, ctx: &egui::Context) {
        if self.bench.running {
            return;
        }
        self.bench.running = true;
        self.bench.stage = "Preparing benchmark...".to_string();
        self.bench.baseline = None;
        self.bench.second = None;
        self.bench.report = None;
        self.bench.notice = None;

        let (tx, rx) = mpsc::channel::<BenchEvent>();
        self.bench.rx = Some(rx);
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("cleanboost-bench".into())
            .spawn(move || {
                benchmark::run(move |event| {
                    let _ = tx.send(event);
                    ctx.request_repaint();
                });
            });
        if spawned.is_err() {
            self.bench.running = false;
            self.bench.rx = None;
            self.bench.stage.clear();
            self.bench.notice = Some(Notice {
                text: "Could not start the benchmark thread.".to_string(),
                kind: NoticeKind::Error,
            });
        }
    }

    // ------------------------------------------------------------------ UI

    fn rail_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.add(egui::Image::new((self.logo_tex.id(), egui::vec2(38.0, 38.0))));
            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.add_space(3.0);
                ui.label(display_text("CleanBoost", 19.5, RAIL_TEXT));
                ui.label(RichText::new("Windows 11 toolkit").size(11.5).color(RAIL_MUTED));
            });
        });
        ui.add_space(26.0);

        for tab in [
            Tab::GameMode,
            Tab::Cleaner,
            Tab::Monitor,
            Tab::Sleeper,
            Tab::Network,
            Tab::Startup,
            Tab::Tools,
            Tab::Benchmark,
        ] {
            let label = match tab {
                Tab::GameMode => "Game Mode",
                Tab::Cleaner => "Cleaner",
                Tab::Monitor => "Monitor",
                Tab::Sleeper => "Sleeper",
                Tab::Network => "Network repair",
                Tab::Startup => "Startup",
                Tab::Tools => "Tools",
                Tab::Benchmark => "Benchmark",
            };
            if nav_item(ui, label, self.tab == tab) && self.tab != tab {
                self.tab = tab;
                if matches!(tab, Tab::Network) {
                    self.refresh_network_status();
                }
                if matches!(tab, Tab::Startup) {
                    self.startup.items = startup::list();
                }
                if matches!(tab, Tab::GameMode) {
                    self.gamemode.next_bg_refresh = std::time::Instant::now();
                    self.gamemode.auto_select = true;
                }
                if matches!(tab, Tab::Sleeper) {
                    self.sleeper.last_scan = None;
                }
                if matches!(tab, Tab::Tools) {
                    self.ensure_tools_loaded();
                }
                ui.ctx().request_repaint();
            }
            ui.add_space(2.0);
        }

        // Bottom status block, pinned to the base of the rail.
        let bottom_h = 102.0;
        let remaining = ui.available_height() - bottom_h;
        if remaining > 0.0 {
            ui.add_space(remaining);
        }
        let (line_rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
        ui.painter().rect_filled(line_rect, 0.0, RAIL_LINE);
        ui.add_space(12.0);
        let time = ui.ctx().input(|i| i.time) as f32;
        let card_w = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(egui::vec2(card_w, 62.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        let active = self.gamemode.enabled;
        let busy = self.gamemode.busy;
        let on = active || busy;
        let pulse = (time * 2.0).sin() * 0.5 + 0.5;
        let fill = if on {
            Color32::from_rgba_unmultiplied(13, 45, 54, 220)
        } else {
            Color32::from_rgb(22, 28, 35)
        };
        let border = if on {
            Color32::from_rgba_unmultiplied(35, 196, 218, (110.0 + 90.0 * pulse) as u8)
        } else {
            RAIL_LINE
        };
        painter.rect_filled(rect, CornerRadius::same(6), fill);
        painter.rect_stroke(
            rect,
            CornerRadius::same(6),
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        let dot = egui::pos2(rect.left() + 16.0, rect.top() + 19.0);
        if on {
            painter.circle_filled(
                dot,
                7.0 + pulse * 2.5,
                Color32::from_rgba_unmultiplied(35, 196, 218, (34.0 + 34.0 * pulse) as u8),
            );
        }
        painter.circle_filled(
            dot,
            3.8,
            if on { ACCENT } else { Color32::from_rgb(80, 93, 106) },
        );
        painter.text(
            egui::pos2(rect.left() + 28.0, rect.top() + 19.0),
            egui::Align2::LEFT_CENTER,
            "Game Mode",
            display_font(14.0),
            RAIL_TEXT,
        );
        let (state_text, state_color) = if active {
            ("ON", ACCENT_TEXT)
        } else if busy {
            ("...", ACCENT_TEXT)
        } else {
            ("OFF", RAIL_MUTED)
        };
        painter.text(
            egui::pos2(rect.right() - 12.0, rect.top() + 19.0),
            egui::Align2::RIGHT_CENTER,
            state_text,
            display_font(11.0),
            state_color,
        );
        let track = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 12.0, rect.top() + 36.0),
            egui::pos2(rect.right() - 12.0, rect.top() + 39.0),
        );
        painter.rect_filled(track, CornerRadius::same(1), READOUT_TRACK);
        if on {
            let frac = if active { 0.62 + 0.38 * pulse } else { 0.35 + 0.35 * pulse };
            let fill_rect = egui::Rect::from_min_max(
                track.min,
                egui::pos2(track.left() + track.width() * frac, track.bottom()),
            );
            painter.rect_filled(
                fill_rect,
                CornerRadius::same(1),
                Color32::from_rgba_unmultiplied(35, 196, 218, (190.0 + 50.0 * pulse) as u8),
            );
        }
        let sub = if active {
            "Performance profile running"
        } else if busy {
            "Applying changes..."
        } else {
            "Performance profile off"
        };
        painter.text(
            egui::pos2(rect.left() + 12.0, rect.top() + 50.0),
            egui::Align2::LEFT_CENTER,
            sub,
            body_font(10.5),
            if on { ACCENT_TEXT } else { RAIL_MUTED },
        );
        if active {
            ui.ctx().request_repaint_after(Duration::from_millis(80));
        }
        ui.add_space(8.0);
        ui.label(RichText::new("Version 1.0").size(11.0).color(RAIL_MUTED));
    }

    fn cleaner_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let time = ui.ctx().input(|i| i.time) as f32;

        let mut do_scan = false;
        let mut do_clean = false;
        let mut do_restore: Option<String> = None;
        let mut do_confirm_empty = false;
        let mut do_cancel_empty = false;
        let mut do_empty = false;

        let any_results = !self.cleaner.results.is_empty();
        let busy = self.cleaner.scanning || self.cleaner.cleaning || self.cleaner.restoring;
        let scanned_once = self.cleaner.scanned_once;

        let mut selected_bytes = 0u64;
        let mut selected_files = 0usize;
        for (idx, category) in CATEGORIES.iter().enumerate() {
            if !self.cleaner.checked.get(idx).copied().unwrap_or(false) {
                continue;
            }
            if let Some(result) = self.cleaner.results.get(category.id) {
                selected_bytes = selected_bytes.saturating_add(result.total_size);
                selected_files += result.files.len();
            }
        }
        let sessions_empty = self.cleaner.sessions.is_empty();
        let total_q_files: usize = self.cleaner.sessions.iter().map(|s| s.items.len()).sum();
        let total_q_bytes: u64 = self.cleaner.sessions.iter().map(|s| s.total_size).sum();
        let confirm_empty = self.cleaner.confirm_empty;

        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                page_header(
                    ui,
                    time,
                    "Cleaner",
                    "Review what can be removed, then move it to quarantine. Files stay restorable until you empty the quarantine.",
                );

                ui.horizontal(|ui| {
                    let scan_label = if self.cleaner.scanning {
                        "Scanning..."
                    } else if scanned_once {
                        "Scan again"
                    } else {
                        "Scan"
                    };
                    if button(
                        ui,
                        scan_label,
                        Btn::Primary,
                        !self.cleaner.scanning && !self.cleaner.cleaning,
                    )
                    .clicked()
                    {
                        do_scan = true;
                    }
                    ui.add_space(2.0);

                    let clean_label = if self.cleaner.cleaning {
                        "Moving files..."
                    } else {
                        "Move selected to quarantine"
                    };
                    let clean_enabled = any_results && selected_files > 0 && !busy;
                    if button(ui, clean_label, Btn::Secondary, clean_enabled).clicked() {
                        do_clean = true;
                    }
                    if busy {
                        ui.add_space(6.0);
                        ui.spinner();
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if any_results {
                            ui.label(
                                RichText::new(format!(
                                    "{} selected / {} files",
                                    format_bytes(selected_bytes),
                                    thousands(selected_files)
                                ))
                                .size(12.0)
                                .family(mono_family())
                                .color(TEXT_2),
                            );
                        }
                    });
                });

                if let Some(notice) = &self.cleaner.notice {
                    ui.add_space(12.0);
                    notice_bar(ui, notice);
                }

                if busy {
                    ui.add_space(10.0);
                    activity_bar(ui, time, if self.cleaner.scanning { 0.055 } else { 0.035 });
                }

                ui.add_space(14.0);
                panel_plain(ui, |ui| {
                    for idx in 0..CATEGORIES.len() {
                        if idx > 0 {
                            hairline_soft(ui);
                        }
                        self.category_row(ui, idx);
                    }
                });

                // ---------------------------------------------------------- Quarantine
                ui.add_space(24.0);
                ui.horizontal(|ui| {
                    ui.label(display_text("Quarantine", 17.0, TEXT));
                    if !sessions_empty {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "{} files / {}",
                                thousands(total_q_files),
                                format_bytes(total_q_bytes)
                            ))
                            .size(12.0)
                            .family(mono_family())
                            .color(TEXT_2),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !sessions_empty && !busy {
                            if confirm_empty {
                                if button(ui, "Confirm empty", Btn::Danger, true).clicked() {
                                    do_empty = true;
                                }
                                ui.add_space(2.0);
                                if button(ui, "Cancel", Btn::Ghost, true).clicked() {
                                    do_cancel_empty = true;
                                }
                            } else if button(ui, "Empty quarantine", Btn::Ghost, true).clicked() {
                                do_confirm_empty = true;
                            }
                        }
                    });
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Files you remove wait here until you empty the quarantine. Restore puts them back where they came from.",
                    )
                    .size(12.5)
                    .color(TEXT_2),
                );
                ui.add_space(8.0);

                if sessions_empty {
                    panel_pad(ui, |ui| {
                        ui.label(display_text("Quarantine is empty", 14.5, TEXT));
                        ui.label(
                            RichText::new(
                                "Files you clean from the list above appear here, with a one-click restore.",
                            )
                            .size(12.5)
                            .color(TEXT_2),
                        );
                    });
                } else {
                    panel_plain(ui, |ui| {
                        for (i, session) in self.cleaner.sessions.iter().enumerate() {
                            if i > 0 {
                                hairline_soft(ui);
                            }
                            egui::Frame::NONE
                                .inner_margin(Margin::symmetric(16, 11))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.label(display_text(
                                                &format!("Session {}", format_timestamp(session.created)),
                                                14.0,
                                                TEXT,
                                            ));
                                            ui.label(
                                                RichText::new(format!(
                                                    "{} files / {}",
                                                    thousands(session.items.len()),
                                                    format_bytes(session.total_size)
                                                ))
                                                .size(12.0)
                                                .family(mono_family())
                                                .color(TEXT_2),
                                            );
                                        });
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if button(ui, "Restore", Btn::Secondary, !busy).clicked() {
                                                do_restore = Some(session.id.clone());
                                            }
                                        });
                                    });
                                });
                        }
                    });
                }
            });

        if do_scan {
            self.start_scan(&ctx);
        }
        if do_clean {
            self.start_clean(&ctx);
        }
        if do_confirm_empty {
            self.cleaner.confirm_empty = true;
        }
        if do_cancel_empty {
            self.cleaner.confirm_empty = false;
        }
        if do_empty {
            self.empty_quarantine_now();
        }
        if let Some(session_id) = do_restore {
            self.start_restore(&ctx, session_id);
        }
    }

    fn category_row(&mut self, ui: &mut egui::Ui, idx: usize) {
        let category = &CATEGORIES[idx];
        let mut checked = self.cleaner.checked.get(idx).copied().unwrap_or(false);
        let scanned_once = self.cleaner.scanned_once;

        let (size_text, count_text, has_files) = match self.cleaner.results.get(category.id) {
            Some(result) => (
                format_bytes(result.total_size),
                if result.files.is_empty() {
                    "clean".to_string()
                } else {
                    format!("{} files", thousands(result.files.len()))
                },
                !result.files.is_empty(),
            ),
            None => (
                if scanned_once {
                    "no data".to_string()
                } else {
                    "-".to_string()
                },
                String::new(),
                false,
            ),
        };

        egui::Frame::NONE
            .inner_margin(Margin::symmetric(16, 10))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    checkbox(ui, &mut checked);
                    ui.add_space(6.0);
                    ui.label(display_text(category.name, 14.0, TEXT));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let size_color = if has_files && checked {
                            ACCENT_TEXT
                        } else if has_files {
                            TEXT
                        } else {
                            TEXT_3
                        };
                        ui.label(
                            RichText::new(size_text)
                                .size(13.0)
                                .family(mono_family())
                                .color(size_color),
                        );
                        if !count_text.is_empty() {
                            ui.add_space(4.0);
                            ui.label(RichText::new(count_text).size(11.5).color(TEXT_3));
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.add_space(24.0);
                    ui.label(RichText::new(category.description).size(12.0).color(TEXT_2));
                });
            });

        if let Some(slot) = self.cleaner.checked.get_mut(idx) {
            *slot = checked;
        }
    }

    fn monitor_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let snap = self.monitor.snapshot.take();
        let mut do_memopt = false;
        let time = ui.ctx().input(|i| i.time) as f32;

        page_header(
            ui,
            time,
            "Monitor",
            "Live CPU, memory, disk and network readings from this PC. Sampling only runs while this page is visible.",
        );

        let data = snap.as_ref();
        if let Some(s) = data {
            let t_cpu = (s.cpu_total / 100.0).clamp(0.0, 1.0);
            let t_mem = if s.mem_total > 0 {
                (s.mem_used as f32 / s.mem_total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let t_disk = if s.disk_total > 0 {
                ((s.disk_total - s.disk_free) as f32 / s.disk_total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            self.disp_cpu += (t_cpu - self.disp_cpu) * 0.18;
            self.disp_mem += (t_mem - self.disp_mem) * 0.18;
            self.disp_disk += (t_disk - self.disp_disk) * 0.18;
            if (t_cpu - self.disp_cpu).abs() < 0.002 {
                self.disp_cpu = t_cpu;
            }
            if (t_mem - self.disp_mem).abs() < 0.002 {
                self.disp_mem = t_mem;
            }
            if (t_disk - self.disp_disk).abs() < 0.002 {
                self.disp_disk = t_disk;
            }
        }
        let (cpu_value, cpu_sub, _) = match data {
            Some(s) => (
                format!("{:.0}%", s.cpu_total),
                format!("{} logical cores", s.cpu_count),
                Some((s.cpu_total / 100.0).clamp(0.0, 1.0)),
            ),
            None => ("-".to_string(), "collecting first sample".to_string(), None),
        };
        let (mem_value, mem_sub, _) = match data {
            Some(s) if s.mem_total > 0 => (
                format!("{:.0}%", s.mem_used as f64 / s.mem_total as f64 * 100.0),
                format!(
                    "{} used of {} ({} free)",
                    format_bytes(s.mem_used),
                    format_bytes(s.mem_total),
                    format_bytes(s.mem_available)
                ),
                Some((s.mem_used as f32 / s.mem_total as f32).clamp(0.0, 1.0)),
            ),
            _ => ("-".to_string(), "collecting first sample".to_string(), None),
        };
        let (disk_value, disk_sub, _) = match data {
            Some(s) if s.disk_total > 0 => {
                let used = s.disk_total.saturating_sub(s.disk_free);
                (
                    format!("{:.0}%", used as f64 / s.disk_total as f64 * 100.0),
                    format!(
                        "{} free of {}",
                        format_bytes(s.disk_free),
                        format_bytes(s.disk_total)
                    ),
                    Some((used as f32 / s.disk_total as f32).clamp(0.0, 1.0)),
                )
            }
            _ => ("-".to_string(), "collecting first sample".to_string(), None),
        };
        let cpu_frac = if data.is_some() { Some(self.disp_cpu) } else { None };
        let mem_frac = if data.is_some() { Some(self.disp_mem) } else { None };
        let disk_frac = if data.is_some() { Some(self.disp_disk) } else { None };
        let (net_value, net_sub) = match data {
            Some(s) => (
                format_rate(s.net_rx_bps),
                format!(
                    "Up {} / uptime {}",
                    format_rate(s.net_tx_bps),
                    format_uptime(s.uptime_secs)
                ),
            ),
            None => ("-".to_string(), "collecting first sample".to_string()),
        };

        // Instrument readout well.
        let slab = egui::Frame::NONE
            .fill(DEEP)
            .stroke(Stroke::new(1.0, HAIRLINE_SOFT))
            .corner_radius(CornerRadius::same(3))
            .inner_margin(Margin::symmetric(22, 16))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.columns(4, |cols| {
                    readout_col(&mut cols[0], "CPU", &cpu_value, 30.0, cpu_frac, &cpu_sub);
                    readout_col(&mut cols[1], "Memory", &mem_value, 30.0, mem_frac, &mem_sub);
                    readout_col(&mut cols[2], "Disk used", &disk_value, 30.0, disk_frac, &disk_sub);
                    readout_col(&mut cols[3], "Network down", &net_value, 23.0, None, &net_sub);
                });
            });
        {
            let inner = slab.response.rect.shrink2(egui::vec2(22.0, 16.0));
            let gap = ui.spacing().item_spacing.x;
            let col_w = (inner.width() - gap * 3.0) / 4.0;
            let painter = ui.painter();
            for k in 1..4 {
                let x = inner.left() + k as f32 * (col_w + gap) - gap / 2.0;
                painter.vline(x, inner.y_range(), Stroke::new(1.0, READOUT_TRACK));
            }
        }
        ui.add_space(12.0);

        // Memory optimizer
        let running = self.monitor.memopt_running;
        let last = self.monitor.memopt_last.as_ref();
        let error = self.monitor.memopt_error.as_deref();
        panel_pad(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(display_text("Memory optimizer", 14.5, TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if button(ui, "Optimize memory", Btn::Secondary, !running).clicked() {
                        do_memopt = true;
                    }
                    if running {
                        ui.add_space(6.0);
                        ui.spinner();
                        ui.label(RichText::new("Optimizing...").size(12.0).color(TEXT_2));
                    }
                });
            });
            ui.label(
                RichText::new(
                    "Trims background working sets and purges the Windows standby list. Apps stay open and reload data when needed.",
                )
                .size(12.5)
                .color(TEXT_2),
            );
            if let Some(result) = last {
                if !running {
                    ui.add_space(4.0);
                    let freed = result.freed();
                    let standby = if result.standby_purged {
                        ", standby list purged"
                    } else {
                        ""
                    };
                    let (text, color) = if freed > 0 {
                        (
                            format!(
                                "Freed {} and trimmed {} of {} processes{}.",
                                format_bytes(freed as u64),
                                result.trimmed_ok,
                                result.trimmed_attempted,
                                standby
                            ),
                            SUCCESS,
                        )
                    } else if freed == 0 {
                        (
                            format!(
                                "Memory use unchanged; trimmed {} of {} processes{}.",
                                result.trimmed_ok, result.trimmed_attempted, standby
                            ),
                            TEXT_2,
                        )
                    } else {
                        (
                            format!(
                                "Memory in use rose by {} during optimization; trimmed {} of {} processes{}.",
                                format_bytes((-freed) as u64),
                                result.trimmed_ok,
                                result.trimmed_attempted,
                                standby
                            ),
                            WARN,
                        )
                    };
                    ui.label(RichText::new(text).size(12.5).color(color));
                }
            }
            if let Some(err) = error {
                ui.add_space(4.0);
                ui.label(RichText::new(err).size(12.5).color(DANGER));
            }
        });

        ui.add_space(18.0);
        ui.horizontal(|ui| {
            ui.label(display_text("Processes", 17.0, TEXT));
            if let Some(s) = data {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("{} running", s.process_count))
                        .size(12.0)
                        .family(mono_family())
                        .color(TEXT_2),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                text_input(
                    ui,
                    &mut self.monitor.filter,
                    "Filter by name or PID",
                    230.0,
                    true,
                );
            });
        });
        ui.add_space(8.0);

        let Some(snapshot) = data else {
            panel_pad(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.add_space(4.0);
                    ui.label(RichText::new("Collecting first sample...").size(12.5).color(TEXT_2));
                });
            });
            self.monitor.snapshot = snap;
            if do_memopt {
                self.start_memopt(&ctx);
            }
            return;
        };

        let filter = self.monitor.filter.trim().to_lowercase();
        let mut rows: Vec<&ProcInfo> = snapshot
            .processes
            .iter()
            .filter(|p| {
                filter.is_empty()
                    || p.name_lower.contains(&filter)
                    || p.pid.to_string().contains(&filter)
            })
            .collect();

        let sort_col = self.monitor.sort_col;
        let sort_desc = self.monitor.sort_desc;
        rows.sort_by(|a, b| {
            let ord = match sort_col {
                SortCol::Name => a.name_lower.cmp(&b.name_lower),
                SortCol::Pid => a.pid.cmp(&b.pid),
                SortCol::Cpu => a
                    .cpu
                    .partial_cmp(&b.cpu)
                    .unwrap_or(std::cmp::Ordering::Equal),
                SortCol::Mem => a.mem.cmp(&b.mem),
                SortCol::Disk => a.disk_bps.cmp(&b.disk_bps),
            };
            if sort_desc { ord.reverse() } else { ord }
        });

        let scroll_h = (ui.available_height() - 46.0).max(150.0);
        let mut clicked_sort: Option<SortCol> = None;
        let mut icon_cache = std::mem::take(&mut self.icon_cache);
        let fallback_icon = self.fallback_icon.id();
        panel_plain(ui, |ui| {
            let table_w = ui.available_width();
            let pad = 16.0;
            let gap = 8.0;
            let inner_w = table_w - pad * 2.0;
            let pid_w = 58.0;
            let cpu_w = 66.0;
            let mem_w = 92.0;
            let disk_w = 108.0;
            let name_w = (inner_w - pid_w - cpu_w - mem_w - disk_w - gap * 4.0).max(150.0);
            let cols = ProcColumns {
                pad,
                gap,
                name_w,
                pid_w,
                cpu_w,
                mem_w,
                disk_w,
            };

            paint_process_header(ui, table_w, &cols, sort_col, sort_desc, &mut clicked_sort);

            if rows.is_empty() {
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.add_space(16.0);
                    ui.label(
                        RichText::new(if snapshot.processes.is_empty() {
                            "No processes reported yet."
                        } else {
                            "No processes match the filter."
                        })
                        .size(12.5)
                        .color(TEXT_2),
                    );
                });
                ui.add_space(16.0);
            } else {
                egui::ScrollArea::vertical()
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show_rows(ui, PROC_ROW_H, rows.len(), |ui, range| {
                        for i in range {
                            paint_process_row(
                                ui,
                                table_w,
                                &cols,
                                rows[i],
                                &ctx,
                                &mut icon_cache,
                                fallback_icon,
                            );
                        }
                    });
            }
        });

        if let Some(clicked) = clicked_sort {
            if self.monitor.sort_col == clicked {
                self.monitor.sort_desc = !self.monitor.sort_desc;
            } else {
                self.monitor.sort_col = clicked;
                self.monitor.sort_desc = matches!(clicked, SortCol::Cpu | SortCol::Mem | SortCol::Disk);
            }
        }

        self.icon_cache = icon_cache;
        self.monitor.snapshot = snap;
        if do_memopt {
            self.start_memopt(&ctx);
        }
    }

    fn network_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let time = ui.ctx().input(|i| i.time) as f32;

        let mut do_refresh = false;
        let mut do_ping = false;
        let mut do_quick = false;
        let mut do_restore_dns = false;
        let mut do_dns_preset: Option<usize> = None;
        let mut do_gaming_apply = false;
        let mut do_gaming_restore = false;
        let mut do_extra_apply = false;
        let mut do_extra_restore = false;
        let mut confirm_set: Option<NetAction> = None;
        let mut confirm_clear = false;
        let mut confirm_run: Option<NetAction> = None;
        let mut set_priority: Option<network::PriorityAdapter> = None;

        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                page_header(
                    ui,
                    time,
                    "Network repair",
                    "Test latency and jitter, fix common connection problems and switch DNS servers. Every change can be undone.",
                );

                if let Some(notice) = &self.network.notice {
                    notice_bar(ui, notice);
                    ui.add_space(12.0);
                }

                // ---------------------------------------------------------- Connection
                ui.horizontal(|ui| {
                    ui.label(display_text("Connection", 17.0, TEXT));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if button(ui, "Refresh", Btn::Ghost, true).clicked() {
                            do_refresh = true;
                        }
                    });
                });
                ui.add_space(6.0);

                let adapters: Vec<network::AdapterInfo> = self
                    .network
                    .status
                    .as_ref()
                    .map(|status| status.adapters.clone())
                    .unwrap_or_default();
                if !adapters.is_empty() {
                    panel_pad(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Priority adapter").size(12.5).color(TEXT_2));
                            ui.add_space(2.0);
                            for adapter in &adapters {
                                let selected = self
                                    .network
                                    .priority_adapter
                                    .as_ref()
                                    .map(|priority| {
                                        (!priority.guid.is_empty() && priority.guid == adapter.guid)
                                            || priority.name == adapter.name
                                    })
                                    .unwrap_or(false);
                                if button(
                                    ui,
                                    &adapter.name,
                                    if selected { Btn::Primary } else { Btn::Ghost },
                                    true,
                                )
                                .clicked()
                                    && !selected
                                {
                                    set_priority = Some(network::PriorityAdapter {
                                        name: adapter.name.clone(),
                                        guid: adapter.guid.clone(),
                                    });
                                }
                            }
                        });
                    });
                    ui.add_space(10.0);
                }

                if let Some(err) = &self.network.status_error {
                    notice_bar(
                        ui,
                        &Notice {
                            text: format!("Could not read the network status: {err}"),
                            kind: NoticeKind::Error,
                        },
                    );
                    ui.add_space(8.0);
                }

                match &self.network.status {
                    Some(status) if !status.adapters.is_empty() => {
                        panel_plain(ui, |ui| {
                            for (i, adapter) in status.adapters.iter().enumerate() {
                                if i > 0 {
                                    hairline_soft(ui);
                                }
                                egui::Frame::NONE
                                    .inner_margin(Margin::symmetric(16, 11))
                                    .show(ui, |ui| {
                                        ui.set_min_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.label(display_text(&adapter.name, 14.0, TEXT));
                                            ui.add_space(2.0);
                                            ui.label(
                                                RichText::new(if adapter.is_wireless {
                                                    "Wi-Fi"
                                                } else {
                                                    "Ethernet"
                                                })
                                                .size(12.0)
                                                .color(TEXT_2),
                                            );
                                            let is_priority = self
                                                .network
                                                .priority_adapter
                                                .as_ref()
                                                .map(|priority| {
                                                    (!priority.guid.is_empty()
                                                        && priority.guid == adapter.guid)
                                                        || priority.name == adapter.name
                                                })
                                                .unwrap_or(false);
                                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                if adapter.dns_is_static {
                                                    ui.label(
                                                        RichText::new("DNS configured manually")
                                                            .size(11.5)
                                                            .color(WARN),
                                                    );
                                                } else {
                                                    ui.label(
                                                        RichText::new("DNS automatic")
                                                            .size(11.5)
                                                            .color(TEXT_3),
                                                    );
                                                }
                                                if is_priority {
                                                    ui.add_space(8.0);
                                                    ui.label(
                                                        RichText::new("Priority")
                                                            .size(11.5)
                                                            .color(ACCENT_TEXT),
                                                    );
                                                }
                                            });
                                        });
                                        let gateway = adapter
                                            .gateway
                                            .clone()
                                            .unwrap_or_else(|| "none".to_string());
                                        let dns = if adapter.dns.is_empty() {
                                            "none".to_string()
                                        } else {
                                            adapter.dns.join(", ")
                                        };
                                        ui.label(
                                            RichText::new(format!(
                                                "IPv4 {}    Gateway {}    DNS {}",
                                                adapter.ipv4.join(", "),
                                                gateway,
                                                dns
                                            ))
                                            .size(12.0)
                                            .family(mono_family())
                                            .color(TEXT_2),
                                        );
                                        if !adapter.description.is_empty() {
                                            ui.label(
                                                RichText::new(&adapter.description)
                                                    .size(11.5)
                                                    .color(TEXT_3),
                                            );
                                        }
                                    });
                            }
                        });
                    }
                    Some(_) => {
                        panel_pad(ui, |ui| {
                            ui.label(display_text("No active IPv4 adapter", 14.5, TEXT));
                            ui.label(
                                RichText::new("Connect to a network, then press Refresh.")
                                    .size(12.5)
                                    .color(TEXT_2),
                            );
                        });
                    }
                    None => {
                        panel_pad(ui, |ui| {
                            ui.label(
                                RichText::new("No network status available.")
                                    .size(12.5)
                                    .color(TEXT_2),
                            );
                        });
                    }
                }
                ui.add_space(18.0);

                // ---------------------------------------------------------- Ping and jitter
                panel_pad(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(display_text("Ping and jitter test", 14.5, TEXT));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            text_input(
                                ui,
                                &mut self.network.custom_host,
                                "Custom host or IP (optional)",
                                240.0,
                                !self.network.ping_running,
                            );
                        });
                    });
                    ui.label(
                        RichText::new(
                            "Sends six pings to your gateway, Cloudflare (1.1.1.1), Google (8.8.8.8) and an optional host. Jitter matters most for smooth gameplay.",
                        )
                        .size(12.5)
                        .color(TEXT_2),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let running = self.network.ping_running;
                        let enabled = !running && self.network.action_running.is_none();
                        if button(
                            ui,
                            if running { "Testing..." } else { "Run ping test" },
                            Btn::Primary,
                            enabled,
                        )
                        .clicked()
                        {
                            do_ping = true;
                        }
                        if running {
                            ui.add_space(6.0);
                            ui.spinner();
                            if let Some(progress) = &self.network.ping_progress {
                                ui.label(RichText::new(progress).size(12.0).color(TEXT_2));
                            }
                        }
                    });

                    if let Some(notice) = &self.network.ping_notice {
                        ui.add_space(8.0);
                        notice_bar(ui, notice);
                    }

                    if !self.network.ping_results.is_empty() {
                        ui.add_space(10.0);
                        hairline_soft(ui);
                        ui.add_space(8.0);
                        egui::Grid::new("cb_ping_results")
                            .num_columns(7)
                            .spacing([18.0, 6.0])
                            .show(ui, |ui| {
                                for header in [
                                    "Target", "Host", "Loss", "Average", "Jitter", "Range",
                                    "Quality",
                                ] {
                                    ui.label(RichText::new(header).size(11.5).color(TEXT_3));
                                }
                                ui.end_row();
                                for row in &self.network.ping_results {
                                    ui.label(display_text(&row.label, 13.0, TEXT));
                                    ui.label(
                                        RichText::new(&row.host)
                                            .size(12.0)
                                            .family(mono_family())
                                            .color(TEXT_2),
                                    );
                                    let loss_color = if row.loss_pct > 0.0 { DANGER } else { TEXT };
                                    ui.label(
                                        RichText::new(format!("{:.0}%", row.loss_pct))
                                            .size(12.0)
                                            .family(mono_family())
                                            .color(loss_color),
                                    );
                                    if row.received > 0 {
                                        ui.label(
                                            RichText::new(format!("{:.1} ms", row.avg_ms))
                                                .size(12.0)
                                                .family(mono_family())
                                                .color(TEXT),
                                        );
                                        ui.label(
                                            RichText::new(format!("{:.1} ms", row.jitter_ms))
                                                .size(12.0)
                                                .family(mono_family())
                                                .color(TEXT),
                                        );
                                        ui.label(
                                            RichText::new(format!(
                                                "{:.0}-{:.0} ms",
                                                row.min_ms, row.max_ms
                                            ))
                                            .size(12.0)
                                            .family(mono_family())
                                            .color(TEXT_2),
                                        );
                                    } else {
                                        for _ in 0..3 {
                                            ui.label(
                                                RichText::new("-")
                                                    .size(12.0)
                                                    .family(mono_family())
                                                    .color(TEXT_3),
                                            );
                                        }
                                    }
                                    let quality = row.quality();
                                    let color = match quality {
                                        Quality::Good => SUCCESS,
                                        Quality::Fair => WARN,
                                        Quality::Poor => DANGER,
                                    };
                                    ui.label(display_text(quality.label(), 12.5, color));
                                    ui.end_row();
                                }
                            });
                    }
                });
                ui.add_space(12.0);

                // ---------------------------------------------------------- Quick repair
                panel_pad(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(display_text("Quick repair", 14.5, TEXT));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let running = self.network.action_running.as_ref()
                                == Some(&JobKind::QuickRepair);
                            let enabled = self.network.action_running.is_none()
                                && !self.network.ping_running;
                            if button(
                                ui,
                                if running { "Repairing..." } else { "Run quick repair" },
                                Btn::Secondary,
                                enabled,
                            )
                            .clicked()
                            {
                                do_quick = true;
                            }
                            if running {
                                ui.add_space(6.0);
                                ui.spinner();
                            }
                        });
                    });
                    ui.label(
                        RichText::new(
                            "Flushes the DNS resolver cache and clears the ARP cache. Safe to run at any time; no reconnect or restart needed.",
                        )
                        .size(12.5)
                        .color(TEXT_2),
                    );
                });
                ui.add_space(12.0);

                // ---------------------------------------------------------- DNS presets
                panel_pad(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(display_text("DNS servers", 14.5, TEXT));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let running = self.network.action_running.as_ref()
                                == Some(&JobKind::RestoreDns);
                            let enabled = self.network.action_running.is_none()
                                && !self.network.ping_running
                                && self.network.dns_backup_available;
                            if button(ui, "Restore original DNS", Btn::Ghost, enabled).clicked() {
                                do_restore_dns = true;
                            }
                            if running {
                                ui.add_space(6.0);
                                ui.spinner();
                            }
                        });
                    });
                    ui.label(
                        RichText::new(
                            "Change the IPv4 DNS servers of the priority adapter. Your current settings are saved the first time you apply a preset.",
                        )
                        .size(12.5)
                        .color(TEXT_2),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        for (idx, preset) in network::DNS_PRESETS.iter().enumerate() {
                            let running = self.network.action_running.as_ref()
                                == Some(&JobKind::ApplyDns(idx));
                            let enabled = self.network.action_running.is_none()
                                && !self.network.ping_running;
                            let label = format!(
                                "{}  {} / {}",
                                preset.name, preset.primary, preset.secondary
                            );
                            if button(ui, &label, Btn::Secondary, enabled)
                                .on_hover_text(preset.note)
                                .clicked()
                            {
                                do_dns_preset = Some(idx);
                            }
                            if running {
                                ui.add_space(4.0);
                                ui.spinner();
                            }
                        }
                    });
                    if let Some(kind) = &self.network.action_running {
                        if matches!(kind, JobKind::ApplyDns(_) | JobKind::RestoreDns) {
                            ui.add_space(6.0);
                            ui.label(RichText::new(job_label(kind)).size(12.0).color(ACCENT_TEXT));
                        }
                    }
                });
                ui.add_space(12.0);

                // ---------------------------------------------------------- Gaming latency tweaks
                panel_pad(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(display_text("Gaming latency tweaks", 14.5, TEXT));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let running_restore = self.network.action_running.as_ref()
                                == Some(&JobKind::RestoreGamingTweaks);
                            let running_apply = self.network.action_running.as_ref()
                                == Some(&JobKind::ApplyGamingTweaks);
                            let busy = self.network.action_running.is_some()
                                || self.network.ping_running;
                            if self.network.gaming_backup_available {
                                if button(
                                    ui,
                                    if running_restore {
                                        "Restoring..."
                                    } else {
                                        "Restore tweaks"
                                    },
                                    Btn::Ghost,
                                    !busy,
                                )
                                .clicked()
                                {
                                    do_gaming_restore = true;
                                }
                                if running_restore {
                                    ui.add_space(4.0);
                                    ui.spinner();
                                }
                            } else {
                                if button(
                                    ui,
                                    if running_apply {
                                        "Applying..."
                                    } else {
                                        "Apply gaming tweaks"
                                    },
                                    Btn::Secondary,
                                    !busy,
                                )
                                .clicked()
                                {
                                    do_gaming_apply = true;
                                }
                                if running_apply {
                                    ui.add_space(4.0);
                                    ui.spinner();
                                }
                            }
                        });
                    });
                    ui.label(
                        RichText::new(
                            "Disables TCP delayed ACK and Nagle's algorithm on the priority adapter (TcpAckFrequency=1, TCPNoDelay=1). Most modern games use UDP, so results vary by game; measure with the ping test above. Restart the game or Windows afterwards.",
                        )
                        .size(12.5)
                        .color(TEXT_2),
                    );
                });
                ui.add_space(12.0);

                // ---------------------------------------------------------- Experimental network tweaks
                panel_pad(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(display_text("Experimental network tweaks", 14.5, TEXT));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let running_restore = self.network.action_running.as_ref()
                                == Some(&JobKind::RestoreExtraTweaks);
                            let running_apply = self.network.action_running.as_ref()
                                == Some(&JobKind::ApplyExtraTweaks);
                            let busy = self.network.action_running.is_some()
                                || self.network.ping_running;
                            if self.network.extra_backup_available {
                                if button(
                                    ui,
                                    if running_restore {
                                        "Restoring..."
                                    } else {
                                        "Restore tweaks"
                                    },
                                    Btn::Ghost,
                                    !busy,
                                )
                                .clicked()
                                {
                                    do_extra_restore = true;
                                }
                                if running_restore {
                                    ui.add_space(4.0);
                                    ui.spinner();
                                }
                            } else {
                                if button(
                                    ui,
                                    if running_apply {
                                        "Applying..."
                                    } else {
                                        "Apply experimental tweaks"
                                    },
                                    Btn::Secondary,
                                    !busy,
                                )
                                .clicked()
                                {
                                    do_extra_apply = true;
                                }
                                if running_apply {
                                    ui.add_space(4.0);
                                    ui.spinner();
                                }
                            }
                        });
                    });
                    ui.label(
                        RichText::new(
                            "Prefers IPv4 over IPv6, disables the legacy NetworkThrottlingIndex and lowers the multimedia network reservation to 10. These are unproven for ping and may hurt in some setups; a reboot is required and everything can be restored.",
                        )
                        .size(12.5)
                        .color(TEXT_2),
                    );
                });
                ui.add_space(12.0);

                // ---------------------------------------------------------- Advanced repairs
                panel_plain(ui, |ui| {
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(16, 13))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(display_text("Advanced repairs", 14.5, TEXT));
                            ui.label(
                                RichText::new(
                                    "These briefly disconnect the network or need a restart. Click a button, then confirm.",
                                )
                                .size(12.5)
                                .color(TEXT_2),
                            );
                        });

                    let busy = self.network.action_running.is_some() || self.network.ping_running;
                    let confirm = self.network.confirm;
                    let rows: [(&str, &str, &str, NetAction); 4] = [
                        (
                            "Renew IP address",
                            "Requests a fresh DHCP lease. The connection drops for a few seconds.",
                            "Renew IP",
                            NetAction::RenewDhcp,
                        ),
                        (
                            "Restart network adapters",
                            "Disables and re-enables the priority adapter. The connection drops for a few seconds.",
                            "Restart adapters",
                            NetAction::RestartAdapter,
                        ),
                        (
                            "Reset Winsock catalog",
                            "Repairs broken socket entries, often caused by VPN or proxy tools. A restart is required.",
                            "Reset Winsock",
                            NetAction::ResetWinsock,
                        ),
                        (
                            "Reset TCP/IP stack",
                            "Restores the TCP/IP configuration to Windows defaults. A restart is required.",
                            "Reset TCP/IP",
                            NetAction::ResetTcpIp,
                        ),
                    ];

                    for (title, desc, label, action) in rows {
                        hairline_soft(ui);
                        egui::Frame::NONE
                            .inner_margin(Margin::symmetric(16, 10))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(display_text(title, 13.5, TEXT));
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if confirm == Some(action) {
                                            if button(ui, "Confirm", Btn::Danger, true).clicked() {
                                                confirm_run = Some(action);
                                            }
                                            ui.add_space(2.0);
                                            if button(ui, "Cancel", Btn::Ghost, true).clicked() {
                                                confirm_clear = true;
                                            }
                                        } else if button(ui, label, Btn::Ghost, !busy).clicked() {
                                            confirm_set = Some(action);
                                        }
                                    });
                                });
                                ui.label(RichText::new(desc).size(12.0).color(TEXT_2));
                            });
                    }

                    if let Some(kind) = &self.network.action_running {
                        if matches!(
                            kind,
                            JobKind::ResetWinsock
                                | JobKind::ResetTcpIp
                                | JobKind::RenewDhcp
                                | JobKind::RestartAdapter
                        ) {
                            hairline_soft(ui);
                            egui::Frame::NONE
                                .inner_margin(Margin::symmetric(16, 10))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new(job_label(kind)).size(12.0).color(ACCENT_TEXT),
                                        );
                                    });
                                });
                        }
                    }
                });

            });

        if let Some(priority) = set_priority {
            if let Err(err) = network::save_priority_adapter(&priority) {
                self.network.notice = Some(Notice {
                    text: err,
                    kind: NoticeKind::Warn,
                });
            }
            self.network.priority_adapter = Some(priority);
        }
        if do_refresh {
            self.refresh_network_status();
        }
        if do_ping {
            self.start_ping_test(&ctx);
        }
        if do_quick {
            self.start_network_job(&ctx, NetJob::QuickRepair);
        }
        if let Some(idx) = do_dns_preset {
            self.start_network_job(&ctx, NetJob::ApplyDns(idx, self.priority_key()));
        }
        if do_restore_dns {
            self.start_network_job(&ctx, NetJob::RestoreDns);
        }
        if do_gaming_apply {
            self.start_network_job(&ctx, NetJob::ApplyGamingTweaks(self.priority_key()));
        }
        if do_gaming_restore {
            self.start_network_job(&ctx, NetJob::RestoreGamingTweaks);
        }
        if do_extra_apply {
            self.start_network_job(&ctx, NetJob::ApplyExtraTweaks);
        }
        if do_extra_restore {
            self.start_network_job(&ctx, NetJob::RestoreExtraTweaks);
        }
        if confirm_clear {
            self.network.confirm = None;
        }
        if let Some(action) = confirm_set {
            self.network.confirm = Some(action);
        }
        if let Some(action) = confirm_run {
            self.network.confirm = None;
            let job = match action {
                NetAction::RenewDhcp => Some(NetJob::RenewDhcp),
                NetAction::ResetWinsock => Some(NetJob::ResetWinsock),
                NetAction::ResetTcpIp => Some(NetJob::ResetTcpIp),
                NetAction::RestartAdapter => {
                    let priority = self.priority_key();
                    let status = self.network.status.as_ref();
                    let focused = status.and_then(|s| s.adapter_for(priority.as_deref()));
                    let names: Vec<String> = focused
                        .map(|adapter| vec![adapter.name.clone()])
                        .unwrap_or_else(|| {
                            status
                                .map(|s| s.adapters.iter().map(|a| a.name.clone()).collect())
                                .unwrap_or_default()
                        });
                    if names.is_empty() {
                        self.network.notice = Some(Notice {
                            text: "No active network adapter was found to restart.".to_string(),
                            kind: NoticeKind::Warn,
                        });
                        None
                    } else {
                        Some(NetJob::RestartAdapter(names))
                    }
                }
            };
            if let Some(job) = job {
                self.start_network_job(&ctx, job);
            }
        }
    }

    fn gamemode_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut toggle = false;
        let enabled = self.gamemode.enabled;
        let busy = self.gamemode.busy;
        let time = ui.ctx().input(|i| i.time) as f32;
        let page_h = ui.available_height();
        let hero_h = (page_h - 22.0).clamp(420.0, 560.0);
        let mut icon_cache = std::mem::take(&mut self.icon_cache);
        let fallback_icon = self.fallback_icon.id();
        let bg_apps = self.gamemode.bg_apps.clone();
        let library = self.gamemode.game_library.clone();
        let running_procs = self.gamemode.running_procs.clone();
        let selected_game = self.gamemode.game_process.trim().to_string();
        let detected_running = self.gamemode.detected_running.clone();
        let mut proc_filter = std::mem::take(&mut self.gamemode.proc_filter);
        let mut select_game: Option<(String, Option<PathBuf>)> = None;
        let mut clear_game = false;
        let mut forget_game = false;
        let mut refresh_procs = false;
        let mut cfg = self.gamemode.config.clone();
        let editable_profile = !enabled && !busy;
        let mut reset_profile = false;

        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                // ---------------------------------------------------------- Hero
                let (hero_rect, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), hero_h),
                    egui::Sense::hover(),
                );
                let center = egui::pos2(hero_rect.center().x, hero_rect.top() + hero_h * 0.46);
                let button_r = 88.0f32;
                let btn_rect =
                    egui::Rect::from_center_size(center, egui::vec2(button_r * 2.0, button_r * 2.0));
                let btn_resp = ui.interact(
                    btn_rect,
                    ui.scope_id().with("hero_toggle"),
                    egui::Sense::click(),
                );
                let hovered = btn_resp.hovered();
                if hovered {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if btn_resp.clicked() {
                    toggle = true;
                }

                let painter = ui.painter_at(hero_rect);
                let speed = if busy { 3.2 } else { 1.0 };
                let spin = time * speed;
                for radius in [146.0f32, 164.0] {
                    painter.circle_stroke(center, radius, Stroke::new(1.0, HAIRLINE_SOFT));
                }
                let pulse = (time * 1.5).sin() * 0.5 + 0.5;
                let halo_alpha = if enabled { 30.0 + 22.0 * pulse } else { 10.0 + 8.0 * pulse };
                painter.circle_filled(
                    center,
                    104.0 + pulse * 3.0,
                    Color32::from_rgba_unmultiplied(35, 196, 218, halo_alpha as u8),
                );
                let ring_color = if enabled || busy {
                    ACCENT
                } else {
                    Color32::from_rgb(72, 112, 126)
                };
                let a1 = spin * 0.55;
                draw_arc(&painter, center, 132.0, a1, 1.25, Stroke::new(2.5, ring_color));
                draw_arc(
                    &painter,
                    center,
                    132.0,
                    a1 + std::f32::consts::PI,
                    0.45,
                    Stroke::new(1.5, ring_color.gamma_multiply(0.55)),
                );
                let a2 = -spin * 0.38 + 1.1;
                draw_arc(
                    &painter,
                    center,
                    154.0,
                    a2,
                    0.85,
                    Stroke::new(
                        1.6,
                        ring_color.gamma_multiply(if enabled { 0.75 } else { 0.5 }),
                    ),
                );
                let a3 = spin * 0.85 + 3.9;
                painter.circle_filled(
                    egui::pos2(center.x + 116.0 * a3.cos(), center.y + 116.0 * a3.sin()),
                    3.2,
                    if enabled || busy { ACCENT } else { ring_color },
                );

                let body = if hovered { SURFACE_2 } else { SURFACE };
                painter.circle_filled(center, button_r, body);
                painter.circle_filled(center, button_r - 9.0, DEEP);
                let border = if hovered || enabled || busy {
                    ACCENT
                } else {
                    Color32::from_rgb(72, 86, 100)
                };
                painter.circle_stroke(center, button_r - 1.0, Stroke::new(2.5, border));
                let glyph_color = if enabled || busy || hovered { ACCENT_TEXT } else { TEXT };
                draw_arc(
                    &painter,
                    center,
                    27.0,
                    -std::f32::consts::FRAC_PI_2 + 0.62,
                    std::f32::consts::TAU - 1.24,
                    Stroke::new(4.0, glyph_color),
                );
                painter.line_segment(
                    [
                        egui::pos2(center.x, center.y - 37.0),
                        egui::pos2(center.x, center.y - 3.0),
                    ],
                    Stroke::new(4.0, glyph_color),
                );

                painter.text(
                    egui::pos2(hero_rect.center().x, hero_rect.top() + 18.0),
                    egui::Align2::CENTER_CENTER,
                    "Game Mode",
                    display_font(15.0),
                    TEXT_2,
                );
                let (status, color) = if busy {
                    ("Working", READOUT_MUTED)
                } else if enabled {
                    ("Active", ACCENT_TEXT)
                } else {
                    ("Off", TEXT)
                };
                painter.text(
                    egui::pos2(center.x, center.y + 156.0),
                    egui::Align2::CENTER_CENTER,
                    status,
                    display_font(30.0),
                    color,
                );
                let sub = if busy {
                    "Applying changes safely..."
                } else if enabled {
                    "Click to turn off and restore everything"
                } else {
                    "Click to apply the full performance profile"
                };
                painter.text(
                    egui::pos2(center.x, center.y + 188.0),
                    egui::Align2::CENTER_CENTER,
                    sub,
                    body_font(12.5),
                    TEXT_2,
                );
                if let Some(notice) = &self.gamemode.notice {
                    ui.add_space(12.0);
                    notice_bar(ui, notice);
                }

                if enabled {
                    if let Some(state) = &self.gamemode.summary {
                        ui.add_space(14.0);
                        panel_plain(ui, |ui| {
                            egui::Frame::NONE
                                .inner_margin(Margin::symmetric(16, 12))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.label(display_text("Applied optimizations", 14.5, TEXT));
                                });
                            hairline_soft(ui);
                            egui::Frame::NONE
                                .inner_margin(Margin::symmetric(16, 10))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    if cfg.power_plan {
                                        if state.power_plan_high {
                                            summary_line(
                                                ui,
                                                SUCCESS,
                                                if state.power_plan_prev.is_some() {
                                                    "Power plan switched to High performance"
                                                } else {
                                                    "Power plan: High performance (already active)"
                                                },
                                            );
                                        } else {
                                            summary_line(ui, WARN, "Power plan could not be switched");
                                        }
                                    }

                                    if cfg.visual_effects {
                                        if state.visual_changed() {
                                            summary_line(
                                                ui,
                                                SUCCESS,
                                                "Visual effects and animations turned off",
                                            );
                                        } else {
                                            summary_line(ui, TEXT_3, "Visual effects were already off");
                                        }
                                    }

                                    if cfg.game_dvr {
                                        if state.dvr_changed() {
                                            summary_line(
                                                ui,
                                                SUCCESS,
                                                "Game DVR and background recording turned off",
                                            );
                                        } else {
                                            summary_line(ui, TEXT_3, "Game DVR was already disabled");
                                        }
                                    }

                                    if cfg.background_apps {
                                        if !state.suspended.is_empty() {
                                            let names: Vec<&str> =
                                                state.suspended.iter().map(|s| s.name.as_str()).collect();
                                            let shown = if names.len() > 6 {
                                                format!(
                                                    "{} and {} more",
                                                    names[..6].join(", "),
                                                    names.len() - 6
                                                )
                                            } else {
                                                names.join(", ")
                                            };
                                            summary_line(
                                                ui,
                                                SUCCESS,
                                                &format!(
                                                    "Paused {} background {}: {}",
                                                    state.suspended.len(),
                                                    if state.suspended.len() == 1 { "app" } else { "apps" },
                                                    shown
                                                ),
                                            );
                                        } else {
                                            summary_line(
                                                ui,
                                                TEXT_3,
                                                "No known background apps are running to pause",
                                            );
                                        }
                                    }

                                    if cfg.game_priority {
                                        if let Some(game) = &state.requested_game {
                                            if state.game_found {
                                                if !state.priorities.is_empty() {
                                                    let plural = if state.priorities.len() == 1 { "" } else { "es" };
                                                    summary_line(
                                                        ui,
                                                        SUCCESS,
                                                        &format!(
                                                            "Raised priority of {game} ({} process{plural})",
                                                            state.priorities.len()
                                                        ),
                                                    );
                                                } else {
                                                    summary_line(
                                                        ui,
                                                        SUCCESS,
                                                        &format!("{game} already runs at high priority"),
                                                    );
                                                }
                                            } else if cfg.auto_maintain {
                                                summary_line(
                                                    ui,
                                                    TEXT_2,
                                                    &format!("Waiting for {game} to start; it gets High priority automatically"),
                                                );
                                            } else {
                                                summary_line(
                                                    ui,
                                                    WARN,
                                                    &format!("{game} was not running, priority boost skipped"),
                                                );
                                            }
                                        }
                                    }

                                    if cfg.memory_optimize {
                                        let mut memory_line = format!(
                                            "Memory optimizer trimmed {} process{}",
                                            state.memory_trimmed,
                                            if state.memory_trimmed == 1 { "" } else { "es" }
                                        );
                                        if state.memory_freed > 0 {
                                            memory_line.push_str(&format!(
                                                " and freed {}",
                                                format_bytes(state.memory_freed)
                                            ));
                                        }
                                        if state.standby_purged {
                                            memory_line.push_str(", standby list purged");
                                        }
                                        summary_line(
                                            ui,
                                            if state.memory_freed > 0 || state.standby_purged {
                                                SUCCESS
                                            } else {
                                                TEXT_3
                                            },
                                            &memory_line,
                                        );
                                    }

                                    if cfg.auto_maintain {
                                        let trim_note = if cfg.memory_optimize && cfg.periodic_memory_trim {
                                            "; memory trimmed every 60 s"
                                        } else {
                                            ""
                                        };
                                        let detail = if state.auto_actions > 0 {
                                            format!(
                                                "Auto-maintenance on: {} automatic action{} re-applied{trim_note}",
                                                state.auto_actions,
                                                if state.auto_actions == 1 { "" } else { "s" }
                                            )
                                        } else {
                                            format!("Auto-maintenance on: everything stays applied{trim_note}")
                                        };
                                        summary_line(
                                            ui,
                                            if state.auto_actions > 0 { ACCENT } else { TEXT_3 },
                                            &detail,
                                        );
                                    }

                                    for note in &state.notes {
                                        ui.label(
                                            RichText::new(format!("Note: {note}"))
                                                .size(12.0)
                                                .color(WARN),
                                        );
                                    }
                                });
                        });
                    }
                }

                ui.add_space(12.0);
                panel_plain(ui, |ui| {
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(16, 12))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(display_text("Background apps", 14.5, TEXT));
                            ui.label(
                                RichText::new(
                                    "Detected automatically among running processes. Game Mode pauses these while it is active.",
                                )
                                .size(12.5)
                                .color(TEXT_2),
                            );
                        });
                    if bg_apps.is_empty() {
                        hairline_soft(ui);
                        egui::Frame::NONE
                            .inner_margin(Margin::symmetric(16, 11))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(
                                    RichText::new("No known background apps are running.")
                                        .size(12.5)
                                        .color(TEXT_3),
                                );
                            });
                    } else {
                        for app in &bg_apps {
                            hairline_soft(ui);
                            egui::Frame::NONE
                                .inner_margin(Margin::symmetric(16, 8))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let (icon_rect, _) = ui.allocate_exact_size(
                                            egui::vec2(20.0, 20.0),
                                            egui::Sense::hover(),
                                        );
                                        let tex = exe_icon_texture(
                                            &ctx,
                                            &mut icon_cache,
                                            app.exe.as_deref(),
                                        );
                                        draw_icon(
                                            ui.painter(),
                                            icon_rect.shrink(1.0),
                                            tex,
                                            fallback_icon,
                                        );
                                        ui.add_space(2.0);
                                        ui.label(display_text(&app.name, 13.0, TEXT));
                                        ui.label(
                                            RichText::new(format!("PID {}", app.pid))
                                                .size(11.5)
                                                .family(mono_family())
                                                .color(TEXT_3),
                                        );
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if app.suspended {
                                                ui.label(
                                                    RichText::new("Paused")
                                                        .size(12.0)
                                                        .family(display_family())
                                                        .color(ACCENT_TEXT),
                                                );
                                            } else {
                                                ui.label(
                                                    RichText::new("Running")
                                                        .size(12.0)
                                                        .color(TEXT_2),
                                                );
                                            }
                                        });
                                    });
                                });
                        }
                    }
                });

                ui.add_space(14.0);
                panel_plain(ui, |ui| {
                    let selected_path: Option<PathBuf> = library
                        .iter()
                        .find(|entry| entry.name.eq_ignore_ascii_case(&selected_game))
                        .and_then(|entry| entry.path.clone())
                        .map(PathBuf::from)
                        .or_else(|| {
                            running_procs
                                .iter()
                                .find(|proc| proc.name.eq_ignore_ascii_case(&selected_game))
                                .and_then(|proc| proc.path.clone())
                        });
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(16, 10))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(display_text("Game", 15.5, TEXT));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let in_library = !selected_game.is_empty()
                                        && library.iter().any(|entry| entry.name == selected_game);
                                    if in_library && !enabled && !busy {
                                        if text_button(ui, "Forget").clicked() {
                                            forget_game = true;
                                        }
                                        ui.add_space(2.0);
                                    }
                                    if !selected_game.is_empty() && !enabled && !busy {
                                        if text_button(ui, "Clear").clicked() {
                                            clear_game = true;
                                        }
                                        ui.add_space(2.0);
                                    }
                                    if selected_game.is_empty() {
                                        ui.label(RichText::new("None").size(12.0).color(TEXT_3));
                                    } else {
                                        ui.label(display_text(&selected_game, 13.5, ACCENT_TEXT));
                                        ui.add_space(2.0);
                                        let (icon_rect, _) = ui.allocate_exact_size(
                                            egui::vec2(22.0, 22.0),
                                            egui::Sense::hover(),
                                        );
                                        let tex = exe_icon_texture(
                                            &ctx,
                                            &mut icon_cache,
                                            selected_path.as_deref(),
                                        );
                                        draw_icon(
                                            ui.painter(),
                                            icon_rect.shrink(1.0),
                                            tex,
                                            fallback_icon,
                                        );
                                    }
                                });
                            });
                        });
                    if !library.is_empty() {
                        hairline_soft(ui);
                        egui::Frame::NONE
                            .inner_margin(Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                for entry in &library {
                                    let is_selected = entry.name.eq_ignore_ascii_case(&selected_game);
                                    let icon_path: Option<PathBuf> = entry
                                        .path
                                        .clone()
                                        .map(PathBuf::from)
                                        .or_else(|| {
                                            running_procs
                                                .iter()
                                                .find(|proc| proc.name == entry.name)
                                                .and_then(|proc| proc.path.clone())
                                        });
                                    let subtitle = entry.path.as_deref().unwrap_or("Saved game");
                                    if game_picker_row(
                                        ui,
                                        &ctx,
                                        &mut icon_cache,
                                        fallback_icon,
                                        icon_path.as_deref(),
                                        &entry.name,
                                        Some(subtitle),
                                        "saved",
                                        is_selected,
                                        !enabled && !busy,
                                    ) {
                                        select_game = Some((
                                            entry.name.clone(),
                                            entry.path.clone().map(PathBuf::from),
                                        ));
                                    }
                                }
                            });
                    }
                    hairline_soft(ui);
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(16, 10))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Running processes").size(12.0).color(TEXT_2));
                                if let Some(detected) = &detected_running {
                                    ui.label(
                                        RichText::new(format!("Detected: {detected}"))
                                            .size(11.5)
                                            .color(ACCENT_TEXT),
                                    );
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if button(ui, "Refresh", Btn::Ghost, true).clicked() {
                                        refresh_procs = true;
                                    }
                                });
                            });
                            ui.add_space(4.0);
                            let search_w = ui.available_width();
                            text_input(ui, &mut proc_filter, "Search running processes", search_w, true);
                            ui.add_space(6.0);
                            let filter = proc_filter.trim().to_lowercase();
                            let visible: Vec<&gamelib::RunningProc> = running_procs
                                .iter()
                                .filter(|proc| filter.is_empty() || proc.name.contains(&filter))
                                .collect();
                            if visible.is_empty() {
                                ui.label(
                                    RichText::new("No matching running processes.")
                                        .size(12.0)
                                        .color(TEXT_3),
                                );
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("cb_game_proc_list")
                                    .max_height(360.0)
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        for proc in visible.into_iter().take(400) {
                                            let is_selected = proc.name.eq_ignore_ascii_case(&selected_game);
                                            let saved = library.iter().any(|entry| entry.name == proc.name);
                                            let subtitle = match &proc.path {
                                                Some(path) if saved => {
                                                    format!("{}  ·  saved", path.to_string_lossy())
                                                }
                                                Some(path) => path.to_string_lossy().into_owned(),
                                                None if saved => "saved".to_string(),
                                                None => String::new(),
                                            };
                                            let right = format_bytes(proc.mem);
                                            if game_picker_row(
                                                ui,
                                                &ctx,
                                                &mut icon_cache,
                                                fallback_icon,
                                                proc.path.as_deref(),
                                                &proc.name,
                                                if subtitle.is_empty() {
                                                    None
                                                } else {
                                                    Some(subtitle.as_str())
                                                },
                                                &right,
                                                is_selected,
                                                !enabled && !busy,
                                            ) {
                                                select_game =
                                                    Some((proc.name.clone(), proc.path.clone()));
                                            }
                                        }
                                    });
                            }
                        });
                });

                ui.add_space(12.0);
                panel_plain(ui, |ui| {
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(16, 12))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(display_text("Optimization profile", 14.5, TEXT));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let custom = !cfg.is_golden_standard();
                                    if custom && editable_profile {
                                        if button(ui, "Reset to golden standard", Btn::Ghost, true)
                                            .clicked()
                                        {
                                            reset_profile = true;
                                        }
                                        ui.add_space(4.0);
                                    }
                                    if custom {
                                        ui.label(RichText::new("Custom").size(11.5).color(WARN));
                                    } else {
                                        ui.label(
                                            RichText::new("Golden standard")
                                                .size(11.5)
                                                .color(ACCENT_TEXT),
                                        );
                                    }
                                });
                            });
                        });
                    let options: [(&str, &str, &mut bool); 8] = [
                        (
                            "Power plan",
                            "Switch Windows to the High performance plan.",
                            &mut cfg.power_plan,
                        ),
                        (
                            "Visual effects",
                            "Turn off window animations and visual effects.",
                            &mut cfg.visual_effects,
                        ),
                        (
                            "Game DVR",
                            "Stop background game recording.",
                            &mut cfg.game_dvr,
                        ),
                        (
                            "Background apps",
                            "Pause OneDrive, Teams, Dropbox, Google Drive, Widgets and similar apps.",
                            &mut cfg.background_apps,
                        ),
                        (
                            "Game priority",
                            "Raise the selected game process to High priority.",
                            &mut cfg.game_priority,
                        ),
                        (
                            "Memory trim at start",
                            "Trim background working sets and purge the standby list when Game Mode starts.",
                            &mut cfg.memory_optimize,
                        ),
                        (
                            "Auto-maintenance",
                            "Keep re-applying the enabled optimizations while Game Mode stays on, including newly started background apps and the game process.",
                            &mut cfg.auto_maintain,
                        ),
                        (
                            "Periodic memory trim",
                            "Repeat the memory optimization every 60 seconds while Game Mode is on.",
                            &mut cfg.periodic_memory_trim,
                        ),
                    ];
                    for (title, desc, value) in options {
                        hairline_soft(ui);
                        egui::Frame::NONE
                            .inner_margin(Margin::symmetric(16, 9))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    if editable_profile {
                                        checkbox(ui, value);
                                    } else {
                                        let mut shown = *value;
                                        ui.add_enabled_ui(false, |ui| {
                                            checkbox(ui, &mut shown);
                                        });
                                    }
                                    ui.add_space(4.0);
                                    ui.vertical(|ui| {
                                        ui.label(display_text(
                                            title,
                                            13.5,
                                            if *value { TEXT } else { TEXT_2 },
                                        ));
                                        ui.label(RichText::new(desc).size(11.5).color(TEXT_3));
                                    });
                                });
                            });
                    }
                });
            });

        if reset_profile {
            let golden = gamemode::GameModeConfig::golden_standard();
            if let Err(err) = gamemode::save_config(&golden) {
                self.gamemode.notice = Some(Notice {
                    text: err,
                    kind: NoticeKind::Error,
                });
            }
            self.gamemode.config = golden;
        } else if cfg != self.gamemode.config {
            if let Err(err) = gamemode::save_config(&cfg) {
                self.gamemode.notice = Some(Notice {
                    text: err,
                    kind: NoticeKind::Error,
                });
            }
            self.gamemode.config = cfg;
        }

        self.gamemode.proc_filter = proc_filter;
        if refresh_procs {
            self.gamemode.next_bg_refresh = std::time::Instant::now();
        }
        if let Some((name, path)) = select_game {
            match gamelib::remember(&mut self.gamemode.game_library, &name, path.as_deref()) {
                Ok(canonical) => {
                    self.gamemode.game_process = canonical;
                }
                Err(err) => {
                    self.gamemode.notice = Some(Notice {
                        text: err,
                        kind: NoticeKind::Error,
                    });
                }
            }
            self.gamemode.auto_select = true;
        }
        if forget_game {
            let name = self.gamemode.game_process.trim().to_string();
            if let Err(err) = gamelib::remove(&mut self.gamemode.game_library, &name) {
                self.gamemode.notice = Some(Notice {
                    text: err,
                    kind: NoticeKind::Error,
                });
            }
            self.gamemode.game_process.clear();
            self.gamemode.auto_select = false;
        }
        if clear_game {
            self.gamemode.game_process.clear();
            self.gamemode.auto_select = false;
        }
        self.icon_cache = icon_cache;
        if toggle && !busy {
            self.toggle_gamemode(&ctx);
        }
    }

    fn startup_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let time = ui.ctx().input(|i| i.time) as f32;
        let mut action: Option<(String, bool)> = None;
        let mut do_refresh = false;
        let mut icon_cache = std::mem::take(&mut self.icon_cache);
        let fallback_icon = self.fallback_icon.id();

        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                page_header(
                    ui,
                    time,
                    "Startup",
                    "Programs that start with Windows. Disabled items stay in this list and can be re-enabled at any time.",
                );
                ui.horizontal(|ui| {
                    if button(ui, "Refresh", Btn::Ghost, true).clicked() {
                        do_refresh = true;
                    }
                    ui.add_space(4.0);
                    let enabled_count = self.startup.items.iter().filter(|i| i.enabled).count();
                    ui.label(
                        RichText::new(format!(
                            "{} enabled / {} total",
                            enabled_count,
                            self.startup.items.len()
                        ))
                        .size(12.0)
                        .family(mono_family())
                        .color(TEXT_2),
                    );
                });
                if let Some(notice) = &self.startup.notice {
                    ui.add_space(10.0);
                    notice_bar(ui, notice);
                }
                ui.add_space(12.0);
                panel_plain(ui, |ui| {
                    if self.startup.items.is_empty() {
                        egui::Frame::NONE
                            .inner_margin(Margin::symmetric(16, 12))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("No startup items found.").size(12.5).color(TEXT_2),
                                );
                            });
                        return;
                    }
                    for (i, item) in self.startup.items.iter().enumerate() {
                        if i > 0 {
                            hairline_soft(ui);
                        }
                        egui::Frame::NONE
                            .inner_margin(Margin::symmetric(16, 9))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let (icon_rect, _) = ui.allocate_exact_size(
                                        egui::vec2(20.0, 20.0),
                                        egui::Sense::hover(),
                                    );
                                    let tex = exe_icon_texture(&ctx, &mut icon_cache, item.exe.as_deref());
                                    draw_icon(ui.painter(), icon_rect.shrink(1.0), tex, fallback_icon);
                                    ui.add_space(2.0);
                                    let name_color = if item.enabled { TEXT } else { TEXT_3 };
                                    ui.label(display_text(&item.name, 13.5, name_color));
                                    ui.label(RichText::new(item.source).size(11.5).color(TEXT_3));
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if item.enabled {
                                            if button(ui, "Disable", Btn::Ghost, true).clicked() {
                                                action = Some((item.id.clone(), false));
                                            }
                                        } else if button(ui, "Enable", Btn::Secondary, true).clicked() {
                                            action = Some((item.id.clone(), true));
                                        }
                                    });
                                });
                                ui.horizontal(|ui| {
                                    ui.add_space(24.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&item.command)
                                                .size(11.5)
                                                .family(mono_family())
                                                .color(TEXT_3),
                                        )
                                        .truncate(),
                                    );
                                });
                            });
                    }
                });
            });

        self.icon_cache = icon_cache;
        if do_refresh {
            self.startup.items = startup::list();
        }
        if let Some((id, enable)) = action {
            self.startup_action(id, enable);
        }
    }

    fn tools_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let time = ui.ctx().input(|i| i.time) as f32;

        egui::ScrollArea::vertical()
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                page_header(
                    ui,
                    time,
                    "Tools",
                    "Uninstall programs, inspect disk usage, find duplicate files, update software with winget and remove dead registry entries.",
                );
                ui.horizontal(|ui| {
                    for sub in [
                        ToolsTab::Uninstaller,
                        ToolsTab::Disk,
                        ToolsTab::Duplicates,
                        ToolsTab::Updater,
                        ToolsTab::Registry,
                    ] {
                        let label = match sub {
                            ToolsTab::Uninstaller => "Uninstaller",
                            ToolsTab::Disk => "Disk analyzer",
                            ToolsTab::Duplicates => "Duplicate finder",
                            ToolsTab::Updater => "Software updater",
                            ToolsTab::Registry => "Registry cleaner",
                        };
                        if sub_tab(ui, label, self.tools.sub == sub) && self.tools.sub != sub {
                            self.tools.sub = sub;
                        }
                        ui.add_space(6.0);
                    }
                });
                ui.add_space(12.0);
                match self.tools.sub {
                    ToolsTab::Uninstaller => self.tools_uninstaller_ui(ui),
                    ToolsTab::Disk => self.tools_disk_ui(ui, &ctx),
                    ToolsTab::Duplicates => self.tools_duplicates_ui(ui, &ctx),
                    ToolsTab::Updater => self.tools_updater_ui(ui, &ctx),
                    ToolsTab::Registry => self.tools_registry_ui(ui),
                }
            });
    }

    fn tools_uninstaller_ui(&mut self, ui: &mut egui::Ui) {
        let mut do_reload = false;
        let mut launch: Option<usize> = None;
        let mut set_confirm: Option<String> = None;
        let mut clear_confirm = false;

        ui.horizontal(|ui| {
            text_input(ui, &mut self.tools.app_filter, "Filter by name or publisher", 260.0, true);
            if button(ui, "Refresh list", Btn::Ghost, true).clicked() {
                do_reload = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let total_gb: f64 = self
                    .tools
                    .apps
                    .iter()
                    .map(|app| app.size_kb as f64)
                    .sum::<f64>()
                    / (1024.0 * 1024.0);
                ui.label(
                    RichText::new(format!(
                        "{} apps / {:.1} GB reported",
                        self.tools.apps.len(),
                        total_gb
                    ))
                    .size(12.0)
                    .family(mono_family())
                    .color(TEXT_2),
                );
            });
        });
        if let Some(notice) = &self.tools.uninstall_notice {
            ui.add_space(10.0);
            notice_bar(ui, notice);
        }
        ui.add_space(10.0);

        let filter = self.tools.app_filter.trim().to_lowercase();
        let confirm_name = self.tools.confirm_uninstall.clone();
        panel_plain(ui, |ui| {
            let mut shown = 0usize;
            for (idx, app) in self.tools.apps.iter().enumerate() {
                if !filter.is_empty()
                    && !app.name.to_lowercase().contains(&filter)
                    && !app.publisher.to_lowercase().contains(&filter)
                {
                    continue;
                }
                if shown >= 150 {
                    break;
                }
                if shown > 0 {
                    hairline_soft(ui);
                }
                shown += 1;
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(16, 9))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(display_text(&app.name, 13.5, TEXT));
                                let meta = match (app.publisher.is_empty(), app.version.is_empty()) {
                                    (false, false) => format!("{} / v{}", app.publisher, app.version),
                                    (false, true) => app.publisher.clone(),
                                    (true, false) => format!("v{}", app.version),
                                    (true, true) => String::new(),
                                };
                                if !meta.is_empty() {
                                    ui.label(RichText::new(meta).size(11.5).color(TEXT_3));
                                }
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if confirm_name.as_deref() == Some(app.name.as_str()) {
                                    if button(ui, "Confirm", Btn::Danger, true).clicked() {
                                        launch = Some(idx);
                                    }
                                    ui.add_space(2.0);
                                    if button(ui, "Cancel", Btn::Ghost, true).clicked() {
                                        clear_confirm = true;
                                    }
                                } else {
                                    if app.size_kb > 0 {
                                        ui.label(
                                            RichText::new(format!("{} MB", app.size_kb / 1024))
                                                .size(12.0)
                                                .family(mono_family())
                                                .color(TEXT_2),
                                        );
                                        ui.add_space(6.0);
                                    }
                                    if button(ui, "Uninstall", Btn::Ghost, true).clicked() {
                                        set_confirm = Some(app.name.clone());
                                    }
                                }
                            });
                        });
                    });
            }
            if shown == 0 {
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(if self.tools.apps.is_empty() {
                                "No installed programs found."
                            } else {
                                "No installed programs match the filter."
                            })
                            .size(12.5)
                            .color(TEXT_2),
                        );
                    });
            }
        });

        if do_reload {
            self.tools.apps = tools::installed_apps();
            self.tools.apps_loaded = true;
        }
        if clear_confirm {
            self.tools.confirm_uninstall = None;
        }
        if let Some(name) = set_confirm {
            self.tools.confirm_uninstall = Some(name);
        }
        if let Some(idx) = launch {
            self.tools.confirm_uninstall = None;
            if let Some(app) = self.tools.apps.get(idx) {
                let result = tools::launch_uninstall(app);
                let name = app.name.clone();
                self.tools.uninstall_notice = Some(match result {
                    Ok(()) => Notice {
                        text: format!("Uninstaller started for {name}."),
                        kind: NoticeKind::Info,
                    },
                    Err(err) => Notice {
                        text: err,
                        kind: NoticeKind::Error,
                    },
                });
            }
        }
    }

    fn tools_disk_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut do_scan = false;
        ui.horizontal(|ui| {
            text_input(ui, &mut self.tools.disk_root, "Folder to analyze, e.g. D:\\Folder", 360.0, !self.tools.disk_scanning);
            if button(
                ui,
                if self.tools.disk_scanning { "Analyzing..." } else { "Analyze folder" },
                Btn::Primary,
                !self.tools.disk_scanning,
            )
            .clicked()
            {
                do_scan = true;
            }
            if self.tools.disk_scanning {
                ui.add_space(6.0);
                ui.spinner();
                ui.label(
                    RichText::new(format!(
                        "{} files scanned",
                        thousands(self.tools.disk_progress.load(Ordering::Relaxed) as usize)
                    ))
                    .size(12.0)
                    .family(mono_family())
                    .color(TEXT_2),
                );
            }
        });
        if let Some(notice) = &self.tools.disk_notice {
            ui.add_space(10.0);
            notice_bar(ui, notice);
        }
        ui.add_space(12.0);

        if let Some(analysis) = &self.tools.disk_result {
            let total = analysis.total_size.max(1);
            panel_pad(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Total size").size(12.0).color(TEXT_2));
                        ui.label(display_text(&format_bytes(analysis.total_size), 26.0, TEXT));
                    });
                    ui.add_space(24.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Files").size(12.0).color(TEXT_2));
                        ui.label(display_text(&thousands(analysis.total_files as usize), 26.0, TEXT));
                    });
                    ui.add_space(24.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Folder").size(12.0).color(TEXT_2));
                        ui.add(egui::Label::new(RichText::new(analysis.root.display().to_string()).size(12.0).family(mono_family()).color(TEXT_2)).truncate());
                    });
                });
            });
            ui.add_space(12.0);

            if !analysis.children.is_empty() {
                panel_plain(ui, |ui| {
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(16, 11))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(display_text("Largest items inside the folder", 14.5, TEXT));
                        });
                    for (path, size) in &analysis.children {
                        hairline_soft(ui);
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string());
                        egui::Frame::NONE
                            .inner_margin(Margin::symmetric(16, 7))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.add(egui::Label::new(display_text(&name, 13.0, TEXT)).truncate());
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(format_bytes(*size))
                                                .size(12.0)
                                                .family(mono_family())
                                                .color(TEXT),
                                        );
                                        ui.add_space(8.0);
                                        bar(ui, *size as f32 / total as f32, 140.0);
                                    });
                                });
                            });
                    }
                });
                ui.add_space(12.0);
            }

            if !analysis.largest_files.is_empty() {
                panel_plain(ui, |ui| {
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(16, 11))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(display_text("Largest files", 14.5, TEXT));
                        });
                    for (path, size) in &analysis.largest_files {
                        hairline_soft(ui);
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string());
                        let parent = path
                            .parent()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default();
                        egui::Frame::NONE
                            .inner_margin(Margin::symmetric(16, 7))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(display_text(&name, 13.0, TEXT));
                                        ui.add(egui::Label::new(RichText::new(parent).size(11.0).family(mono_family()).color(TEXT_3)).truncate());
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(RichText::new(format_bytes(*size)).size(12.0).family(mono_family()).color(TEXT));
                                    });
                                });
                            });
                    }
                });
                ui.add_space(12.0);
            }

            if !analysis.extensions.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("By file type:").size(12.0).color(TEXT_3));
                    ui.label(
                        RichText::new(
                            analysis
                                .extensions
                                .iter()
                                .map(|(ext, size, _)| format!(".{ext} {}", format_bytes(*size)))
                                .collect::<Vec<_>>()
                                .join("   /   "),
                        )
                        .size(12.0)
                        .family(mono_family())
                        .color(TEXT_2),
                    );
                });
            }
        } else if !self.tools.disk_scanning {
            panel_pad(ui, |ui| {
                ui.label(display_text("Nothing analyzed yet", 14.5, TEXT));
                ui.label(RichText::new("Enter a folder and choose Analyze folder to see what takes up space.").size(12.5).color(TEXT_2));
            });
        }

        if do_scan {
            self.start_disk_scan(ctx);
        }
    }

    fn tools_duplicates_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut do_scan = false;
        let mut clean_group: Option<usize> = None;

        ui.horizontal(|ui| {
            text_input(ui, &mut self.tools.dup_root, "Folder to scan, e.g. D:\\Downloads", 380.0, !self.tools.dup_scanning);
            if button(
                ui,
                if self.tools.dup_scanning { "Scanning..." } else { "Find duplicates" },
                Btn::Primary,
                !self.tools.dup_scanning,
            )
            .clicked()
            {
                do_scan = true;
            }
            if self.tools.dup_scanning {
                ui.add_space(6.0);
                ui.spinner();
                ui.label(
                    RichText::new(format!(
                        "{} candidate files checked",
                        thousands(self.tools.dup_progress.load(Ordering::Relaxed) as usize)
                    ))
                    .size(12.0)
                    .family(mono_family())
                    .color(TEXT_2),
                );
            }
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Compares files of 1 MB or larger by size and content. The first file in each group is kept; copies are moved to quarantine.",
            )
            .size(12.0)
            .color(TEXT_3),
        );
        if let Some(notice) = &self.tools.dup_notice {
            ui.add_space(10.0);
            notice_bar(ui, notice);
        }
        ui.add_space(12.0);

        if !self.tools.dup_groups.is_empty() {
            panel_plain(ui, |ui| {
                for (gi, group) in self.tools.dup_groups.iter().enumerate() {
                    if gi > 0 {
                        hairline_soft(ui);
                    }
                    let copies = group.files.len() - 1;
                    let wasted = group.size.saturating_mul(copies as u64);
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(16, 9))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(display_text(
                                    &format!(
                                        "{} identical files / {} each",
                                        group.files.len(),
                                        format_bytes(group.size)
                                    ),
                                    13.5,
                                    TEXT,
                                ));
                                ui.label(
                                    RichText::new(format!("frees {}", format_bytes(wasted)))
                                        .size(12.0)
                                        .family(mono_family())
                                        .color(TEXT_2),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if button(ui, &format!("Keep first, quarantine {copies}"), Btn::Secondary, true).clicked() {
                                        clean_group = Some(gi);
                                    }
                                });
                            });
                            for file in group.files.iter().take(4) {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!("  {}", file.display()))
                                            .size(11.5)
                                            .family(mono_family())
                                            .color(TEXT_2),
                                    )
                                    .truncate(),
                                );
                            }
                            if group.files.len() > 4 {
                                ui.label(
                                    RichText::new(format!("  and {} more", group.files.len() - 4))
                                        .size(11.5)
                                        .color(TEXT_3),
                                );
                            }
                        });
                }
            });
        } else if !self.tools.dup_scanning && self.tools.dup_notice.is_none() {
            panel_pad(ui, |ui| {
                ui.label(display_text("No scan yet", 14.5, TEXT));
                ui.label(RichText::new("Choose a folder and run Find duplicates to look for repeated large files.").size(12.5).color(TEXT_2));
            });
        }

        if do_scan {
            self.start_dup_scan(ctx);
        }
        if let Some(gi) = clean_group {
            if let Some(group) = self.tools.dup_groups.get(gi) {
                if group.files.len() > 1 {
                    let files: Vec<PathBuf> = group.files[1..].to_vec();
                    let batch = vec![FileBatch {
                        category: "duplicates".to_string(),
                        files,
                    }];
                    let outcome = quarantine::quarantine_files(&batch);
                    let text = if outcome.moved > 0 {
                        format!(
                            "Moved {} duplicate files ({} freed) to quarantine.",
                            outcome.moved,
                            format_bytes(outcome.bytes)
                        )
                    } else {
                        "None of those duplicates could be moved; they may be in use.".to_string()
                    };
                    self.tools.dup_notice = Some(Notice {
                        text: text.clone(),
                        kind: if outcome.moved > 0 { NoticeKind::Success } else { NoticeKind::Warn },
                    });
                    if outcome.moved > 0 {
                        self.tools.dup_groups.remove(gi);
                        self.cleaner.sessions = quarantine::list_sessions();
                    }
                }
            }
        }
    }

    fn tools_updater_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut do_check = false;
        let mut upgrade_one: Option<String> = None;
        let mut do_all = false;
        let busy = self.tools.winget_checking || self.tools.pending_upgrades > 0;

        ui.horizontal(|ui| {
            if button(
                ui,
                if self.tools.winget_checking { "Checking..." } else { "Check for updates" },
                Btn::Primary,
                !busy,
            )
            .clicked()
            {
                do_check = true;
            }
            if button(ui, "Upgrade all", Btn::Secondary, !busy && !self.tools.packages.is_empty()).clicked() {
                do_all = true;
            }
            if busy {
                ui.add_space(6.0);
                ui.spinner();
                ui.label(
                    RichText::new(if self.tools.pending_upgrades > 0 {
                        "Upgrading with winget..."
                    } else {
                        "Asking winget..."
                    })
                    .size(12.0)
                    .color(TEXT_2),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !self.tools.packages.is_empty() {
                    ui.label(
                        RichText::new(format!("{} updates available", self.tools.packages.len()))
                            .size(12.0)
                            .family(mono_family())
                            .color(TEXT_2),
                    );
                }
            });
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Uses the winget package manager with silent installs. Some installers may still require interaction, and source agreements are accepted automatically.",
            )
            .size(12.0)
            .color(TEXT_3),
        );
        if let Some(notice) = &self.tools.updater_notice {
            ui.add_space(10.0);
            notice_bar(ui, notice);
        }
        ui.add_space(12.0);

        if self.tools.packages.is_empty() {
            panel_pad(ui, |ui| {
                ui.label(display_text("Software updates", 14.5, TEXT));
                ui.label(
                    RichText::new("Choose Check for updates to ask winget which installed apps have newer versions.")
                        .size(12.5)
                        .color(TEXT_2),
                );
            });
        } else {
            panel_plain(ui, |ui| {
                for (i, pkg) in self.tools.packages.iter().enumerate() {
                    if i > 0 {
                        hairline_soft(ui);
                    }
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(16, 9))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(display_text(&pkg.name, 13.5, TEXT));
                                    ui.label(
                                        RichText::new(format!(
                                            "{}   {} -> {}   ({})",
                                            pkg.id, pkg.current, pkg.available, pkg.source
                                        ))
                                        .size(11.5)
                                        .family(mono_family())
                                        .color(TEXT_3),
                                    );
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if button(ui, "Upgrade", Btn::Ghost, !busy).clicked() {
                                        upgrade_one = Some(pkg.id.clone());
                                    }
                                });
                            });
                        });
                }
            });
        }

        if do_check {
            self.start_winget_check(ctx);
        }
        if let Some(id) = upgrade_one {
            self.start_winget_upgrade(ctx, vec![id]);
        }
        if do_all {
            let ids: Vec<String> = self.tools.packages.iter().map(|pkg| pkg.id.clone()).collect();
            self.start_winget_upgrade(ctx, ids);
        }
    }

    fn tools_registry_ui(&mut self, ui: &mut egui::Ui) {
        let mut do_scan = false;
        let mut fix_idx: Option<usize> = None;
        let mut do_restore = false;

        ui.horizontal(|ui| {
            if button(ui, "Scan for leftovers", Btn::Primary, true).clicked() {
                do_scan = true;
            }
            if self.tools.reg_backup_available
                && button(ui, "Restore removed entries", Btn::Ghost, true).clicked()
            {
                do_restore = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.tools.reg_scanned {
                    ui.label(
                        RichText::new(format!("{} issues found", self.tools.reg_issues.len()))
                            .size(12.0)
                            .family(mono_family())
                            .color(TEXT_2),
                    );
                }
            });
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Finds leftover uninstall entries and startup commands that point to files that no longer exist. Nothing is deleted without a backup that can be restored.",
            )
            .size(12.0)
            .color(TEXT_3),
        );
        if let Some(notice) = &self.tools.reg_notice {
            ui.add_space(10.0);
            notice_bar(ui, notice);
        }
        ui.add_space(12.0);

        if self.tools.reg_scanned && self.tools.reg_issues.is_empty() {
            panel_pad(ui, |ui| {
                ui.label(display_text("No dead entries found", 14.5, TEXT));
                ui.label(RichText::new("Uninstall entries and startup commands all point to existing files.").size(12.5).color(TEXT_2));
            });
        } else if !self.tools.reg_issues.is_empty() {
            panel_plain(ui, |ui| {
                for (i, issue) in self.tools.reg_issues.iter().enumerate() {
                    if i > 0 {
                        hairline_soft(ui);
                    }
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(16, 9))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(display_text(&issue.title, 13.5, TEXT));
                                    ui.label(RichText::new(&issue.detail).size(12.0).color(TEXT_2));
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!("{}   {}", issue.hive.to_uppercase(), issue.key_path))
                                                .size(11.0)
                                                .family(mono_family())
                                                .color(TEXT_3),
                                        )
                                        .truncate(),
                                    );
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if button(ui, "Remove", Btn::Ghost, true).clicked() {
                                        fix_idx = Some(i);
                                    }
                                });
                            });
                        });
                }
            });
        } else {
            panel_pad(ui, |ui| {
                ui.label(display_text("Registry check", 14.5, TEXT));
                ui.label(RichText::new("Run Scan for leftovers to look for dead uninstall entries and startup commands.").size(12.5).color(TEXT_2));
            });
        }

        if do_scan {
            self.tools.reg_issues = registry::scan();
            self.tools.reg_scanned = true;
            let count = self.tools.reg_issues.len();
            self.tools.reg_notice = Some(Notice {
                text: if count == 0 {
                    "No dead registry entries were found.".to_string()
                } else {
                    format!("Found {count} dead registry entries.")
                },
                kind: NoticeKind::Info,
            });
            self.tools.reg_backup_available = registry::has_backup();
        }
        if let Some(i) = fix_idx {
            if let Some(issue) = self.tools.reg_issues.get(i).cloned() {
                match registry::fix(&issue) {
                    Ok(()) => {
                        self.tools.reg_issues.remove(i);
                        self.tools.reg_notice = Some(Notice {
                            text: format!(
                                "Removed \"{}\". It was backed up and can be restored.",
                                issue.title
                            ),
                            kind: NoticeKind::Success,
                        });
                    }
                    Err(err) => {
                        self.tools.reg_notice = Some(Notice {
                            text: err,
                            kind: NoticeKind::Error,
                        });
                    }
                }
                self.tools.reg_backup_available = registry::has_backup();
            }
        }
        if do_restore {
            match registry::restore_backup() {
                Ok(count) => {
                    self.tools.reg_notice = Some(Notice {
                        text: format!("Restored {count} removed entries to the registry."),
                        kind: NoticeKind::Success,
                    });
                }
                Err(err) => {
                    self.tools.reg_notice = Some(Notice {
                        text: err,
                        kind: NoticeKind::Error,
                    });
                }
            }
            self.tools.reg_backup_available = registry::has_backup();
        }
    }

    fn flyout_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut do_toggle = false;
        let mut do_optimize = false;
        let mut do_quick_clean = false;
        let mut do_quick_repair = false;
        let mut do_open = false;
        let mut do_close = false;
        let mut do_exit = false;

        let enabled = self.gamemode.enabled;
        let gm_busy = self.gamemode.busy;
        let opt_running = self.monitor.memopt_running;
        let (mem_total, mem_used) = (self.flyout.mem_total, self.flyout.mem_used);
        let mem_frac = if mem_total > 0 { self.disp_mem } else { 0.0 };
        let clean_busy =
            self.cleaner.scanning || self.cleaner.cleaning || self.cleaner.restoring;
        let net_busy = self.network.action_running.is_some();
        let notice = self.flyout.notice.clone();
        let logo_id = self.logo_tex.id();

        egui::Frame::NONE
            .fill(INK)
            .stroke(Stroke::new(1.0, Color32::from_rgb(52, 66, 80)))
            .show(ui, |ui| {
                let full = ui.max_rect();
                let footer_h = 51.0;
                let footer_rect = egui::Rect::from_min_max(
                    egui::pos2(full.left(), full.bottom() - footer_h),
                    full.max,
                );
                let content_rect = egui::Rect::from_min_max(
                    full.min,
                    egui::pos2(full.right(), footer_rect.top()),
                );

                // Footer stays pinned to the bottom edge, so it can never be cut off.
                ui.painter().hline(
                    full.left()..=full.right(),
                    footer_rect.top(),
                    Stroke::new(1.0, HAIRLINE_SOFT),
                );
                let mut footer_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(footer_rect.shrink2(egui::vec2(14.0, 9.0)))
                        .layout(Layout::left_to_right(Align::Center)),
                );
                footer_ui.horizontal(|ui| {
                    let exit_w = 88.0;
                    let open_w = (ui.available_width() - exit_w - 8.0).max(80.0);
                    if button_w(ui, "Open CleanBoost", Btn::Primary, true, open_w, 32.0).clicked() {
                        do_open = true;
                    }
                    ui.add_space(8.0);
                    if button_w(ui, "Exit", Btn::Ghost, true, exit_w, 32.0).clicked() {
                        do_exit = true;
                    }
                });

                let mut content_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(content_rect)
                        .layout(Layout::top_down(Align::Min)),
                );
                content_ui.set_clip_rect(content_rect);
                egui::ScrollArea::vertical()
                    .id_salt("cb_flyout_body")
                    .max_height(content_rect.height())
                    .max_width(content_rect.width())
                    .auto_shrink([false, false])
                    .show(&mut content_ui, |ui| {
                // Header
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.add(egui::Image::new((logo_id, egui::vec2(24.0, 24.0))));
                            ui.label(display_text("CleanBoost", 15.5, RAIL_TEXT));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if text_button(ui, "Close").clicked() {
                                    do_close = true;
                                }
                                ui.add_space(2.0);
                                if text_button(ui, "Open app").clicked() {
                                    do_open = true;
                                }
                            });
                        });
                    });
                hairline_soft(ui);

                // Memory usage + optimizer
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(14, 9))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Memory in use").size(11.5).color(TEXT_2));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if mem_total > 0 {
                                    ui.label(
                                        RichText::new(format!(
                                            "{:.0}%",
                                            mem_used as f64 / mem_total as f64 * 100.0
                                        ))
                                        .size(11.5)
                                        .family(mono_family())
                                        .color(ACCENT_TEXT),
                                    );
                                }
                            });
                        });
                        ui.add_space(1.0);
                        if mem_total > 0 {
                            ui.label(display_text(
                                &format!("{} / {}", format_bytes(mem_used), format_bytes(mem_total)),
                                21.0,
                                TEXT,
                            ));
                        } else {
                            ui.label(display_text("Reading memory...", 18.0, TEXT_2));
                        }
                        ui.add_space(5.0);
                        meter(ui, Some(mem_frac));
                        ui.add_space(7.0);
                        if button_w(
                            ui,
                            if opt_running { "Optimizing..." } else { "Optimize RAM" },
                            Btn::Secondary,
                            !opt_running,
                            ui.available_width(),
                            30.0,
                        )
                        .clicked()
                        {
                            do_optimize = true;
                        }
                    });
                hairline_soft(ui);

                // Game Mode toggle
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(14, 9))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (dot, label, color) = if gm_busy {
                                (ACCENT, "Game Mode is working...", TEXT_2)
                            } else if enabled {
                                (ACCENT, "Game Mode is on", ACCENT_TEXT)
                            } else {
                                (Color32::from_rgb(80, 93, 106), "Game Mode is off", TEXT)
                            };
                            let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 18.0), egui::Sense::hover());
                            ui.painter().circle_filled(rect.center(), 3.4, dot);
                            ui.label(display_text(label, 13.0, color));
                        });
                        ui.add_space(5.0);
                        let (btn_label, kind) = if enabled {
                            ("Turn off Game Mode", Btn::Ghost)
                        } else {
                            ("Turn on Game Mode", Btn::Primary)
                        };
                        if button_w(
                            ui,
                            if gm_busy { "Working..." } else { btn_label },
                            kind,
                            !gm_busy,
                            ui.available_width(),
                            34.0,
                        )
                        .clicked()
                        {
                            do_toggle = true;
                        }
                    });
                hairline_soft(ui);

                // Quick actions
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(14, 9))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(RichText::new("Quick actions").size(11.5).color(TEXT_2));
                        ui.add_space(4.0);
                        let gap = 8.0;
                        let half = (ui.available_width() - gap) / 2.0;
                        ui.horizontal(|ui| {
                            if button_w(
                                ui,
                                if clean_busy { "Cleaning..." } else { "Quick clean" },
                                Btn::Secondary,
                                !clean_busy,
                                half,
                                30.0,
                            )
                            .clicked()
                            {
                                do_quick_clean = true;
                            }
                            ui.add_space(gap);
                            if button_w(
                                ui,
                                if net_busy { "Repairing..." } else { "Network repair" },
                                Btn::Secondary,
                                !net_busy,
                                half,
                                30.0,
                            )
                            .clicked()
                            {
                                do_quick_repair = true;
                            }
                        });
                    });

                if let Some((text, kind)) = &notice {
                    egui::Frame::NONE
                        .inner_margin(Margin::symmetric(14, 2))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            notice_bar(
                                ui,
                                &Notice {
                                    text: text.clone(),
                                    kind: *kind,
                                },
                            );
                        });
                }
                    });
            });

        if do_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.flyout.visible = false;
        }
        if do_toggle && !gm_busy {
            self.toggle_gamemode(&ctx);
        }
        if do_optimize && !opt_running {
            self.flyout.notice = Some(("Optimizing memory...".to_string(), NoticeKind::Info));
            self.start_memopt(&ctx);
        }
        if do_quick_clean && !clean_busy {
            self.flyout.notice = Some((
                "Cleaning temp and cache files...".to_string(),
                NoticeKind::Info,
            ));
            self.start_quick_clean(&ctx);
        }
        if do_quick_repair && !net_busy {
            self.flyout.notice = Some((
                "Flushing DNS and clearing the ARP cache...".to_string(),
                NoticeKind::Info,
            ));
            self.start_network_job(&ctx, NetJob::QuickRepair);
            self.update_tray_tooltip();
        }
        if do_open {
            self.open_main_window(&ctx);
        }
        if do_exit {
            self.exiting = true;
            self.restore_gamemode_blocking();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl eframe::App for CleanBoostApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.restore_gamemode_blocking();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.flyout.mode {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(INK).inner_margin(Margin::same(0)))
                .show(ui, |ui| self.flyout_ui(ui));
            if self.flyout.visible {
                ui.ctx().request_repaint_after(Duration::from_millis(50));
            }
            return;
        }
        egui::Panel::left("cleanboost_rail")
            .exact_size(216.0)
            .show_separator_line(false)
            .frame(
                egui::Frame::NONE
                    .fill(RAIL)
                    .inner_margin(Margin::symmetric(16, 18)),
            )
            .show(ui, |ui| self.rail_ui(ui));

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(INK)
                    .inner_margin(Margin::symmetric(28, 20)),
            )
            .show(ui, |ui| {
                let time = ui.ctx().input(|i| i.time) as f32;
                let rect = ui.max_rect();
                draw_backdrop(ui, rect, time);
                match self.tab {
                    Tab::GameMode => self.gamemode_ui(ui),
                    Tab::Cleaner => self.cleaner_ui(ui),
                    Tab::Monitor => self.monitor_ui(ui),
                    Tab::Sleeper => self.sleeper_ui(ui),
                    Tab::Network => self.network_ui(ui),
                    Tab::Startup => self.startup_ui(ui),
                    Tab::Tools => self.tools_ui(ui),
                    Tab::Benchmark => self.benchmark_ui(ui),
                }
            });

        let visible = !self.hidden && ui.ctx().input(|i| i.viewport().visible()).unwrap_or(true);
        if visible {
            let delay = if self.tab == Tab::GameMode { 40 } else { 80 };
            ui.ctx().request_repaint_after(Duration::from_millis(delay));
        }
    }
}

// ---------------------------------------------------------------------- theme & chrome

fn display_family() -> egui::FontFamily {
    egui::FontFamily::Name(Arc::from("display"))
}

fn mono_family() -> egui::FontFamily {
    egui::FontFamily::Monospace
}

fn display_font(size: f32) -> FontId {
    FontId::new(size, display_family())
}

fn body_font(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Proportional)
}

fn display_text(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text.into())
        .family(display_family())
        .size(size)
        .color(color)
}

fn system_font(names: &[&str]) -> Option<Vec<u8>> {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let dir = root.join("Fonts");
    for name in names {
        if let Ok(bytes) = std::fs::read(dir.join(name)) {
            return Some(bytes);
        }
    }
    None
}

fn load_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    let default_prop = fonts
        .families
        .get(&egui::FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let default_mono = fonts
        .families
        .get(&egui::FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();

    let mut display_primary: Option<String> = None;
    if let Some(bytes) = system_font(&["bahnschrift.ttf"]) {
        let name = "cb-display".to_owned();
        fonts
            .font_data
            .insert(name.clone(), Arc::new(egui::FontData::from_owned(bytes)));
        display_primary = Some(name);
    }
    let mut body_primary: Option<String> = None;
    if let Some(bytes) = system_font(&["segoeui.ttf"]) {
        let name = "cb-body".to_owned();
        fonts
            .font_data
            .insert(name.clone(), Arc::new(egui::FontData::from_owned(bytes)));
        body_primary = Some(name);
    }
    let mut mono_primary: Option<String> = None;
    if let Some(bytes) = system_font(&["CascadiaMono.ttf", "consola.ttf"]) {
        let name = "cb-mono".to_owned();
        fonts
            .font_data
            .insert(name.clone(), Arc::new(egui::FontData::from_owned(bytes)));
        mono_primary = Some(name);
    }

    let mut display = Vec::new();
    if let Some(name) = &display_primary {
        display.push(name.clone());
    }
    display.extend(default_prop.iter().cloned());
    fonts
        .families
        .insert(egui::FontFamily::Name(Arc::from("display")), display);

    let mut prop = Vec::new();
    if let Some(name) = &body_primary {
        prop.push(name.clone());
    }
    prop.extend(default_prop);
    fonts.families.insert(egui::FontFamily::Proportional, prop);

    let mut mono = Vec::new();
    if let Some(name) = &mono_primary {
        mono.push(name.clone());
    }
    mono.extend(default_mono);
    fonts.families.insert(egui::FontFamily::Monospace, mono);

    ctx.set_fonts(fonts);
}

fn setup_style(ctx: &egui::Context) {
    load_fonts(ctx);
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.all_styles_mut(|style| {
        style.animation_time = 0.0;
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.text_styles = [
            (TextStyle::Heading, display_font(22.0)),
            (TextStyle::Body, body_font(13.5)),
            (TextStyle::Button, display_font(13.5)),
            (TextStyle::Small, body_font(11.5)),
            (TextStyle::Monospace, FontId::new(12.0, mono_family())),
        ]
        .into();
    });

    let mut visuals = egui::Visuals::dark();
    visuals.override_text_color = Some(TEXT);
    visuals.panel_fill = INK;
    visuals.window_fill = SURFACE;
    visuals.faint_bg_color = SURFACE;
    visuals.extreme_bg_color = DEEP;
    visuals.text_edit_bg_color = Some(DEEP);
    visuals.window_stroke = Stroke::new(1.0, HAIRLINE);
    visuals.window_corner_radius = CornerRadius::same(4);
    visuals.menu_corner_radius = CornerRadius::same(3);
    visuals.widgets.noninteractive.bg_fill = SURFACE;
    visuals.widgets.noninteractive.weak_bg_fill = SURFACE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, HAIRLINE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    visuals.widgets.inactive.bg_fill = SURFACE_2;
    visuals.widgets.inactive.weak_bg_fill = SURFACE_2;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, HAIRLINE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(38, 46, 56);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(38, 46, 56);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(83, 97, 111));
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, TEXT);
    visuals.widgets.active.bg_fill = Color32::from_rgb(46, 56, 68);
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(46, 56, 68);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5, TEXT);
    visuals.widgets.open.bg_fill = SURFACE_2;
    visuals.selection.bg_fill = ACCENT_SOFT;
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);
    visuals.hyperlink_color = ACCENT_TEXT;
    visuals.warn_fg_color = WARN;
    visuals.error_fg_color = DANGER;
    ctx.set_visuals(visuals);
}

fn apply_window_chrome(cc: &eframe::CreationContext<'_>) {
    let Ok(handle) = cc.window_handle() else {
        return;
    };
    if let RawWindowHandle::Win32(win32) = handle.as_raw() {
        let hwnd = HWND(win32.hwnd.get() as *mut c_void);
        let colorref = |c: Color32| -> u32 {
            (c.r() as u32) | ((c.g() as u32) << 8) | ((c.b() as u32) << 16)
        };
        unsafe {
            let dark: u32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark as *const u32).cast::<c_void>(),
                4,
            );
            let caption = colorref(RAIL);
            let text = colorref(RAIL_TEXT);
            let border = colorref(RAIL_LINE);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_CAPTION_COLOR,
                (&caption as *const u32).cast::<c_void>(),
                4,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TEXT_COLOR,
                (&text as *const u32).cast::<c_void>(),
                4,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&border as *const u32).cast::<c_void>(),
                4,
            );
        }
    }
}

// ---------------------------------------------------------------------- widgets

#[derive(Clone, Copy, PartialEq, Eq)]
enum Btn {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

fn button(ui: &mut egui::Ui, label: &str, kind: Btn, enabled: bool) -> egui::Response {
    draw_button(ui, label, kind, enabled, None, 32.0)
}

fn button_w(
    ui: &mut egui::Ui,
    label: &str,
    kind: Btn,
    enabled: bool,
    width: f32,
    height: f32,
) -> egui::Response {
    draw_button(ui, label, kind, enabled, Some(width), height)
}

fn draw_button(
    ui: &mut egui::Ui,
    label: &str,
    kind: Btn,
    enabled: bool,
    width: Option<f32>,
    height: f32,
) -> egui::Response {
    let font = display_font(13.5);
    let measure = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), Color32::WHITE);
    let width = width.unwrap_or(measure.size().x + 26.0);
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), sense);
    let hovered = enabled && response.hovered();

    let (fill, stroke, text_color) = match (kind, enabled) {
        (Btn::Primary, true) => (
            if hovered { ACCENT_HOVER } else { ACCENT },
            Stroke::NONE,
            ACCENT_INK,
        ),
        (Btn::Primary, false) => (
            Color32::from_rgb(30, 37, 45),
            Stroke::new(1.0, HAIRLINE_SOFT),
            TEXT_3,
        ),
        (Btn::Secondary, true) => (
            if hovered { Color32::from_rgb(38, 46, 56) } else { SURFACE_2 },
            Stroke::new(
                1.0,
                if hovered {
                    Color32::from_rgb(104, 122, 138)
                } else {
                    Color32::from_rgb(68, 82, 96)
                },
            ),
            TEXT,
        ),
        (Btn::Secondary, false) => (
            SURFACE,
            Stroke::new(1.0, HAIRLINE_SOFT),
            TEXT_3,
        ),
        (Btn::Ghost, true) => (
            if hovered {
                Color32::from_rgb(32, 40, 49)
            } else {
                Color32::TRANSPARENT
            },
            Stroke::new(
                1.0,
                if hovered {
                    Color32::from_rgb(83, 97, 111)
                } else {
                    HAIRLINE
                },
            ),
            TEXT,
        ),
        (Btn::Ghost, false) => (
            Color32::TRANSPARENT,
            Stroke::new(1.0, HAIRLINE_SOFT),
            TEXT_3,
        ),
        (Btn::Danger, true) => (
            if hovered {
                Color32::from_rgb(206, 62, 52)
            } else {
                DANGER_FILL
            },
            Stroke::NONE,
            Color32::from_rgb(255, 244, 242),
        ),
        (Btn::Danger, false) => (
            SURFACE,
            Stroke::new(1.0, HAIRLINE_SOFT),
            TEXT_3,
        ),
    };

    let radius = CornerRadius::same(2);
    let painter = ui.painter().clone();
    if fill != Color32::TRANSPARENT {
        painter.rect_filled(rect, radius, fill);
    }
    if stroke != Stroke::NONE {
        painter.rect_stroke(rect, radius, stroke, egui::StrokeKind::Inside);
    }
    let text_galley = painter.layout_no_wrap(label.to_owned(), font, text_color);
    let pos = egui::pos2(
        rect.center().x - text_galley.size().x / 2.0,
        rect.center().y - text_galley.size().y / 2.0,
    );
    painter.galley(pos, text_galley, text_color);
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn text_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let font = display_font(12.0);
    let measure = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), Color32::WHITE);
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(measure.size().x + 14.0, 24.0), egui::Sense::click());
    let hovered = response.hovered();
    let color = if hovered { ACCENT_TEXT } else { TEXT_2 };
    let painter = ui.painter().clone();
    let galley = painter.layout_no_wrap(label.to_owned(), font, color);
    painter.galley(
        egui::pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        color,
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

/// Hides the window from the taskbar while it is a borderless tray panel, and restores it after.
fn set_tool_window(hwnd: isize, on: bool) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let handle = HWND(hwnd as *mut c_void);
        let ex = GetWindowLongPtrW(handle, GWL_EXSTYLE);
        let tool = WS_EX_TOOLWINDOW.0 as isize;
        let app = WS_EX_APPWINDOW.0 as isize;
        let new_ex = if on {
            (ex | tool) & !app
        } else {
            (ex & !tool) | app
        };
        if new_ex != ex {
            let _ = SetWindowLongPtrW(handle, GWL_EXSTYLE, new_ex);
            let _ = SetWindowPos(
                handle,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

fn text_input(
    ui: &mut egui::Ui,
    value: &mut String,
    hint: &str,
    width: f32,
    enabled: bool,
) -> egui::Response {
    let mut response: Option<egui::Response> = None;
    ui.add_enabled_ui(enabled, |ui| {
        let frame = egui::Frame::NONE
            .fill(if enabled { DEEP } else { Color32::from_rgb(16, 20, 24) })
            .stroke(Stroke::new(1.0, HAIRLINE))
            .corner_radius(CornerRadius::same(2))
            .inner_margin(Margin::symmetric(8, 5));
        let inner = frame.show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(value)
                    .frame(egui::Frame::NONE)
                    .margin(Margin::same(0))
                    .hint_text(RichText::new(hint.to_owned()).size(12.0).color(TEXT_3))
                    .font(body_font(13.0))
                    .text_color(if enabled { TEXT } else { TEXT_3 })
                    .desired_width((width - 18.0).max(40.0)),
            )
        });
        response = Some(inner.inner);
    });
    response.unwrap_or_else(|| ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover()))
}

fn checkbox(ui: &mut egui::Ui, checked: &mut bool) -> egui::Response {
    let (rect, mut response) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
    if response.clicked() {
        *checked = !*checked;
        response.mark_changed();
    }
    let hovered = response.hovered();
    let box_rect = egui::Rect::from_center_size(rect.center(), egui::vec2(16.0, 16.0));
    let painter = ui.painter().clone();
    let radius = CornerRadius::same(2);
    if *checked {
        painter.rect_filled(box_rect, radius, ACCENT);
        let stroke = Stroke::new(2.0, ACCENT_INK);
        painter.line_segment(
            [
                egui::pos2(box_rect.left() + 3.5, box_rect.center().y + 0.5),
                egui::pos2(box_rect.left() + 6.8, box_rect.bottom() - 4.2),
            ],
            stroke,
        );
        painter.line_segment(
            [
                egui::pos2(box_rect.left() + 6.8, box_rect.bottom() - 4.2),
                egui::pos2(box_rect.right() - 3.2, box_rect.top() + 4.4),
            ],
            stroke,
        );
    } else {
        painter.rect_filled(box_rect, radius, DEEP);
        painter.rect_stroke(
            box_rect,
            radius,
            Stroke::new(
                1.0,
                if hovered {
                    ACCENT
                } else {
                    Color32::from_rgb(84, 98, 112)
                },
            ),
            egui::StrokeKind::Inside,
        );
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn nav_item(ui: &mut egui::Ui, label: &str, selected: bool) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 38.0), egui::Sense::click());
    let hovered = response.hovered();
    let painter = ui.painter().clone();
    if selected {
        painter.rect_filled(rect, 0.0, SURFACE_2);
        painter.rect_filled(
            egui::Rect::from_min_size(rect.min, egui::vec2(3.0, rect.height())),
            0.0,
            ACCENT,
        );
    } else if hovered {
        painter.rect_filled(rect, 0.0, Color32::from_rgb(23, 28, 35));
    }
    let color = if selected {
        Color32::WHITE
    } else if hovered {
        RAIL_TEXT
    } else {
        Color32::from_rgb(166, 178, 190)
    };
    painter.text(
        egui::pos2(rect.left() + 16.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        display_font(14.5),
        color,
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

fn status_line(ui: &mut egui::Ui, dot: Color32, label: &str, color: Color32) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 16.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 3.2, dot);
        ui.label(display_text(label, 12.0, color));
    });
}

// ---------------------------------------------------------------------- layout pieces

fn page_header(ui: &mut egui::Ui, time: f32, title: &str, description: &str) {
    ui.label(display_text(title, 30.0, TEXT));
    ui.add_space(2.0);
    ui.scope(|ui| {
        ui.set_max_width(680.0);
        ui.label(RichText::new(description).size(13.5).color(TEXT_2));
    });
    ui.add_space(10.0);
    // Static hairline with a breathing cyan accent fading in from the left.
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 2.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, HAIRLINE_SOFT);
    let w = rect.width();
    if w > 1.0 {
        let pulse = 0.72 + 0.28 * (time * 0.9).sin();
        let fade_w = (w * 0.36).min(300.0);
        let steps = 40;
        let seg_w = fade_w / steps as f32;
        for i in 0..steps {
            let t = i as f32 / (steps - 1) as f32;
            let falloff = (1.0 - t).powf(2.4);
            let alpha = (165.0 * falloff * pulse) as u8;
            if alpha == 0 {
                continue;
            }
            let x0 = rect.left() + i as f32 * seg_w;
            let band = egui::Rect::from_min_max(
                egui::pos2(x0, rect.top()),
                egui::pos2((x0 + seg_w + 0.6).min(rect.right()), rect.bottom()),
            );
            painter.rect_filled(band, 0.0, Color32::from_rgba_unmultiplied(35, 196, 218, alpha));
        }
        let core_w = (w * 0.14).min(72.0);
        let core = egui::Rect::from_min_max(
            egui::pos2(rect.left(), rect.top()),
            egui::pos2(rect.left() + core_w, rect.bottom()),
        );
        painter.rect_filled(
            core,
            0.0,
            Color32::from_rgba_unmultiplied(111, 229, 242, (215.0 * pulse) as u8),
        );
    }
    ui.add_space(12.0);
}

/// Small animated busy bar used on pages while work is running.
fn activity_bar(ui: &mut egui::Ui, time: f32, speed: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 2.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, HAIRLINE_SOFT);
    let w = rect.width();
    if w <= 1.0 {
        return;
    }
    let band_w = (w * 0.22).clamp(60.0, 220.0);
    let x = rect.left() - band_w + (time * speed).fract() * (w + band_w * 2.0);
    let band = egui::Rect::from_min_max(
        egui::pos2(x.max(rect.left()), rect.top()),
        egui::pos2((x + band_w).min(rect.right()), rect.bottom()),
    );
    if band.width() > 0.0 {
        painter.rect_filled(band, 0.0, Color32::from_rgba_unmultiplied(35, 196, 218, 120));
        let core = egui::Rect::from_min_max(
            egui::pos2((x + band_w * 0.35).max(rect.left()), rect.top()),
            egui::pos2((x + band_w * 0.65).min(rect.right()), rect.bottom()),
        );
        if core.width() > 0.0 {
            painter.rect_filled(core, 0.0, ACCENT);
        }
    }
}

/// Ambient backdrop: a faint dotted grid and a slow drifting cyan glow.
fn draw_backdrop(ui: &mut egui::Ui, rect: egui::Rect, time: f32) {
    let painter = ui.painter_at(rect);
    // Drifting glow.
    let gx = rect.left() + rect.width() * (0.70 + 0.16 * (time * 0.11).sin());
    let gy = rect.top() + rect.height() * (0.24 + 0.12 * (time * 0.07 + 1.0).cos());
    for (radius, alpha) in [(230.0f32, 4u8), (150.0, 6), (90.0, 8), (45.0, 10)] {
        painter.circle_filled(
            egui::pos2(gx, gy),
            radius,
            Color32::from_rgba_unmultiplied(35, 196, 218, alpha),
        );
    }
    // Dotted grid.
    let spacing = 36.0f32;
    let dot = Color32::from_rgba_unmultiplied(120, 170, 190, 15);
    let mut row = 0;
    let mut y = rect.top() + 20.0;
    while y < rect.bottom() {
        let mut x = rect.left() + 20.0 + if row % 2 == 1 { spacing * 0.5 } else { 0.0 };
        while x < rect.right() {
            painter.circle_filled(egui::pos2(x, y), 1.0, dot);
            x += spacing;
        }
        y += spacing;
        row += 1;
    }
}

fn arc_points(center: egui::Pos2, radius: f32, start: f32, sweep: f32, segments: usize) -> Vec<egui::Pos2> {
    (0..=segments)
        .map(|i| {
            let angle = start + sweep * (i as f32 / segments as f32);
            egui::pos2(center.x + radius * angle.cos(), center.y + radius * angle.sin())
        })
        .collect()
}

fn draw_arc(
    painter: &egui::Painter,
    center: egui::Pos2,
    radius: f32,
    start: f32,
    sweep: f32,
    stroke: Stroke,
) {
    let points = arc_points(center, radius, start, sweep, 56);
    painter.add(egui::Shape::line(points, stroke));
}

fn draw_icon(painter: &egui::Painter, rect: egui::Rect, tex: Option<egui::TextureId>, fallback: egui::TextureId) {
    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    painter.image(tex.unwrap_or(fallback), rect, uv, Color32::WHITE);
}

fn exe_icon_texture(
    ctx: &egui::Context,
    cache: &mut HashMap<PathBuf, Option<egui::TextureHandle>>,
    exe: Option<&Path>,
) -> Option<egui::TextureId> {
    let path = exe?;
    let entry = cache.entry(path.to_path_buf()).or_insert_with(|| {
        appicon::icon_for_exe(path).map(|raw| {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [raw.width as usize, raw.height as usize],
                &raw.rgba,
            );
            ctx.load_texture(
                format!("exeicon:{}", path.display()),
                image,
                egui::TextureOptions::LINEAR,
            )
        })
    });
    entry.as_ref().map(|handle| handle.id())
}

fn panel_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, HAIRLINE))
        .corner_radius(CornerRadius::same(3))
}

fn panel_plain(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    panel_frame().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        add(ui);
    });
}

fn panel_pad(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    panel_frame()
        .inner_margin(Margin::symmetric(16, 14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui);
        });
}

fn hairline_soft(ui: &mut egui::Ui) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 1.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, HAIRLINE_SOFT);
}

fn notice_bar(ui: &mut egui::Ui, notice: &Notice) {
    let (accent, bg) = match notice.kind {
        NoticeKind::Info => (
            Color32::from_rgb(86, 142, 190),
            Color32::from_rgb(16, 27, 37),
        ),
        NoticeKind::Success => (SUCCESS, Color32::from_rgb(14, 32, 29)),
        NoticeKind::Warn => (WARN, Color32::from_rgb(37, 30, 18)),
        NoticeKind::Error => (DANGER, Color32::from_rgb(40, 21, 20)),
    };
    let resp = egui::Frame::NONE
        .fill(bg)
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::symmetric(16, 9))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(&notice.text).size(13.0).color(TEXT));
        });
    let rect = resp.response.rect;
    ui.painter().rect_filled(
        egui::Rect::from_min_size(rect.min, egui::vec2(3.0, rect.height())),
        0.0,
        accent,
    );
}

fn meter(ui: &mut egui::Ui, fraction: Option<f32>) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 4.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, READOUT_TRACK);
    if let Some(fraction) = fraction {
        let fraction = fraction.clamp(0.0, 1.0);
        if fraction > 0.0 {
            let width = (rect.width() * fraction).max(2.0).min(rect.width());
            ui.painter().rect_filled(
                egui::Rect::from_min_size(rect.min, egui::vec2(width, rect.height())),
                0.0,
                ACCENT,
            );
        }
    }
}

fn bar(ui: &mut egui::Ui, fraction: f32, width: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 6.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, READOUT_TRACK);
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction > 0.0 {
        painter.rect_filled(
            egui::Rect::from_min_size(
                rect.min,
                egui::vec2((rect.width() * fraction).max(2.0), rect.height()),
            ),
            0.0,
            ACCENT,
        );
    }
}

fn sub_tab(ui: &mut egui::Ui, label: &str, selected: bool) -> bool {
    let font = display_font(13.5);
    let measure = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), Color32::WHITE);
    let width = measure.size().x + 22.0;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 30.0), egui::Sense::click());
    let hovered = response.hovered();
    let color = if selected || hovered { TEXT } else { TEXT_2 };
    let painter = ui.painter().clone();
    let galley = painter.layout_no_wrap(label.to_owned(), font, color);
    painter.galley(
        egui::pos2(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0 - 1.0,
        ),
        galley,
        color,
    );
    if selected {
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(rect.left() + 4.0, rect.bottom() - 2.0),
                egui::pos2(rect.right() - 4.0, rect.bottom()),
            ),
            0.0,
            ACCENT,
        );
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

fn readout_col(
    ui: &mut egui::Ui,
    label: &str,
    value: &str,
    value_size: f32,
    fraction: Option<f32>,
    sub: &str,
) {
    ui.label(RichText::new(label).size(12.0).color(READOUT_MUTED));
    ui.add_space(2.0);
    ui.label(display_text(value, value_size, TEXT));
    ui.add_space(10.0);
    meter(ui, fraction);
    ui.add_space(6.0);
    ui.label(RichText::new(sub).size(11.5).color(READOUT_MUTED));
}

fn summary_line(ui: &mut egui::Ui, color: Color32, text: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 18.0), egui::Sense::hover());
        ui.painter().rect_filled(
            egui::Rect::from_center_size(rect.center(), egui::vec2(7.0, 7.0)),
            0.0,
            color,
        );
        ui.label(RichText::new(text).size(13.0).color(TEXT));
    });
}

fn thousands(n: usize) -> String {
    let s = n.to_string();
    let len = s.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

// ---------------------------------------------------------------------- tray & messages

/// Resolves the saved priority adapter against the current adapter list, defaulting to the
/// first active adapter when nothing matches yet.
fn resolve_priority_adapter(
    status: &NetworkStatus,
    saved: Option<network::PriorityAdapter>,
) -> Option<network::PriorityAdapter> {
    if let Some(saved) = saved {
        if let Some(adapter) = status.adapters.iter().find(|adapter| {
            (!saved.guid.is_empty() && adapter.guid == saved.guid) || adapter.name == saved.name
        }) {
            return Some(network::PriorityAdapter {
                name: adapter.name.clone(),
                guid: adapter.guid.clone(),
            });
        }
    }
    status
        .adapters
        .first()
        .map(|adapter| network::PriorityAdapter {
            name: adapter.name.clone(),
            guid: adapter.guid.clone(),
        })
}

fn build_tray() -> Result<TrayIcon, Box<dyn std::error::Error>> {
    let icon = icon::tray_icon(32).ok_or("failed to build tray icon")?;
    let tray = TrayIconBuilder::new()
        .with_tooltip("CleanBoost")
        .with_icon(icon)
        .build()?;
    Ok(tray)
}

fn game_mode_enabled_text(state: &GameModeState) -> String {
    let mut parts: Vec<String> = Vec::new();
    if state.power_plan_high && state.power_plan_prev.is_some() {
        parts.push("power plan set to High performance".to_string());
    }
    if state.visual_changed() {
        parts.push("visual effects off".to_string());
    }
    if state.dvr_changed() {
        parts.push("Game DVR off".to_string());
    }
    if !state.suspended.is_empty() {
        parts.push(format!(
            "{} background {} paused",
            state.suspended.len(),
            if state.suspended.len() == 1 { "app" } else { "apps" }
        ));
    }
    if !state.priorities.is_empty() {
        parts.push(format!(
            "{} game process priority raised",
            state.priorities.len()
        ));
    }
    if state.memory_freed > 0 {
        parts.push(format!("{} of memory freed", format_bytes(state.memory_freed)));
    }
    if state.standby_purged {
        parts.push("standby list purged".to_string());
    }
    if parts.is_empty() {
        "Game Mode is on.".to_string()
    } else {
        format!("Game Mode is on: {}.", parts.join(", "))
    }
}

fn game_mode_disabled_text(report: &RestoreReport) -> String {
    let mut parts: Vec<String> = Vec::new();
    if report.resumed > 0 {
        parts.push(format!(
            "{} {} resumed",
            report.resumed,
            if report.resumed == 1 { "app" } else { "apps" }
        ));
    }
    if report.priorities_restored > 0 {
        parts.push(format!(
            "{} priority change{} reverted",
            report.priorities_restored,
            if report.priorities_restored == 1 { "" } else { "s" }
        ));
    }
    if report.power_plan_restored {
        parts.push("power plan restored".to_string());
    }
    if report.visual_restored {
        parts.push("visual effects restored".to_string());
    }
    if report.dvr_restored {
        parts.push("Game DVR settings restored".to_string());
    }
    if parts.is_empty() {
        "Game Mode is off.".to_string()
    } else {
        format!("Game Mode is off: {}.", parts.join(", "))
    }
}

fn game_mode_recovered_text(report: &RestoreReport) -> String {
    let mut parts: Vec<String> = Vec::new();
    if report.resumed > 0 {
        parts.push(format!(
            "{} {} resumed",
            report.resumed,
            if report.resumed == 1 { "app" } else { "apps" }
        ));
    }
    if report.priorities_restored > 0 {
        parts.push(format!(
            "{} priority change{} reverted",
            report.priorities_restored,
            if report.priorities_restored == 1 { "" } else { "s" }
        ));
    }
    if report.power_plan_restored {
        parts.push("power plan restored".to_string());
    }
    if report.visual_restored {
        parts.push("visual effects restored".to_string());
    }
    if report.dvr_restored {
        parts.push("Game DVR settings restored".to_string());
    }
    if parts.is_empty() {
        "Closed a Game Mode session left over from a previous run.".to_string()
    } else {
        format!(
            "Closed a Game Mode session left over from a previous run: {}.",
            parts.join(", ")
        )
    }
}

// ---------------------------------------------------------------------- process table

const PROC_ROW_H: f32 = 27.0;

struct ProcColumns {
    pad: f32,
    gap: f32,
    name_w: f32,
    pid_w: f32,
    cpu_w: f32,
    mem_w: f32,
    disk_w: f32,
}

impl ProcColumns {
    fn name_left(&self) -> f32 {
        self.pad
    }
    fn name_right(&self) -> f32 {
        self.pad + self.name_w
    }
    fn pid_left(&self) -> f32 {
        self.name_right() + self.gap
    }
    fn pid_right(&self) -> f32 {
        self.pid_left() + self.pid_w
    }
    fn cpu_right(&self) -> f32 {
        self.pid_right() + self.gap + self.cpu_w
    }
    fn mem_right(&self) -> f32 {
        self.cpu_right() + self.gap + self.mem_w
    }
    fn disk_right(&self) -> f32 {
        self.mem_right() + self.gap + self.disk_w
    }
}

fn paint_process_header(
    ui: &mut egui::Ui,
    table_w: f32,
    cols: &ProcColumns,
    sort_col: SortCol,
    sort_desc: bool,
    clicked: &mut Option<SortCol>,
) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(table_w, 32.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, HAIRLINE));

    let left = rect.left();
    let cy = rect.center().y;
    let font = body_font(11.8);
    let entries: [(SortCol, &str, f32, f32, bool); 5] = [
        (SortCol::Name, "Process", cols.name_left(), cols.name_right(), false),
        (SortCol::Pid, "PID", cols.pid_left(), cols.pid_right(), false),
        (SortCol::Cpu, "CPU", cols.cpu_right() - cols.cpu_w, cols.cpu_right(), true),
        (SortCol::Mem, "Memory", cols.mem_right() - cols.mem_w, cols.mem_right(), true),
        (SortCol::Disk, "Disk I/O", cols.disk_right() - cols.disk_w, cols.disk_right(), true),
    ];

    for (idx, (col, label, cell_left, cell_right, right_aligned)) in entries.into_iter().enumerate() {
        let active = col == sort_col;
        let arrow = if active {
            if sort_desc { " v" } else { " ^" }
        } else {
            ""
        };
        let text = format!("{label}{arrow}");
        let color = if active { TEXT } else { TEXT_3 };
        if right_aligned {
            painter.text(
                egui::pos2(left + cell_right, cy),
                egui::Align2::RIGHT_CENTER,
                text,
                font.clone(),
                color,
            );
        } else {
            painter.text(
                egui::pos2(left + cell_left, cy),
                egui::Align2::LEFT_CENTER,
                text,
                font.clone(),
                color,
            );
        }
        let hit = egui::Rect::from_min_max(
            egui::pos2(left + cell_left, rect.top()),
            egui::pos2(left + cell_right, rect.bottom()),
        );
        let response = ui.interact(
            hit,
            ui.scope_id().with(("proc_sort", idx)),
            egui::Sense::click(),
        );
        if response.clicked() {
            *clicked = Some(col);
        }
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }
}

fn paint_process_row(
    ui: &mut egui::Ui,
    table_w: f32,
    cols: &ProcColumns,
    info: &ProcInfo,
    ctx: &egui::Context,
    icon_cache: &mut HashMap<PathBuf, Option<egui::TextureHandle>>,
    fallback_icon: egui::TextureId,
) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(table_w, PROC_ROW_H), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.hline(
        rect.x_range(),
        rect.bottom(),
        Stroke::new(1.0, HAIRLINE_SOFT),
    );

    let left = rect.left();
    let cy = rect.center().y;
    let mono = FontId::new(12.0, mono_family());
    let name_font = body_font(13.0);

    // App icon (or the neutral gray fallback).
    let tex = exe_icon_texture(ctx, icon_cache, info.exe.as_deref());
    let icon_rect = egui::Rect::from_min_size(
        egui::pos2(left + cols.name_left(), cy - 8.0),
        egui::vec2(16.0, 16.0),
    );
    draw_icon(&painter, icon_rect, tex, fallback_icon);

    let max_chars = ((cols.name_w - 30.0) / 6.7).max(6.0) as usize;
    let name = truncate_name(&info.name, max_chars);

    painter.text(
        egui::pos2(left + cols.name_left() + 22.0, cy),
        egui::Align2::LEFT_CENTER,
        name,
        name_font,
        TEXT,
    );
    painter.text(
        egui::pos2(left + cols.pid_left(), cy),
        egui::Align2::LEFT_CENTER,
        info.pid.to_string(),
        mono.clone(),
        TEXT_2,
    );

    let cpu_color = if info.cpu >= 50.0 {
        DANGER
    } else if info.cpu >= 10.0 {
        ACCENT_TEXT
    } else {
        TEXT
    };
    painter.text(
        egui::pos2(left + cols.cpu_right(), cy),
        egui::Align2::RIGHT_CENTER,
        format!("{:.1}%", info.cpu),
        mono.clone(),
        cpu_color,
    );
    painter.text(
        egui::pos2(left + cols.mem_right(), cy),
        egui::Align2::RIGHT_CENTER,
        format_bytes(info.mem),
        mono.clone(),
        TEXT,
    );
    let disk_color = if info.disk_bps > 0 { ACCENT_TEXT } else { TEXT_3 };
    painter.text(
        egui::pos2(left + cols.disk_right(), cy),
        egui::Align2::RIGHT_CENTER,
        format_rate(info.disk_bps),
        mono,
        disk_color,
    );
}

#[allow(clippy::too_many_arguments)]
fn game_picker_row(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    icon_cache: &mut HashMap<PathBuf, Option<egui::TextureHandle>>,
    fallback_icon: egui::TextureId,
    exe: Option<&Path>,
    title: &str,
    subtitle: Option<&str>,
    right: &str,
    selected: bool,
    enabled: bool,
) -> bool {
    let width = ui.available_width();
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 30.0), sense);
    let hovered = enabled && response.hovered();
    let painter = ui.painter_at(rect);
    if selected {
        painter.rect_filled(rect, CornerRadius::same(3), ACCENT_SOFT);
        painter.rect_stroke(
            rect,
            CornerRadius::same(3),
            Stroke::new(1.0, ACCENT),
            egui::StrokeKind::Inside,
        );
    } else if hovered {
        painter.rect_filled(rect, CornerRadius::same(3), SURFACE_2);
    }
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 15.0, rect.center().y),
        egui::vec2(20.0, 20.0),
    );
    let tex = exe_icon_texture(ctx, icon_cache, exe);
    draw_icon(&painter, icon_rect, tex, fallback_icon);
    let name_color = if selected {
        ACCENT_TEXT
    } else if enabled {
        TEXT
    } else {
        TEXT_2
    };
    let galley = painter.layout_no_wrap(title.to_owned(), display_font(13.0), name_color);
    let title_w = galley.size().x;
    let title_h = galley.size().y;
    painter.galley(
        egui::pos2(rect.left() + 32.0, rect.center().y - title_h / 2.0),
        galley,
        name_color,
    );
    if !right.is_empty() {
        painter.text(
            egui::pos2(rect.right() - 10.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            right,
            FontId::new(11.5, mono_family()),
            if selected { ACCENT_TEXT } else { TEXT_3 },
        );
    }
    if let Some(subtitle) = subtitle {
        let sub_left = rect.left() + 32.0 + title_w + 10.0;
        let sub_right = rect.right() - if right.is_empty() { 10.0 } else { 78.0 };
        if sub_right - sub_left > 24.0 {
            let clip = egui::Rect::from_min_max(
                egui::pos2(sub_left, rect.top()),
                egui::pos2(sub_right, rect.bottom()),
            );
            painter.with_clip_rect(clip).text(
                egui::pos2(sub_left, rect.center().y),
                egui::Align2::LEFT_CENTER,
                subtitle,
                body_font(11.5),
                TEXT_3,
            );
        }
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    enabled && response.clicked()
}

fn truncate_name(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars <= 2 {
        return text.chars().take(max_chars).collect();
    }
    let mut out: String = text.chars().take(max_chars - 2).collect();
    out.push_str("..");
    out
}

// ---------------------------------------------------------------------- benchmark UI

const BENCH_BASE_COLOR: Color32 = ACCENT;
const BENCH_ON_COLOR: Color32 = Color32::from_rgb(240, 136, 62);
const BENCH_BASE_LEGEND: &str = "Game Mode off";
const BENCH_ON_LEGEND: &str = "Game Mode on";

fn bench_axis_label(value: f64) -> String {
    if value.abs() >= 100.0 {
        format!("{value:.0}")
    } else if value.abs() >= 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    }
}

fn bench_points(xs: &[f32], ys: &[f32]) -> Vec<(f32, f32)> {
    xs.iter().zip(ys.iter()).map(|(x, y)| (*x, *y)).collect()
}

fn bench_index_points(ys: &[f32]) -> Vec<(f32, f32)> {
    ys.iter()
        .enumerate()
        .map(|(i, y)| (i as f32, *y))
        .collect()
}

fn bench_downsample(points: &[(f32, f32)], max_points: usize) -> Vec<(f32, f32)> {
    if points.len() <= max_points || max_points == 0 {
        return points.to_vec();
    }
    let bucket = points.len().div_ceil(max_points);
    points
        .chunks(bucket)
        .map(|chunk| {
            let x = chunk.last().map(|p| p.0).unwrap_or(0.0);
            let y = chunk.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max);
            (x, y)
        })
        .collect()
}

fn paint_chart_legend(painter: &egui::Painter, rect: egui::Rect, items: &[(&str, Color32)]) {
    let mut lx = rect.right() - 14.0;
    for (label, color) in items.iter().rev() {
        let tw = label.chars().count() as f32 * 5.9 + 16.0;
        lx -= tw;
        painter.rect_filled(
            egui::Rect::from_min_size(egui::pos2(lx, rect.top() + 11.5), egui::vec2(8.0, 8.0)),
            CornerRadius::same(2),
            *color,
        );
        painter.text(
            egui::pos2(lx + 12.0, rect.top() + 16.0),
            egui::Align2::LEFT_CENTER,
            *label,
            body_font(10.5),
            TEXT_2,
        );
        lx -= 10.0;
    }
}

fn paint_line_chart(
    ui: &mut egui::Ui,
    title: &str,
    unit: &str,
    series: &[(&str, Color32, Vec<(f32, f32)>)],
    height: f32,
) {
    let width = ui.available_width();
    if width < 120.0 {
        return;
    }
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(3), DEEP);
    painter.rect_stroke(
        rect,
        CornerRadius::same(3),
        Stroke::new(1.0, HAIRLINE_SOFT),
        egui::StrokeKind::Inside,
    );
    painter.text(
        egui::pos2(rect.left() + 14.0, rect.top() + 16.0),
        egui::Align2::LEFT_CENTER,
        format!("{title}  ({unit})"),
        display_font(12.5),
        TEXT,
    );
    let legend: Vec<(&str, Color32)> = series.iter().map(|(label, color, _)| (*label, *color)).collect();
    paint_chart_legend(&painter, rect, &legend);

    let plot = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 54.0, rect.top() + 32.0),
        egui::pos2(rect.right() - 14.0, rect.bottom() - 22.0),
    );
    if plot.width() < 20.0 || plot.height() < 10.0 {
        return;
    }
    let mut x_max = 0.0f32;
    let mut y_max = 0.0f32;
    for (_, _, points) in series {
        for (x, y) in points {
            if x.is_finite() && y.is_finite() {
                x_max = x_max.max(*x);
                y_max = y_max.max(*y);
            }
        }
    }
    if x_max <= 0.0 {
        x_max = 1.0;
    }
    if y_max <= 0.0 {
        y_max = 1.0;
    }
    let y_top = y_max * 1.15;
    let mono = FontId::new(10.0, mono_family());

    for i in 0..=4 {
        let fraction = i as f32 / 4.0;
        let y = plot.bottom() - plot.height() * fraction;
        painter.line_segment(
            [egui::pos2(plot.left(), y), egui::pos2(plot.right(), y)],
            Stroke::new(1.0, HAIRLINE_SOFT),
        );
        painter.text(
            egui::pos2(plot.left() - 6.0, y),
            egui::Align2::RIGHT_CENTER,
            bench_axis_label(y_top as f64 * fraction as f64),
            mono.clone(),
            TEXT_3,
        );
    }
    for i in 0..=4 {
        let fraction = i as f32 / 4.0;
        let x = plot.left() + plot.width() * fraction;
        painter.line_segment(
            [egui::pos2(x, plot.top()), egui::pos2(x, plot.bottom())],
            Stroke::new(1.0, Color32::from_rgb(24, 30, 38)),
        );
        painter.text(
            egui::pos2(x, plot.bottom() + 12.0),
            egui::Align2::CENTER_CENTER,
            bench_axis_label(x_max as f64 * fraction as f64),
            mono.clone(),
            TEXT_3,
        );
    }
    for (_, color, points) in series {
        let clean: Vec<(f32, f32)> = points
            .iter()
            .copied()
            .filter(|(x, y)| x.is_finite() && y.is_finite())
            .collect();
        if clean.is_empty() {
            continue;
        }
        let reduced = bench_downsample(&clean, 420);
        let mapped: Vec<egui::Pos2> = reduced
            .iter()
            .map(|(x, y)| {
                egui::pos2(
                    plot.left() + (x.clamp(0.0, x_max) / x_max) * plot.width(),
                    plot.bottom() - (y.clamp(0.0, y_top) / y_top) * plot.height(),
                )
            })
            .collect();
        if mapped.len() == 1 {
            painter.circle_filled(mapped[0], 3.0, *color);
        } else {
            painter.add(egui::Shape::line(mapped, Stroke::new(1.7, *color)));
        }
    }
}

fn paint_bar_chart(
    ui: &mut egui::Ui,
    title: &str,
    unit: &str,
    cats: &[(String, f64, f64)],
    height: f32,
) {
    let width = ui.available_width();
    if width < 120.0 {
        return;
    }
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(3), DEEP);
    painter.rect_stroke(
        rect,
        CornerRadius::same(3),
        Stroke::new(1.0, HAIRLINE_SOFT),
        egui::StrokeKind::Inside,
    );
    painter.text(
        egui::pos2(rect.left() + 14.0, rect.top() + 16.0),
        egui::Align2::LEFT_CENTER,
        format!("{title}  ({unit})"),
        display_font(12.5),
        TEXT,
    );
    paint_chart_legend(
        &painter,
        rect,
        &[
            (BENCH_BASE_LEGEND, BENCH_BASE_COLOR),
            (BENCH_ON_LEGEND, BENCH_ON_COLOR),
        ],
    );

    let plot = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 54.0, rect.top() + 32.0),
        egui::pos2(rect.right() - 14.0, rect.bottom() - 34.0),
    );
    if plot.width() < 20.0 || plot.height() < 10.0 {
        return;
    }
    let mut max_value = 0.0f64;
    for (_, base, on) in cats {
        max_value = max_value.max(*base).max(*on);
    }
    if max_value <= 0.0 {
        max_value = 1.0;
    }
    let y_top = max_value * 1.18;
    let mono = FontId::new(10.0, mono_family());

    for i in 0..=4 {
        let fraction = i as f32 / 4.0;
        let y = plot.bottom() - plot.height() * fraction;
        painter.line_segment(
            [egui::pos2(plot.left(), y), egui::pos2(plot.right(), y)],
            Stroke::new(1.0, HAIRLINE_SOFT),
        );
        painter.text(
            egui::pos2(plot.left() - 6.0, y),
            egui::Align2::RIGHT_CENTER,
            bench_axis_label(y_top * fraction as f64),
            mono.clone(),
            TEXT_3,
        );
    }

    if cats.is_empty() {
        return;
    }
    let count = cats.len() as f32;
    let group = plot.width() / count;
    let inner = (group * 0.68).max(4.0);
    let bar_w = ((inner - 3.0) / 2.0).max(1.5);
    let label_y = plot.bottom() + 18.0;

    for (i, (label, base, on)) in cats.iter().enumerate() {
        let gx = plot.left() + group * i as f32 + (group - inner) / 2.0;
        for (si, value) in [*base, *on].iter().enumerate() {
            let bh = ((value.max(0.0) / y_top) as f32 * plot.height()).max(1.0);
            let x = gx + si as f32 * (bar_w + 2.0);
            let y = plot.bottom() - bh;
            let color = if si == 0 {
                BENCH_BASE_COLOR
            } else {
                BENCH_ON_COLOR
            };
            painter.rect_filled(
                egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(bar_w, bh)),
                CornerRadius::same(2),
                color,
            );
            if cats.len() <= 8 {
                painter.text(
                    egui::pos2(x + bar_w / 2.0, (y - 9.0).max(plot.top() + 6.0)),
                    egui::Align2::CENTER_CENTER,
                    bench_axis_label(*value),
                    mono.clone(),
                    TEXT_2,
                );
            }
        }
        let center_x = plot.left() + group * (i as f32 + 0.5);
        let short = truncate_name(label, if cats.len() > 5 { 9 } else { 14 });
        painter.text(
            egui::pos2(center_x, label_y),
            egui::Align2::CENTER_CENTER,
            short,
            body_font(10.5),
            TEXT_2,
        );
    }
}

fn bench_section_title(ui: &mut egui::Ui, title: &str) {
    ui.add_space(16.0);
    ui.label(display_text(title, 16.0, TEXT));
    ui.add_space(6.0);
}

fn bench_cell(ui: &mut egui::Ui, width: f32, text: &str, color: Color32, size: f32, numeric: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 19.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    if numeric {
        painter.text(
            egui::pos2(rect.right() - 2.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            text,
            FontId::new(size, mono_family()),
            color,
        );
    } else {
        painter.text(
            egui::pos2(rect.left() + 2.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            text,
            body_font(size),
            color,
        );
    }
}

fn bench_report_ui(ui: &mut egui::Ui, report: &BenchmarkReport) {
    if report.phases.len() < 2 {
        ui.add_space(14.0);
        panel_pad(ui, |ui| {
            ui.label(
                RichText::new("The report does not contain two complete phases, so no comparison is available.")
                    .size(12.5)
                    .color(TEXT_2),
            );
        });
        return;
    }
    let a = &report.phases[0];
    let b = &report.phases[1];

    bench_section_title(ui, "Comparison: Baseline vs Game Mode on");
    panel_pad(ui, |ui| {
        egui::Grid::new("cb_bench_delta")
            .num_columns(4)
            .striped(true)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                bench_cell(ui, 232.0, "Metric", TEXT_3, 11.0, false);
                bench_cell(ui, 136.0, "Baseline (off)", TEXT_3, 11.0, true);
                bench_cell(ui, 136.0, "Game Mode on", TEXT_3, 11.0, true);
                bench_cell(ui, 168.0, "Change", TEXT_3, 11.0, true);
                ui.end_row();
                for row in benchmark::delta_rows(a, b) {
                    let (color, _) = match row.sign() {
                        1 => (SUCCESS, "better"),
                        -1 => (DANGER, "worse"),
                        _ => (TEXT_2, "even"),
                    };
                    let unit = if row.unit == "fps" || row.unit == "count" {
                        String::new()
                    } else {
                        format!(" {}", row.unit)
                    };
                    bench_cell(ui, 232.0, &row.name, TEXT, 12.5, false);
                    bench_cell(
                        ui,
                        136.0,
                        &format!("{:.*}{}", row.decimals, row.base, unit),
                        TEXT,
                        12.5,
                        true,
                    );
                    bench_cell(
                        ui,
                        136.0,
                        &format!("{:.*}{}", row.decimals, row.gm, unit),
                        TEXT,
                        12.5,
                        true,
                    );
                    bench_cell(ui, 168.0, &row.change_text(), color, 12.0, true);
                    ui.end_row();
                }
            });
        ui.add_space(6.0);
        ui.label(
            RichText::new(
                "Green means Game Mode on measured better, red worse, grey means the change is within noise (under 2%, or under the absolute tolerance for that metric). FPS and frame times come from the same deterministic workload in both phases. DNS is measured cold-cache (resolver cache flushed before every lookup, median reported). Game Mode does not tune the network; the ping summary uses the first target that answered, and 100% loss targets are left out of the ping charts.",
            )
            .size(11.5)
            .color(TEXT_3),
        );
    });

    bench_section_title(ui, "Frame rate & frame times");
    let fps_cats = vec![
        ("Average FPS".to_string(), a.fps.avg_fps, b.fps.avg_fps),
        ("1% low".to_string(), a.fps.low1_fps, b.fps.low1_fps),
        ("0.1% low".to_string(), a.fps.low01_fps, b.fps.low01_fps),
    ];
    paint_bar_chart(ui, "Frame rate (higher is better)", "FPS", &fps_cats, 220.0);
    ui.add_space(8.0);
    let ft_cats = vec![
        ("Average".to_string(), a.fps.avg_ms, b.fps.avg_ms),
        ("P95".to_string(), a.fps.p95_ms, b.fps.p95_ms),
        ("P99".to_string(), a.fps.p99_ms, b.fps.p99_ms),
        ("Max".to_string(), a.fps.max_ms, b.fps.max_ms),
    ];
    paint_bar_chart(ui, "Frame time (lower is better)", "ms", &ft_cats, 220.0);
    ui.add_space(8.0);
    let ft_series = [
        (BENCH_BASE_LEGEND, BENCH_BASE_COLOR, bench_index_points(&a.frametimes_ms)),
        (BENCH_ON_LEGEND, BENCH_ON_COLOR, bench_index_points(&b.frametimes_ms)),
    ];
    paint_line_chart(ui, "Frame times per frame (peaks kept when downsampled)", "ms / frame", &ft_series, 220.0);

    bench_section_title(ui, "Scheduler responsiveness");
    let sched_cats = vec![
        ("Average".to_string(), a.scheduler.avg_ms, b.scheduler.avg_ms),
        ("P95".to_string(), a.scheduler.p95_ms, b.scheduler.p95_ms),
        ("P99".to_string(), a.scheduler.p99_ms, b.scheduler.p99_ms),
        ("Max".to_string(), a.scheduler.max_ms, b.scheduler.max_ms),
        (
            "Spikes >5ms".to_string(),
            a.scheduler.spikes as f64,
            b.scheduler.spikes as f64,
        ),
    ];
    paint_bar_chart(ui, "Ticker lateness (lower is better)", "ms / spikes", &sched_cats, 220.0);
    ui.add_space(8.0);
    let ticker_series = [
        (BENCH_BASE_LEGEND, BENCH_BASE_COLOR, bench_index_points(&a.ticker_latency_ms)),
        (BENCH_ON_LEGEND, BENCH_ON_COLOR, bench_index_points(&b.ticker_latency_ms)),
    ];
    paint_line_chart(ui, "Ticker lateness per tick", "ms late vs 16 ms target", &ticker_series, 220.0);

    bench_section_title(ui, "Network latency");
    let mut ping_labels: Vec<String> = Vec::new();
    for target in a.net.targets.iter().chain(b.net.targets.iter()) {
        if !ping_labels.iter().any(|label| label == &target.label) {
            ping_labels.push(target.label.clone());
        }
    }
    let ping_cats: Vec<(String, f64, f64)> = ping_labels
        .iter()
        .filter_map(|label| {
            let base = a.net.targets.iter().find(|t| &t.label == label);
            let gm = b.net.targets.iter().find(|t| &t.label == label);
            let base_responds = base.map(|t| t.received > 0).unwrap_or(false);
            let gm_responds = gm.map(|t| t.received > 0).unwrap_or(false);
            if !base_responds && !gm_responds {
                return None;
            }
            Some((
                format!("{} avg", label),
                base.map(|t| t.avg_ms).unwrap_or(0.0),
                gm.map(|t| t.avg_ms).unwrap_or(0.0),
            ))
        })
        .collect();
    if !ping_cats.is_empty() {
        paint_bar_chart(ui, "Ping average per target (informational)", "ms", &ping_cats, 220.0);
        ui.add_space(8.0);
    }
    if !a.net.primary_rtts_ms.is_empty() || !b.net.primary_rtts_ms.is_empty() {
        let rtt_series = [
            (BENCH_BASE_LEGEND, BENCH_BASE_COLOR, bench_index_points(&a.net.primary_rtts_ms)),
            (BENCH_ON_LEGEND, BENCH_ON_COLOR, bench_index_points(&b.net.primary_rtts_ms)),
        ];
        paint_line_chart(
            ui,
            &format!("Ping RTT per echo reply: {}", a.net.primary_label),
            "ms",
            &rtt_series,
            220.0,
        );
        ui.add_space(8.0);
    }
    panel_pad(ui, |ui| {
        egui::Grid::new("cb_bench_ping")
            .num_columns(7)
            .striped(true)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                for label in ["Phase", "Target", "Received", "Loss", "Avg", "Jitter", "Max"] {
                    bench_cell(ui, 112.0, label, TEXT_3, 11.0, label != "Phase" && label != "Target");
                }
                ui.end_row();
                for phase in [a, b] {
                    for target in &phase.net.targets {
                        let short_phase = if phase.label.starts_with("Baseline") { "Baseline" } else { "Game Mode" };
                        bench_cell(ui, 112.0, short_phase, TEXT_2, 12.0, false);
                        bench_cell(ui, 112.0, &format!("{} ({})", target.label, target.host), TEXT, 12.0, false);
                        bench_cell(ui, 112.0, &format!("{}/{}", target.received, target.sent), TEXT, 12.0, true);
                        bench_cell(ui, 112.0, &format!("{:.0}%", target.loss_pct), if target.loss_pct > 0.0 { WARN } else { TEXT }, 12.0, true);
                        bench_cell(ui, 112.0, &format!("{:.1} ms", target.avg_ms), TEXT, 12.0, true);
                        bench_cell(ui, 112.0, &format!("{:.1} ms", target.jitter_ms), TEXT, 12.0, true);
                        bench_cell(ui, 112.0, &format!("{:.1} ms", target.max_ms), TEXT, 12.0, true);
                        ui.end_row();
                    }
                }
            });
    });

    bench_section_title(ui, "Disk throughput");
    let disk_cats = vec![
        ("Write MB/s".to_string(), a.disk.write_mbps, b.disk.write_mbps),
        ("Read MB/s".to_string(), a.disk.read_mbps, b.disk.read_mbps),
    ];
    paint_bar_chart(ui, "Sequential 16 MB write + flush / read (higher is better)", "MB/s", &disk_cats, 220.0);
    for (phase, disk) in [(a, &a.disk), (b, &b.disk)] {
        if let Some(note) = &disk.note {
            ui.add_space(6.0);
            ui.label(RichText::new(format!("{}: {}", phase.label, note)).size(12.0).color(WARN));
        }
    }

    bench_section_title(ui, "System activity during the run");
    let cpu_series = [
        (BENCH_BASE_LEGEND, BENCH_BASE_COLOR, bench_points(&a.t_secs, &a.cpu_pct)),
        (BENCH_ON_LEGEND, BENCH_ON_COLOR, bench_points(&b.t_secs, &b.cpu_pct)),
    ];
    paint_line_chart(ui, "CPU usage over time", "%", &cpu_series, 210.0);
    ui.add_space(8.0);
    let a_mem: Vec<f32> = a.mem_used_bytes.iter().map(|v| (v / 1e9) as f32).collect();
    let b_mem: Vec<f32> = b.mem_used_bytes.iter().map(|v| (v / 1e9) as f32).collect();
    let mem_series = [
        (BENCH_BASE_LEGEND, BENCH_BASE_COLOR, bench_points(&a.t_secs, &a_mem)),
        (BENCH_ON_LEGEND, BENCH_ON_COLOR, bench_points(&b.t_secs, &b_mem)),
    ];
    paint_line_chart(ui, "Memory used over time", "GB", &mem_series, 210.0);
    ui.add_space(8.0);
    let a_rx: Vec<f32> = a.net_rx_bps.iter().map(|v| (v / 1024.0) as f32).collect();
    let a_tx: Vec<f32> = a.net_tx_bps.iter().map(|v| (v / 1024.0) as f32).collect();
    let b_rx: Vec<f32> = b.net_rx_bps.iter().map(|v| (v / 1024.0) as f32).collect();
    let b_tx: Vec<f32> = b.net_tx_bps.iter().map(|v| (v / 1024.0) as f32).collect();
    let net_series = [
        ("Off: receive", BENCH_BASE_COLOR, bench_points(&a.t_secs, &a_rx)),
        ("Off: send", Color32::from_rgb(96, 152, 178), bench_points(&a.t_secs, &a_tx)),
        ("On: receive", BENCH_ON_COLOR, bench_points(&b.t_secs, &b_rx)),
        ("On: send", Color32::from_rgb(168, 112, 82), bench_points(&b.t_secs, &b_tx)),
    ];
    paint_line_chart(ui, "Network throughput over time", "KB/s", &net_series, 210.0);
    ui.add_space(8.0);
    let a_dr: Vec<f32> = a.disk_read_bps.iter().map(|v| (v / 1_048_576.0) as f32).collect();
    let a_dw: Vec<f32> = a.disk_write_bps.iter().map(|v| (v / 1_048_576.0) as f32).collect();
    let b_dr: Vec<f32> = b.disk_read_bps.iter().map(|v| (v / 1_048_576.0) as f32).collect();
    let b_dw: Vec<f32> = b.disk_write_bps.iter().map(|v| (v / 1_048_576.0) as f32).collect();
    let disk_series = [
        ("Off: read", BENCH_BASE_COLOR, bench_points(&a.t_secs, &a_dr)),
        ("Off: write", Color32::from_rgb(96, 152, 178), bench_points(&a.t_secs, &a_dw)),
        ("On: read", BENCH_ON_COLOR, bench_points(&b.t_secs, &b_dr)),
        ("On: write", Color32::from_rgb(168, 112, 82), bench_points(&b.t_secs, &b_dw)),
    ];
    paint_line_chart(ui, "Disk activity over time", "MB/s", &disk_series, 210.0);

    bench_section_title(ui, "Environment");
    panel_pad(ui, |ui| {
        let effects = |value: Option<bool>| match value {
            Some(true) => "On",
            Some(false) => "Off",
            None => "Unknown",
        };
        egui::Grid::new("cb_bench_env")
            .num_columns(3)
            .striped(true)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                bench_cell(ui, 260.0, "Setting", TEXT_3, 11.0, false);
                bench_cell(ui, 220.0, "Baseline (off)", TEXT_3, 11.0, false);
                bench_cell(ui, 220.0, "Game Mode on", TEXT_3, 11.0, false);
                ui.end_row();
                let rows = [
                    ("Power plan".to_string(), a.env.power_plan.clone(), b.env.power_plan.clone()),
                    (
                        "Visual effects".to_string(),
                        effects(a.env.visual_effects).to_string(),
                        effects(b.env.visual_effects).to_string(),
                    ),
                    (
                        "Background apps".to_string(),
                        format!("{} running / {} suspended", a.env.background_apps_total, a.env.background_apps_suspended),
                        format!("{} running / {} suspended", b.env.background_apps_total, b.env.background_apps_suspended),
                    ),
                    (
                        "Processes".to_string(),
                        a.proc_count.to_string(),
                        b.proc_count.to_string(),
                    ),
                    (
                        "Memory".to_string(),
                        format!("{} used of {}", format_bytes(a.env.mem_used), format_bytes(a.env.mem_total)),
                        format!("{} used of {}", format_bytes(b.env.mem_used), format_bytes(b.env.mem_total)),
                    ),
                ];
                for (name, left, right) in rows {
                    bench_cell(ui, 260.0, &name, TEXT, 12.5, false);
                    bench_cell(ui, 220.0, &left, TEXT, 12.0, false);
                    bench_cell(ui, 220.0, &right, TEXT, 12.0, false);
                    ui.end_row();
                }
            });
    });
}
