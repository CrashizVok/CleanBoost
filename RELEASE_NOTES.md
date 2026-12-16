# CleanBoost v1.0.0

First public release of CleanBoost — a portable Windows 11 cleanup, tuning and game-boosting toolkit written in Rust + egui.

## Highlights

- **Game Mode** with a Golden standard profile, per-option customization (Power plan, Visual effects, Game DVR, Background apps, Game priority, memory trim, auto-maintenance, periodic memory trim) and automatic 5-second maintenance while active — including while hidden in the tray.
- **Game library and auto-detection**: pick a game from running processes or saved library entries; the game's priority is raised automatically when it starts or restarts, even if Game Mode was enabled earlier.
- **Always reversible**: every tweak is recorded before it is applied and restored on Game Mode off, app exit, or the next launch after a crash.
- **Cleaner with Quarantine** and per-session restore (including browser privacy cleanup), live **Monitor** with memory optimizer, **Startup** manager.
- **Sleeper**: detects high and medium resource-usage background apps (CPU, memory, disk) and suspends every process of an app manually, or automatically in the background (opt-in, off by default, every 8 seconds, windowless apps only) with a 5-minute wake cooldown, protection for apps with a visible window / foreground app / system processes / Game Mode game, and automatic resume on exit or crash recovery.
- **Network repair** with a persisted **priority adapter**, ping & jitter test, DNS presets, gaming latency tweaks, experimental tweaks and advanced repairs — all backed up and restorable.
- **Tools**: uninstaller, disk analyzer, duplicate finder (quarantine duplicates), winget software updater, minimal registry cleaner with backup/restore.
- **Tray quick panel** with live memory readout, Optimize RAM, Game Mode toggle, Quick clean, Network repair, Open CleanBoost and Exit.
- **Built-in Game Mode benchmark** (synthetic frame rate, frame times, scheduler lateness, ping/DNS, disk throughput, system activity) that exports an HTML report with charts and raw JSON to Documents.
- Custom gunmetal/cyan UI with system fonts, animated Game Mode hero, breathing accent line and embedded application icon.

## Notes

- Windows 11 only, portable single executable, runs elevated (embedded administrator manifest).
- No telemetry; all backups and settings live in `%LOCALAPPDATA%\CleanBoost`, benchmark reports in `Documents`.
- Benchmarks are synthetic CPU-side comparisons and network tweaks depend on your setup — measure with the built-in tools.

## License

Copyright (c) 2026 Regő Botond Ronyecz — PolyForm Noncommercial License 1.0.0 (see LICENSE).
