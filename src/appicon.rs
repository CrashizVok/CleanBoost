// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

use std::collections::HashMap;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_FLAGS, SHGFI_ICON, SHGFI_LARGEICON};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};

#[derive(Clone, Debug)]
pub struct RawIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

static CACHE: OnceLock<Mutex<HashMap<PathBuf, Option<RawIcon>>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<PathBuf, Option<RawIcon>>> {
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Returns the shell icon for `exe` (usually 32x32 RGBA) or `None` if unavailable.
pub fn icon_for_exe(exe: &Path) -> Option<RawIcon> {
    let key = exe.to_path_buf();
    if let Ok(map) = cache().lock() {
        if let Some(cached) = map.get(&key) {
            return cached.clone();
        }
    }
    let extracted = extract_icon(exe);
    if let Ok(mut map) = cache().lock() {
        map.insert(key, extracted.clone());
    }
    extracted
}

fn extract_icon(exe: &Path) -> Option<RawIcon> {
    let wide: Vec<u16> = exe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut info = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0x80), // FILE_ATTRIBUTE_NORMAL
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_FLAGS(SHGFI_ICON.0 | SHGFI_LARGEICON.0),
        )
    };
    if ok == 0 || info.hIcon.is_invalid() {
        return None;
    }

    let result = unsafe { icon_pixels(info.hIcon) };
    unsafe {
        let _ = DestroyIcon(info.hIcon);
    }
    result
}

unsafe fn icon_pixels(icon: windows::Win32::UI::WindowsAndMessaging::HICON) -> Option<RawIcon> {
    unsafe {
        let mut ii = ICONINFO::default();
        if GetIconInfo(icon, &mut ii).is_err() || ii.hbmColor.is_invalid() {
            return None;
        }
        let result = bitmap_to_rgba(ii.hbmColor);
        let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
        }
        result
    }
}

unsafe fn bitmap_to_rgba(bitmap: HBITMAP) -> Option<RawIcon> {
    unsafe {
        let mut bm = BITMAP::default();
        let got = GetObjectW(
            HGDIOBJ(bitmap.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some((&mut bm as *mut BITMAP).cast::<c_void>()),
        );
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return None;
        }
        let width = bm.bmWidth as u32;
        let height = bm.bmHeight as u32;
        if width > 256 || height > 256 {
            return None;
        }

        let hdc: HDC = GetDC(None);
        if hdc.is_invalid() {
            return None;
        }
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut buffer = vec![0u8; (width * height * 4) as usize];
        let lines = GetDIBits(
            hdc,
            bitmap,
            0,
            height,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = ReleaseDC(None, hdc);
        if lines == 0 {
            return None;
        }

        // BGRA -> RGBA.
        let mut has_alpha = false;
        for chunk in buffer.chunks_exact_mut(4) {
            chunk.swap(0, 2);
            if chunk[3] != 0 {
                has_alpha = true;
            }
        }
        // Legacy icons without an alpha channel: treat non-black pixels as opaque.
        if !has_alpha {
            for chunk in buffer.chunks_exact_mut(4) {
                let opaque = chunk[0] != 0 || chunk[1] != 0 || chunk[2] != 0;
                chunk[3] = if opaque { 255 } else { 0 };
            }
        }

        Some(RawIcon {
            width,
            height,
            rgba: buffer,
        })
    }
}

/// A neutral gray fallback icon (rounded tile with a generic window glyph).
pub fn fallback_rgba(size: u32) -> Vec<u8> {
    let n = size.max(8) as usize;
    let mut out = vec![0u8; n * n * 4];
    let inv = 1.0 / (n as f32 - 1.0);
    let aa = 1.2 / n as f32;

    let sd_round = |px: f32, py: f32, hx: f32, hy: f32, r: f32| -> f32 {
        let qx = px.abs() - (hx - r);
        let qy = py.abs() - (hy - r);
        let ox = qx.max(0.0);
        let oy = qy.max(0.0);
        (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
    };
    let smooth = |e0: f32, e1: f32, x: f32| -> f32 {
        let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };

    for y in 0..n {
        for x in 0..n {
            let px = x as f32 * inv - 0.5;
            let py = y as f32 * inv - 0.5;
            let sd = sd_round(px, py, 0.46, 0.46, 0.20);
            let cov = 1.0 - smooth(-aa, aa, sd);
            let idx = (y * n + x) * 4;
            if cov <= 0.0 {
                continue;
            }
            // Tile: dark gray with a subtle lighter top edge.
            let mut r = 62.0;
            let mut g = 70.0;
            let mut b = 80.0;
            let ring = smooth(-0.075, -0.03, sd) * (1.0 - smooth(-0.03, -0.01, sd));
            r += ring * 34.0;
            g += ring * 38.0;
            b += ring * 42.0;
            // Window glyph: 2x2 lighter gray squares.
            let cell = sd_round(px.abs() - 0.135, py.abs() - 0.135, 0.085, 0.085, 0.03);
            let glyph = 1.0 - smooth(-aa, aa, cell);
            r += glyph * 70.0;
            g += glyph * 74.0;
            b += glyph * 78.0;
            out[idx] = r.min(255.0) as u8;
            out[idx + 1] = g.min(255.0) as u8;
            out[idx + 2] = b.min(255.0) as u8;
            out[idx + 3] = (cov * 255.0) as u8;
        }
    }
    out
}
