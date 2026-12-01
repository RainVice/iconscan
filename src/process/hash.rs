use std::f64::consts::PI;
use std::sync::OnceLock;

use image::imageops::{self, FilterType};
use image::{Rgb, RgbImage};

use crate::model::{BinaryHash, FastFeatures, NormalizedIcon};

const HASH_BITS: usize = 128;
const VISUAL_WEIGHT: f64 = 0.35;
const STRUCTURE_WEIGHT: f64 = 0.65;
const STRUCTURE_PHASH_WEIGHT: f64 = 0.60;
const STRUCTURE_DHASH_WEIGHT: f64 = 0.40;

/// 粗筛感知哈希提取器：与 Kotlin 版 FastFeatureExtractor + BufferedImageHashAlgorithms 算法对齐。
#[derive(Debug, Default, Clone, Copy)]
pub struct FastFeatureExtractor;

impl FastFeatureExtractor {
    pub fn extract(&self, icon: &NormalizedIcon) -> FastFeatures {
        let structure_img = gray_image(&icon.structure, icon.size as u32);
        let light_img = composite_rgb_image(&icon.rgba, icon.size as u32, 255);
        let dark_img = composite_rgb_image(&icon.rgba, icon.size as u32, 0);

        FastFeatures {
            light_perceptual_hash: phash_plan().hash(&light_img),
            dark_perceptual_hash: phash_plan().hash(&dark_img),
            structure_perceptual_hash: phash_plan().hash(&structure_img),
            structure_difference_hash: dhash_plan().hash(&structure_img),
            width: icon.source_width,
            height: icon.source_height,
        }
    }

    pub fn fast_score(&self, a: &FastFeatures, b: &FastFeatures) -> f64 {
        let visual = a
            .light_perceptual_hash
            .similarity(&b.light_perceptual_hash)
            .min(a.dark_perceptual_hash.similarity(&b.dark_perceptual_hash));
        let structure = a
            .structure_perceptual_hash
            .similarity(&b.structure_perceptual_hash)
            * STRUCTURE_PHASH_WEIGHT
            + a.structure_difference_hash
                .similarity(&b.structure_difference_hash)
                * STRUCTURE_DHASH_WEIGHT;
        (visual * VISUAL_WEIGHT + structure * STRUCTURE_WEIGHT).clamp(0.0, 1.0)
    }
}

struct PerceptiveHashPlan {
    width: usize,
    height: usize,
    /// cos_rows[k * width + n] = cos(pi / width * (n + 0.5) * k)
    cos_x: Vec<f64>,
    /// cos_cols[k * height + n] = cos(pi / height * (n + 0.5) * k)
    cos_y: Vec<f64>,
}

impl PerceptiveHashPlan {
    fn new(bit_resolution: usize) -> Self {
        let dimension = ((bit_resolution as f64).sqrt().round() as usize) * 4;
        let normal_bound = (dimension / 4) * (dimension / 4);
        let higher_bound = (dimension / 4) * (dimension / 4 + 1);
        let width = if higher_bound < bit_resolution {
            dimension + 1
        } else {
            dimension
        };
        let height = if higher_bound < bit_resolution {
            dimension + 1
        } else if normal_bound < bit_resolution
            || normal_bound.saturating_sub(bit_resolution)
                > higher_bound.saturating_sub(bit_resolution)
        {
            dimension + 4
        } else {
            dimension
        };

        let cos_x = build_dct_table(width);
        let cos_y = build_dct_table(height);
        Self {
            width,
            height,
            cos_x,
            cos_y,
        }
    }

    fn hash(&self, image: &RgbImage) -> BinaryHash {
        let luma = scaled_luma(image, self.width as u32, self.height as u32);
        let sub_w = self.width / 4;
        let sub_h = self.height / 4;

        // 可分离二维 Type-II DCT：先沿 Y 方向做 1D DCT（只算 0..=sub_h），再沿 X 方向做 1D DCT（只算 1..=sub_w）。
        // 对每个 x 列先计算 ky in 1..=sub_h 的一维变换，跳过用不到的高频行以加速。
        let mut temp = vec![0.0f64; self.width * (sub_h + 1)];
        for x in 0..self.width {
            for ky in 1..=sub_h {
                let cos_row = &self.cos_y[ky * self.height..(ky + 1) * self.height];
                let mut sum = 0.0;
                for y in 0..self.height {
                    sum += (luma[y * self.width + x] as f64 / 255.0) * cos_row[y];
                }
                temp[ky * self.width + x] = sum;
            }
        }

        let mut freqs = Vec::with_capacity(sub_w * sub_h);
        let mut sum_all = 0.0;
        for kx in 1..=sub_w {
            let cos_row = &self.cos_x[kx * self.width..(kx + 1) * self.width];
            for ky in 1..=sub_h {
                let row = &temp[ky * self.width..(ky + 1) * self.width];
                let mut val = 0.0;
                for x in 0..self.width {
                    val += row[x] * cos_row[x];
                }
                freqs.push(val);
                sum_all += val;
            }
        }

        let avg = sum_all / (freqs.len() as f64);
        let bits: Vec<bool> = freqs.into_iter().map(|v| v >= avg).collect();
        BinaryHash::from_bits(&bits)
    }
}

struct DifferenceHashPlan {
    width: usize,
    height: usize,
}

