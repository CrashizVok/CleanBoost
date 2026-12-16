// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::sync::OnceLock;

use eframe::egui;

const ICON_PNG: &[u8] = include_bytes!("../resources/icon.png");

fn source() -> Option<&'static image::RgbaImage> {
    static SOURCE: OnceLock<Option<image::RgbaImage>> = OnceLock::new();
    SOURCE
        .get_or_init(|| {
            image::load_from_memory(ICON_PNG)
                .ok()
                .map(|decoded| decoded.into_rgba8())
        })
        .as_ref()
}

/// RGBA pixels of the app icon scaled to `size` x `size`.
pub fn make_rgba(size: u32) -> Vec<u8> {
    let size = size.max(8);
    let Some(source) = source() else {
        return vec![0u8; (size * size * 4) as usize];
    };
    if source.width() == size && source.height() == size {
        return source.as_raw().clone();
    }
    let filter = if size < 64 {
        image::imageops::FilterType::Triangle
    } else {
        image::imageops::FilterType::Lanczos3
    };
    image::imageops::resize(source, size, size, filter).into_raw()
}

pub fn egui_icon(size: u32) -> egui::IconData {
    egui::IconData {
        rgba: make_rgba(size),
        width: size,
        height: size,
    }
}

pub fn tray_icon(size: u32) -> Option<tray_icon::Icon> {
    tray_icon::Icon::from_rgba(make_rgba(size), size, size).ok()
}
