use image::imageops::{self, FilterType};
use image::{Rgba, RgbaImage};

use crate::model::{DecodedIcon, NormalizedIcon};

/// 粗筛归一化尺寸。
pub const FAST_SIZE: usize = 64;
/// 精排归一化尺寸。
pub const PRECISE_SIZE: usize = 128;

const ALPHA_BOUNDS_THRESHOLD: u8 = 16;
const MASK_ALPHA_THRESHOLD: u8 = 127;
const INNER_RATIO: f64 = 0.88;

/// 统一真实像素归一化：裁透明 padding、等比居中缩放、保留 RGBA 内容，
/// 并派生白/黑底合成亮度图与预乘 RGBA 四通道梯度结构图。
pub fn normalize_icon(icon: &DecodedIcon, size: usize) -> Option<NormalizedIcon> {
    normalize_rgba_image(&icon.image, size)
}

pub fn normalize_rgba_image(source: &RgbaImage, size: usize) -> Option<NormalizedIcon> {
    if size == 0 || source.width() == 0 || source.height() == 0 {
        return None;
    }
    let (min_x, min_y, max_x, max_y) = visual_bounds(source)?;
    let crop_w = max_x - min_x + 1;
    let crop_h = max_y - min_y + 1;

    let cropped = imageops::crop_imm(source, min_x, min_y, crop_w, crop_h).to_image();
    let inner = ((size as f64) * INNER_RATIO).floor().max(1.0);
    let scale = inner / (crop_w.max(crop_h) as f64);
    let target_w = ((crop_w as f64 * scale).floor() as u32).max(1);
    let target_h = ((crop_h as f64 * scale).floor() as u32).max(1);

    let resized = resize_premultiplied_bicubic(&cropped, target_w, target_h);

    let mut canvas = RgbaImage::from_pixel(size as u32, size as u32, Rgba([0, 0, 0, 0]));
    let offset_x = ((size as u32).saturating_sub(target_w)) / 2;
    let offset_y = ((size as u32).saturating_sub(target_h)) / 2;
    imageops::replace(&mut canvas, &resized, offset_x as i64, offset_y as i64);

    let pixel_count = size * size;
    let mut rgba = Vec::with_capacity(pixel_count);
    let mut alpha_mask = Vec::with_capacity(pixel_count);
    for px in canvas.pixels() {
        let [r, g, b, a] = px.0;
        let packed = ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
        rgba.push(packed);
        alpha_mask.push(if a > MASK_ALPHA_THRESHOLD { 1 } else { 0 });
    }

    let light_luma = composite_luma(&rgba, 255);
    let dark_luma = composite_luma(&rgba, 0);
    let structure = structure_map(&rgba, size);

    Some(NormalizedIcon {
        rgba,
        light_luma,
        dark_luma,
        structure,
        alpha_mask,
        size,
        source_width: source.width(),
        source_height: source.height(),
    })
}

/// 在预乘空间内执行双三次缩放再反预乘，避免半透明边缘混入透明像素的黑色 RGB。
fn resize_premultiplied_bicubic(source: &RgbaImage, target_w: u32, target_h: u32) -> RgbaImage {
    if source.width() == target_w && source.height() == target_h {
        return source.clone();
    }
    let mut premult = RgbaImage::new(source.width(), source.height());
    for (dst, src) in premult.pixels_mut().zip(source.pixels()) {
        let [r, g, b, a] = src.0;
        let af = a as u16;
        dst.0 = [
            ((r as u16 * af + 127) / 255) as u8,
            ((g as u16 * af + 127) / 255) as u8,
            ((b as u16 * af + 127) / 255) as u8,
            a,
        ];
    }
    let mut resized = imageops::resize(&premult, target_w, target_h, FilterType::CatmullRom);
    for px in resized.pixels_mut() {
        let [pr, pg, pb, a] = px.0;
        if a == 0 {
            px.0 = [0, 0, 0, 0];
        } else if a < 255 {
            let af = a as u32;
            let half = af / 2;
            px.0 = [
                (((pr as u32 * 255 + half) / af).min(255)) as u8,
                (((pg as u32 * 255 + half) / af).min(255)) as u8,
                (((pb as u32 * 255 + half) / af).min(255)) as u8,
                a,
            ];
        }
    }
    resized
}