impl DifferenceHashPlan {
    fn new(bit_resolution: usize) -> Self {
        let dimension = ((bit_resolution + 1) as f64).sqrt().round() as usize;
        let normal_bound = (dimension - 1) * dimension;
        let higher_bound = (dimension - 1) * (dimension + 1);
        let width = if higher_bound < bit_resolution {
            dimension + 1
        } else {
            dimension
        };
        let height = if higher_bound < bit_resolution {
            dimension + 1
        } else if normal_bound < bit_resolution
            || normal_bound.saturating_sub(bit_resolution)
                > higher_bound.saturating_sub(bit_resolution)
        {
            dimension + 1
        } else {
            dimension
        };
        Self { width, height }
    }

    fn hash(&self, image: &RgbImage) -> BinaryHash {
        let luma = scaled_luma(image, self.width as u32, self.height as u32);
        let total = (self.width - 1) * self.height + self.width * (self.height - 1);
        let mut bits = Vec::with_capacity(total);

        // 严格对齐 BufferedImageDifferenceHash 的双向比较方向。
        for x in 1..self.width {
            for y in 0..self.height {
                let cur = luma[y * self.width + x];
                let prev = luma[y * self.width + x - 1];
                bits.push(cur < prev);
            }
        }
        for x in 0..self.width {
            for y in 1..self.height {
                let cur = luma[y * self.width + x];
                let prev = luma[(y - 1) * self.width + x];
                bits.push(cur >= prev);
            }
        }
        BinaryHash::from_bits(&bits)
    }
}

fn build_dct_table(n: usize) -> Vec<f64> {
    let mut table = vec![0.0f64; n * n];
    let scale = PI / n as f64;
    for k in 0..n {
        for i in 0..n {
            table[k * n + i] = (scale * (i as f64 + 0.5) * k as f64).cos();
        }
    }
    table
}

fn phash_plan() -> &'static PerceptiveHashPlan {
    static PLAN: OnceLock<PerceptiveHashPlan> = OnceLock::new();
    PLAN.get_or_init(|| PerceptiveHashPlan::new(HASH_BITS))
}

fn dhash_plan() -> &'static DifferenceHashPlan {
    static PLAN: OnceLock<DifferenceHashPlan> = OnceLock::new();
    PLAN.get_or_init(|| DifferenceHashPlan::new(HASH_BITS))
}

fn scaled_luma(source: &RgbImage, width: u32, height: u32) -> Vec<i32> {
    let scaled = imageops::resize(source, width, height, FilterType::CatmullRom);
    scaled
        .pixels()
        .map(|px| {
            let [r, g, b] = px.0;
            (r as i32 * 299 + g as i32 * 587 + b as i32 * 114 + 500) / 1000
        })
        .collect()
}

fn gray_image(values: &[u8], size: u32) -> RgbImage {
    let mut img = RgbImage::new(size, size);
    for (dst, &val) in img.pixels_mut().zip(values.iter()) {
        *dst = Rgb([val, val, val]);
    }
    img
}

fn composite_rgb_image(rgba: &[u32], size: u32, background: u32) -> RgbImage {
    let mut img = RgbImage::new(size, size);
    for (dst, &pixel) in img.pixels_mut().zip(rgba.iter()) {
        let alpha = (pixel >> 24) & 0xFF;
        let inverse = 255 - alpha;
        let red = (((pixel >> 16) & 0xFF) * alpha + background * inverse + 127) / 255;
        let green = (((pixel >> 8) & 0xFF) * alpha + background * inverse + 127) / 255;
        let blue = ((pixel & 0xFF) * alpha + background * inverse + 127) / 255;
        *dst = Rgb([red as u8, green as u8, blue as u8]);
    }
    img
}

#[cfg(test)]
mod tests {
    use image::{Rgba, RgbaImage};

    use super::*;
    use crate::process::normalizer::{FAST_SIZE, normalize_rgba_image};

    fn circle_with_inner(inner_horizontal: bool) -> RgbaImage {
        let mut img = RgbaImage::from_pixel(64, 64, Rgba([0, 0, 0, 0]));
        for y in 0..64i32 {
            for x in 0..64i32 {
                let dx = x - 32;
                let dy = y - 32;
                if dx * dx + dy * dy <= 26 * 26 {
                    img.put_pixel(x as u32, y as u32, Rgba([40, 120, 230, 255]));
                }
            }
        }
        if inner_horizontal {
            for y in 29..35 {
                for x in 18..46 {
                    img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
                }
            }
        } else {
            for y in 18..46 {
                for x in 29..35 {
                    img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
                }
            }
        }
        img
    }

    #[test]
    fn identical_icons_score_one_and_different_inner_glyphs_score_lower() {
        let extractor = FastFeatureExtractor;
        let a = normalize_rgba_image(&circle_with_inner(true), FAST_SIZE).unwrap();
        let b = normalize_rgba_image(&circle_with_inner(false), FAST_SIZE).unwrap();
        let fa = extractor.extract(&a);
        let fb = extractor.extract(&b);

        assert!((extractor.fast_score(&fa, &fa) - 1.0).abs() < 1e-9);
        assert!(
            extractor.fast_score(&fa, &fb) < 0.90,
            "different inner symbols inside identical circles must be separated"
        );
    }
}
