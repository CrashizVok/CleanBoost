<img src="resources/icon.png" alt="CleanBoost icon" width="96" align="right" />

# CleanBoost

**A lightweight, portable Windows 11 cleanup, tuning and game-boosting toolkit.**  
Single executable · Rust + egui · Reversible changes · No installer · No telemetry

![Platform: Windows 11](https://img.shields.io/badge/platform-Windows%2011-23c4da)
![Language: Rust](https://img.shields.io/badge/language-Rust-orange)
![License: PolyForm Noncommercial 1.0.0](https://img.shields.io/badge/license-PolyForm%20Noncommercial%201.0.0-blue)
![Version](https://img.shields.io/badge/version-1.0.0-23c4da)

CleanBoost combines the everyday tools you would otherwise need several utilities for: a cleaner that moves files to a restorable quarantine, a live system monitor and memory optimizer, a Sleeper that pauses resource-heavy background apps, network repair and latency tools, a Game Mode that keeps itself applied automatically, startup management, an app uninstaller, disk and duplicate analysis, a winget software updater, a minimal registry cleaner, a tray quick panel and a built-in Game Mode benchmark.

## Highlights: what CleanBoost does best

- **Frame-time consistency is where Game Mode shines.** Averaged over 8 benchmark runs: **1% low FPS +12.0%**, **0.1% low FPS +18.0%**, **frame time P95 −15.5%**, **P99 −14.6%** and **max frame time −6.8%**, with average FPS up +3.5%. Smoother, more consistent frames — not just a bigger average number.
- **Lighter on memory.** Game Mode trims background working sets, purges the standby list and never trims the game process itself: average memory use dropped from **5.38 GB to 4.43 GB (−17.7%, about 1 GB)** during the benchmark runs.
- **A self-maintaining Game Mode.** It does not just apply settings once: every 5 seconds it re-checks the power plan, visual effects, Game DVR, background apps and game priority, picks up games and background apps started later, and repeats the memory trim every 60 seconds — even while CleanBoost is hidden in the tray.
- **Golden standard profile, fully customisable.** Eight individual switches (Power plan, Visual effects, Game DVR, Background apps, Game priority, memory trim at start, auto-maintenance, periodic memory trim) with a one-click reset to the Golden standard defaults.
- **Reversible by design.** Every change is recorded before it is applied and restored on Game Mode off, app exit, or automatically on the next launch after a crash. DNS, network tweaks, startup items and registry removals all keep backups.
- **Sleeper for heavy background apps.** Detects user applications using high or medium CPU, memory or disk and suspends ("sleeps") every process of an app so it stops consuming resources until you wake it. Optional auto-sleep runs in the background (off by default; only targets windowless background apps, high usage by default, medium optional), never touches apps with a visible window, the foreground app, system processes or the Game Mode game, and resumes everything on exit or after a crash.
- **Quarantine instead of permanent deletion.** Every cleaner and duplicate-finder action can be undone per session until you choose to empty the quarantine.
- **All-in-one, portable, single EXE.** Cleaner, monitor, memory optimizer, Sleeper, network repair, Game Mode, startup manager, uninstaller, disk analyzer, duplicate finder, winget updater, registry cleaner, tray quick panel and benchmark in one executable — no installer, no telemetry.
- **A transparent built-in benchmark.** Deterministic two-phase workload, 2% + absolute noise thresholds, cold-cache DNS, per-ping samples and an exported HTML report with charts plus raw JSON.

---

## Features

### Game Mode

The default landing page is a single big toggle that applies a reversible performance profile and keeps it in place while it is active — including while CleanBoost sits hidden in the system tray.

**Golden standard profile** (all options enabled by default):

| Option | What it does |
| --- | --- |
| Power plan | Switches Windows to the High performance plan. |
| Visual effects | Turns off window animations and visual effects. |
| Game DVR | Disables Game DVR / background game recording. |
| Background apps | Suspends known background apps (OneDrive, Teams, Dropbox, Google Drive, Widgets, Copilot, SearchIndexer and similar) while Game Mode is on. |
| Game priority | Raises the selected game process(es) to High priority. |
| Memory trim at start | Trims background working sets and purges the Windows standby list when Game Mode starts. |
| Auto-maintenance | Every 5 seconds re-applies enabled optimizations that were undone, picks up newly started background apps and the game process, and keeps the profile enforced. |
| Periodic memory trim | Repeats the memory optimization every 60 seconds while Game Mode is on. The game process itself is never trimmed. |

- Every option can be switched off to create a **Custom** profile, saved in `%LOCALAPPDATA%\CleanBoost\gamemode_config.json`. A one-click **Reset to golden standard** button restores the defaults.
- **Game library & auto-detection**: pick your game from the live list of running processes (searchable) or from saved library entries. Games are remembered in `%LOCALAPPDATA%\CleanBoost\game_library.json`. When a saved game is running, it is detected automatically — also when Game Mode is switched on from the tray.
- **Game started later?** Auto-maintenance raises its priority as soon as the process appears, even if the game was not running when Game Mode was enabled.
- **Always reversible**: everything that is changed is recorded in `gamemode_state.json` *before* it is changed. Turning Game Mode off, exiting CleanBoost, or the next launch after a crash restores the original state.

### Cleaner

- Scans temp files, browser and app caches, logs, update leftovers and more.
- Selected files are moved to **Quarantine** instead of being deleted, grouped into sessions per clean. Any session can be restored with one click; emptying the quarantine permanently removes the files.
- An opt-in browser privacy category covers history/cookie-style cleanup for supported browsers.

### Monitor

- Live CPU, memory, disk and network readouts plus a sortable, filterable process table with app icons.
- **Memory optimizer** trims background working sets and purges the standby list (same effect as RAMMap's *Empty Standby List*). Apps stay open.

### Sleeper

- **Resource-aware detection**: background applications are classified as **High** or **Medium** usage from CPU (sampled over 500 ms), memory footprint and disk throughput:
  - High: ≥ 15% total CPU, ≥ 900 MB RAM or ≥ 5 MB/s disk
  - Medium: ≥ 4% total CPU, ≥ 300 MB RAM or ≥ 1 MB/s disk
- **Put to sleep**: suspending an app freezes every process of that application (all processes sharing its executable name) so it stops using CPU, disk and stops running — the app stays in memory and its window becomes unresponsive until it is woken. Woken apps resume exactly where they were; nothing is closed or deleted.
- **Automatic background sleeper (opt-in, off by default)**: when enabled, a background thread checks every 8 seconds and auto-sleeps **windowless** high usage apps (and medium usage apps too when *Also auto-sleep medium usage apps* is enabled). Apps with a visible window (including minimized ones) are never auto-slept, so an app you are using or might restore from the taskbar cannot be frozen behind your back. A 5-minute wake cooldown prevents an app you just woke from being put straight back to sleep.
- **Safe by default**: the foreground app, system processes (anything under the Windows directory and core Windows processes), CleanBoost itself, the Game Mode game and apps already paused by Game Mode are never slept.
- **Manual control**: a live list shows detected apps grouped per application with icon, process count / PID, tier badge, a *window* tag for apps with a visible window, CPU%, memory and disk/s, with **Sleep** / **Wake** buttons, **Scan now**, **Wake all**, and a count of sleeping processes.
- **Never left frozen**: every slept process is tracked in `sleeper_state.json`; *Wake* / *Wake all* on the Sleeper page, CleanBoost exit, or the next launch after a crash resumes them automatically.

### Network repair

- **Priority adapter**: choose which network adapter (e.g. `Ethernet 5`) optimizations focus on. The choice is saved in `network_priority.json`; a *Priority* badge marks it in the adapter list.
- **Ping & jitter test**: gateway of the priority adapter, Cloudflare (`1.1.1.1`), Google (`8.8.8.8`) and an optional custom host, with loss, min/avg/max, jitter and quality rating.
- **Quick repair**: flush the DNS resolver cache and clear the ARP cache.
- **DNS presets**: Cloudflare, Google and OpenDNS, applied to the priority adapter. Original DNS settings are backed up and can be restored.
- **Gaming latency tweaks**: `TcpAckFrequency=1` and `TCPNoDelay=1` on the priority adapter, with full backup and restore.
- **Experimental tweaks**: prefer IPv4 over IPv6 (`DisabledComponents=0x20`), disable `NetworkThrottlingIndex`, lower `SystemResponsiveness` to 10. All reversible; a reboot is required.
- **Advanced repairs**: renew DHCP, restart the priority adapter, reset Winsock, reset TCP/IP — each with a confirmation step.

### Startup

- Lists programs that start with Windows from the registry `Run` keys and Startup folders, with icons and command lines.
- Disabling a registry entry removes its `Run` value; Startup folder files are moved into CleanBoost's backup folder. Everything can be re-enabled.

### Tools

- **Uninstaller** — installed programs with filter, publisher and size, launching each program's own uninstaller.
- **Disk analyzer** — folder size breakdown with bars and file-type summary.
- **Duplicate finder** — finds duplicate files by content, keeps the first copy and can move the rest to quarantine.
- **Software updater** — checks and upgrades installed packages via `winget` (one or all).
- **Registry cleaner** — minimal, focused scan for dead uninstall entries and startup commands, with backup and restore of removed entries.

### Tray quick panel

- Left- or right-click the tray icon to open a compact borderless quick panel just above the taskbar (bottom-right of the work area).
- Shows live memory usage with **Optimize RAM**, a **Game Mode** toggle, **Quick clean**, **Network repair**, **Open CleanBoost** and **Exit**.
- The footer stays pinned to the bottom; the body scrolls and the panel grows automatically when a notice is shown.
- Closing the main window keeps CleanBoost running in the tray.

### Benchmark

- Compares the machine with **Game Mode off** and **Game Mode on** in a single guided run (about one minute) and always restores your previous settings afterwards.
- Saves an HTML report with SVG charts and a raw JSON copy to `Documents\CleanBoost-benchmark-<timestamp>.html` / `.json`.

---

## Benchmark methodology

Each phase measures the same set of workloads on the current profile:

| Area | Measurement |
| --- | --- |
| Synthetic frame rate | 1280×720 software workload, four hash rounds per pixel (~hundreds of FPS), two warm-up frames, 5 seconds. Reports average FPS, 1% low FPS, 0.1% low FPS, average / P95 / P99 / max frame time and a 16-bin frame-time histogram. |
| Scheduler responsiveness | A 60 Hz ticker (16 ms target) that sleeps and spin-waits the last 2 ms for 3 seconds. Reports average, P95, P99 and max lateness plus spikes above 5 ms. |
| Network | 10 ICMP pings each to the gateway, Cloudflare and Google (avg, jitter, loss, min/max) with per-ping samples plotted. The summary uses the first target that actually answers, because gateways/VPNs often drop ICMP; 100% loss targets stay in the table but are left out of the charts. |
| DNS | Cold-cache lookup latency: the resolver cache is flushed before every lookup, three hosts are measured and the median is reported. |
| Disk | Sequential 16 MB write with flush (`sync_all`) and sequential read throughput. |
| System activity | CPU usage, memory used, process count and network/disk throughput sampled every 300 ms during the phase. |
| Environment | Active power plan, visual effects state, background apps running/suspended, memory size. |

Changes are marked **better / worse / even** using a 2% relative threshold plus a per-metric absolute noise floor (for example ±0.05 ms for scheduler lateness, ±0.5 ms for ping), and percentages are hidden for tiny baselines. The benchmark is a deterministic CPU-side comparison — it is **not** a real game FPS measurement.

### Benchmark results — 8-run average

**Setup:** Windows 11 · 8 consecutive runs on 2026-12-16 between 23:08 and 23:14 · Golden standard profile · benchmark targets its own synthetic workload (no game process) · 5 s synthetic workload per phase. Baseline ran on the Balanced power plan with visual effects on; Game Mode on switched to High performance, turned visual effects off and suspended one background app.

![Game Mode impact summary — 8-run average](assets/benchmark-gains.svg)

![Frame rate comparison — 8-run average](assets/benchmark-fps.svg)

![Frame time percentiles — 8-run average](assets/benchmark-frametimes.svg)

![1% low FPS across the 8 consecutive runs](assets/benchmark-low1-runs.svg)

![Average CPU usage and memory used — 8-run average](assets/benchmark-system.svg)

#### What the numbers say

- **Best results — frame-time consistency:** the average FPS rose modestly (+3.5%), but the slowest frames improved far more: **1% low +12.0%**, **0.1% low +18.0%**, **P95 frame time −15.5%**, **P99 frame time −14.6%** and **max frame time −6.8%**. The per-run chart shows Game Mode on delivering the higher 1% low in 6 of the 8 runs; the remaining two runs show normal run-to-run noise (one baseline run was slowed by background load).
- **Best results — memory relief:** average memory use fell from **5.38 GB to 4.43 GB (−17.7%, about 1 GB less)** thanks to the start-up working-set trim and standby purge, while the game process itself is excluded from trimming.
- **CPU usage:** 31.5% → 21.1% on average (lower is better). Two of the eight baseline phases caught unrelated background load (60.7% and 83.5% CPU), so treat the exact CPU percentage as indicative; the direction (less background activity while Game Mode is on) is consistent.
- **Not tuned by Game Mode (shown for context):** DNS lookup (32.6 → 34.2 ms, +4.9%) stayed within noise as expected. Ping to Cloudflare averaged 42.3 → 34.4 ms and disk results moved in both directions between runs — these are network/cache variance, not Game Mode effects; use the ping test and network tweaks on the Network repair page for those.
- **Scheduler responsiveness:** both phases fired the 60 Hz ticker far below 0.1 ms lateness with zero spikes above 5 ms; microsecond differences are well inside noise.
- **Auto-maintenance:** background app suspension went from 0 to 1 app per run and the power plan/visual effect settings stayed enforced without manual steps.

#### Averaged comparison table

| Metric | Baseline avg (Game Mode off) | Game Mode on avg | Change | Read |
| --- | ---: | ---: | ---: | --- |
| Average FPS | 770.2 | 797.1 | **+3.5%** | Better |
| 1% low FPS | 580.6 | 650.2 | **+12.0%** | Better |
| 0.1% low FPS | 476.4 | 562.0 | **+18.0%** | Better — largest gain |
| Average frame time | 1.30 ms | 1.25 ms | **−3.8%** | Better |
| Frame time P95 | 1.59 ms | 1.35 ms | **−15.5%** | Better |
| Frame time P99 | 1.71 ms | 1.46 ms | **−14.6%** | Better |
| Max frame time | 2.35 ms | 2.19 ms | **−6.8%** | Better |
| Scheduler P99 lateness | 0.015 ms | 0.013 ms | −10.7% | Negligible (both far below 0.1 ms) |
| Scheduler max lateness | 0.033 ms | 0.037 ms | +9.7% | Noise (both far below 0.1 ms) |
| Scheduler spikes (>5 ms) | 0 | 0 | 0 | No spikes in either phase |
| Average CPU usage | 31.5% | 21.1% | −32.8% | Lower; baseline includes two background-load runs |
| Average memory used | 5.38 GB | 4.43 GB | **−17.7%** | Better — ~0.95 GB less |
| Processes | 259.6 | 260.2 | +0.2% | Unchanged |
| Background apps suspended | 0 | 1 | — | Auto-maintenance working |
| Disk sequential write | 105.1 MB/s | 187.6 MB/s | +78.5% | Cache/background variance, not a tweak |
| Disk sequential read | 4,237 MB/s | 3,641 MB/s | −14.1% | Cache variance, not a tweak |
| DNS lookup (cold cache) | 32.6 ms | 34.2 ms | +4.9% | Unchanged within noise; not tuned |
| Ping average (Cloudflare) | 42.3 ms | 34.4 ms | −18.5% | Informational; not tuned by Game Mode |
| Ping jitter | 13.1 ms | 8.6 ms | −34.4% | Informational; network noise |
| Ping loss | 7.5% | 6.3% | −1.2 pp | Informational; network noise |

*All values are arithmetic means over the 8 runs (the same JSON reports are what the built-in benchmark exports to `Documents`). The synthetic frame-rate workload runs at ~800 FPS on this machine, so these percentages describe frame-time stability under a deterministic CPU load — they are not a claim about any specific game's FPS.*

---

## Data locations

CleanBoost is portable: it writes only to the current user's profile.

| Path | Contents |
| --- | --- |
| `%LOCALAPPDATA%\CleanBoost\Quarantine\` | Quarantined files, grouped by clean session, with restore metadata. |
| `%LOCALAPPDATA%\CleanBoost\gamemode_state.json` | Live Game Mode state used for restoring everything (also enables crash recovery). |
| `%LOCALAPPDATA%\CleanBoost\gamemode_config.json` | Game Mode profile (Golden standard or custom). |
| `%LOCALAPPDATA%\CleanBoost\game_library.json` | Remembered games for Game Mode. |
| `%LOCALAPPDATA%\CleanBoost\sleeper_state.json` | Apps currently asleep (tracked by Sleeper) for wake/restore. |
| `%LOCALAPPDATA%\CleanBoost\sleeper_config.json` | Sleeper settings (auto-sleep high usage, include medium usage). |
| `%LOCALAPPDATA%\CleanBoost\network_priority.json` | Selected priority network adapter. |
| `%LOCALAPPDATA%\CleanBoost\network_dns_backup.json` | Original DNS settings before a preset was applied. |
| `%LOCALAPPDATA%\CleanBoost\network_gaming_backup.json` | Original TCP values before gaming latency tweaks. |
| `%LOCALAPPDATA%\CleanBoost\network_extra_backup.json` | Original values before experimental network tweaks. |
| `%LOCALAPPDATA%\CleanBoost\startup_disabled.json` | Registry startup entries disabled through CleanBoost. |
| `%LOCALAPPDATA%\CleanBoost\registry_backup.json` | Registry entries removed by the registry cleaner. |
| `Documents\CleanBoost-benchmark-<timestamp>.html` / `.json` | Benchmark report with charts and raw data. |

---

## Getting started

### Download

Download the latest `CleanBoost.exe` from the [Releases](../../releases) page and run it. No installation is required. CleanBoost runs elevated (the release executable embeds a `requireAdministrator` manifest) because Game Mode, startup management, registry cleaning and network tweaks need administrator rights.

> Windows 11 is the supported target (Windows 10 may work but is not tested).

### Build from source

Requirements: Windows with the MSVC build tools and a recent stable Rust toolchain (Rust 2024 edition).

```powershell
# Run the unit tests (debug builds are unelevated so tests can launch)
cargo test

# Build the portable release executable (admin manifest + embedded icon)
cargo build --release
# -> target\release\CleanBoost.exe
```

The release build embeds `resources/app.manifest` and generates the executable icon from `resources/icon.png` via `build.rs`. Debug builds stay unelevated; `--flyout` opens the quick panel directly (handy for UI work on the tray panel).

---

## Safety and limitations

- **Reversible by design.** Game Mode records previous values before every change and restores them on turn-off, app exit, or the next launch after a crash. Network DNS and tweak changes keep JSON backups with restore buttons. Quarantined files can be restored at any time until the quarantine is emptied.
- **No telemetry.** CleanBoost makes no update checks or analytics requests. Network features only send ICMP echo requests and DNS lookups you trigger.
- **Game Mode gains are modest.** Power plan, visual effects, DVR, background app suspension, memory trimming and process priority help consistency and responsiveness; they do not magically add GPU performance.
- **Network tweaks vary.** Gaming and experimental tweaks depend on your adapter, drivers, VPN and game; the experimental ones are unproven and require a reboot. Measure before and after with the ping test.
- **Benchmark scope.** The built-in benchmark is a synthetic single-thread CPU workload plus scheduler, network, DNS and disk probes. It is intended for relative comparison between Game Mode off and on, not as a game FPS benchmark.
- **Administrator rights required.** Some actions (protected processes, HKLM registry, adapter restarts) can fail on hardened systems; failures are shown as notices or notes in the report and never hidden.
- **Windows only.** CleanBoost relies on Win32 APIs, `netsh`, `powercfg`, `ipconfig`, `powercfg` and `winget`.

---

## License

**Copyright (c) 2026 Regő Botond Ronyecz**

Required Notice: Copyright (c) 2026 Regő Botond Ronyecz

This project is provided under the **PolyForm Noncommercial License 1.0.0**.

- Full terms: [`LICENSE`](LICENSE)
- License home: https://polyformproject.org/licenses/noncommercial/1.0.0

Source files carry the project copyright and license notice in their header comments.
