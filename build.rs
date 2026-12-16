// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

#[path = "src/ico.rs"]
mod ico;

use std::fs;
use std::path::PathBuf;

use image::imageops::FilterType;

fn main() {
    println!("cargo:rerun-if-changed=resources/app.manifest");
    println!("cargo:rerun-if-changed=resources/icon.png");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    // Unit tests are compiled as the bin target itself, and an embedded
    // `requireAdministrator` manifest would stop `cargo test` from launching them.
    // Dev builds stay unelevated; the release exe always gets the manifest + icon.
    if std::env::var("PROFILE").as_deref() != Ok("release") {
        return;
    }

    let manifest_dir = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by Cargo"),
    );
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR is set by Cargo"));

    let manifest_path = manifest_dir.join("resources").join("app.manifest");
    let icon_png_path = manifest_dir.join("resources").join("icon.png");

    let source = image::open(&icon_png_path)
        .expect("failed to read resources/icon.png")
        .to_rgba8();
    let sizes = [16u32, 24, 32, 48, 64, 128, 256];
    let images: Vec<(u32, Vec<u8>)> = sizes
        .iter()
        .map(|&size| {
            let pixels = if source.width() == size && source.height() == size {
                source.clone().into_raw()
            } else {
                image::imageops::resize(&source, size, size, FilterType::Lanczos3).into_raw()
            };
            (size, pixels)
        })
        .collect();

    let ico_path = out_dir.join("cleanboost.ico");
    fs::write(&ico_path, ico::build_ico(&images)).expect("failed to write generated icon");

    let rc_path = out_dir.join("cleanboost.rc");
    let rc = format!(
        "1 24 \"{}\"\n1 ICON \"{}\"\n",
        manifest_path.display().to_string().replace('\\', "/"),
        ico_path.display().to_string().replace('\\', "/")
    );
    fs::write(&rc_path, rc).expect("failed to write generated resource script");

    embed_resource::compile(&rc_path, embed_resource::NONE)
        .manifest_required()
        .expect("failed to embed the Windows manifest + icon");
}
