// CleanBoost - Windows 11 cleanup, tuning and game-boosting toolkit
// Copyright (c) 2026 Regő Botond Ronyecz
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Licensed under the PolyForm Noncommercial License 1.0.0 (see LICENSE).

pub fn build_ico(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let entries: Vec<(u32, Vec<u8>)> = images
        .iter()
        .map(|(size, rgba)| (*size, dib_entry(*size, rgba)))
        .collect();

    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());

    let mut offset = 6 + 16 * entries.len();
    for (size, data) in &entries {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        out.push(dim); // width
        out.push(dim); // height
        out.push(0); // palette colors
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // color planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += data.len();
    }
    for (_, data) in &entries {
        out.extend_from_slice(data);
    }
    out
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// Encodes one icon image as a 32-bit bottom-up DIB with an (empty) AND mask.
fn dib_entry(size: u32, rgba: &[u8]) -> Vec<u8> {
    let n = size as usize;
    let mask_row = (n + 31) / 32 * 4;
    let mask_size = mask_row * n;
    let pixel_size = n * n * 4;

    let mut out = Vec::with_capacity(40 + pixel_size + mask_size);
    push_u32(&mut out, 40); // BITMAPINFOHEADER size
    push_u32(&mut out, size); // width
    push_u32(&mut out, size * 2); // height (XOR bitmap + AND mask)
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bit count
    push_u32(&mut out, 0); // BI_RGB
    push_u32(&mut out, (pixel_size + mask_size) as u32);
    push_u32(&mut out, 0); // XPelsPerMeter
    push_u32(&mut out, 0); // YPelsPerMeter
    push_u32(&mut out, 0); // ClrUsed
    push_u32(&mut out, 0); // ClrImportant

    // XOR bitmap: bottom-up BGRA.
    for y in (0..n).rev() {
        for x in 0..n {
            let i = (y * n + x) * 4;
            out.push(rgba[i + 2]);
            out.push(rgba[i + 1]);
            out.push(rgba[i]);
            out.push(rgba[i + 3]);
        }
    }
    // AND mask: zeroed (transparency comes from the alpha channel).
    out.resize(out.len() + mask_size, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ico_header_lists_all_sizes() {
        let images = vec![
            (16u32, vec![0u8; 16 * 16 * 4]),
            (32u32, vec![0u8; 32 * 32 * 4]),
        ];
        let ico = build_ico(&images);
        assert_eq!(&ico[0..4], &[0, 0, 1, 0]);
        assert_eq!(ico[4], 2);
        assert_eq!(ico[6], 16);
        assert_eq!(ico[22], 32);
        assert!(ico.len() > 40 + 16 * 16 * 4);
    }
}
