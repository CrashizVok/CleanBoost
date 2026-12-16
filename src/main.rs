// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

#![windows_subsystem = "windows"]

mod app;
mod appicon;
mod benchmark;
mod cleaner;
mod gamemode;
mod gamelib;
mod icon;
#[allow(dead_code)]
mod ico;
mod memopt;
mod monitor;
mod network;
mod quarantine;
mod registry;
mod sleeper;
mod startup;
mod tools;
mod util;

use std::sync::Arc;

fn main() -> eframe::Result {
    let viewport = eframe::egui::ViewportBuilder::default()
        .with_title("CleanBoost")
        .with_inner_size([1120.0, 760.0])
        .with_min_inner_size([980.0, 640.0])
        .with_icon(Arc::new(icon::egui_icon(64)));

    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "CleanBoost",
        options,
        Box::new(|cc| Ok(Box::new(app::CleanBoostApp::new(cc)))),
    )
}