fn visual_bounds(image: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;

    for (x, y, px) in image.enumerate_pixels() {
        if px.0[3] <= ALPHA_BOUNDS_THRESHOLD {
            continue;
        }
        found = true;
        if x < min_x {
            min_x = x;
        }
        if y < min_y {
            min_y = y;
        }
        if x > max_x {
            max_x = x;
        }
        if y > max_y {
            max_y = y;
        }
    }
    if found {
        Some((min_x, min_y, max_x, max_y))
    } else {
        None
    }
}

fn composite_luma(rgba: &[u32], background: u32) -> Vec<u8> {
    let mut luma = Vec::with_capacity(rgba.len());
    for &pixel in rgba {
        let alpha = (pixel >> 24) & 0xFF;
        let inverse = 255 - alpha;
        let red = (((pixel >> 16) & 0xFF) * alpha + background * inverse + 127) / 255;
        let green = (((pixel >> 8) & 0xFF) * alpha + background * inverse + 127) / 255;
        let blue = ((pixel & 0xFF) * alpha + background * inverse + 127) / 255;
        let y = (red * 2126 + green * 7152 + blue * 722 + 5000) / 10_000;
        luma.push(y as u8);
    }
    luma
}

/// 预乘 RGBA 四通道中心差分梯度幅值，保留同亮度不同色相的内部边界。
fn structure_map(rgba: &[u32], size: usize) -> Vec<u8> {
    let n = rgba.len();
    let mut c0 = vec![0i32; n];
    let mut c1 = vec![0i32; n];
    let mut c2 = vec![0i32; n];
    let mut c3 = vec![0i32; n];
    for (idx, &pixel) in rgba.iter().enumerate() {
        let alpha = ((pixel >> 24) & 0xFF) as i32;
        c0[idx] = (((pixel >> 16) & 0xFF) as i32) * alpha / 255;
        c1[idx] = (((pixel >> 8) & 0xFF) as i32) * alpha / 255;
        c2[idx] = ((pixel & 0xFF) as i32) * alpha / 255;
        c3[idx] = alpha;
    }

    let mut result = vec![0u8; n];
    if size < 3 {
        return result;
    }
    let max_magnitude = (8.0 * 255.0 * 255.0_f64).sqrt();
    let channels = [&c0, &c1, &c2, &c3];
    for y in 1..(size - 1) {
        for x in 1..(size - 1) {
            let idx = y * size + x;
            let mut mag_sq = 0i64;
            for ch in channels {
                let h = (ch[idx + 1] - ch[idx - 1]) as i64;
                let v = (ch[idx + size] - ch[idx - size]) as i64;
                mag_sq += h * h + v * v;
            }
            let val = ((mag_sq as f64).sqrt() * 255.0 / max_magnitude) as i32;
            result[idx] = val.clamp(0, 255) as u8;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_image_returns_none() {
        let img = RgbaImage::from_pixel(32, 32, Rgba([255, 255, 255, 0]));
        assert!(normalize_rgba_image(&img, FAST_SIZE).is_none());
    }

    #[test]
    fn trims_transparent_padding_so_padded_and_tight_icons_match() {
        let mut tight = RgbaImage::from_pixel(20, 20, Rgba([0, 0, 0, 0]));
        let mut padded = RgbaImage::from_pixel(60, 60, Rgba([0, 0, 0, 0]));
        for y in 0..20 {
            for x in 0..20 {
                tight.put_pixel(x, y, Rgba([30, 140, 240, 255]));
                padded.put_pixel(x + 20, y + 20, Rgba([30, 140, 240, 255]));
            }
        }
        let n1 = normalize_rgba_image(&tight, FAST_SIZE).expect("tight");
        let n2 = normalize_rgba_image(&padded, FAST_SIZE).expect("padded");
        assert!(n1.exact_visual_equals(&n2));
    }
}
