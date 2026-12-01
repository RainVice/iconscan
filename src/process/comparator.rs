use std::sync::OnceLock;

use crate::model::{MatchCriteria, NormalizedIcon};
use crate::process::ssim::{PreparedSsimImage, compare_ssim, prepare_ssim};

const VISUAL_STRUCTURE_WEIGHT: f64 = 0.65;
const GRADIENT_STRUCTURE_WEIGHT: f64 = 0.35;
const FINAL_VISUAL_WEIGHT: f64 = 0.42;
const FINAL_GRADIENT_WEIGHT: f64 = 0.28;
const FINAL_EDGE_WEIGHT: f64 = 0.15;
const FINAL_HASH_WEIGHT: f64 = 0.10;
const FINAL_ALPHA_WEIGHT: f64 = 0.05;
const MAX_NON_EXACT_SCORE: f64 = 0.999;

const EDGE_THRESHOLD: u8 = 24;
const TRANSLATION_TOLERANCE: i32 = 2;
const CHAMFER_UNIT: f64 = 3.0;
const NORMALIZE_DISTANCE: f64 = 10.0;
const INF: i32 = 1_000_000;

/// 精排阶段五项分值与最终综合分。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreciseScores {
    pub visual_score: f64,
    pub gradient_score: f64,
    pub structural_score: f64,
    pub edge_score: f64,
    pub alpha_score: f64,
    pub final_score: f64,
}

#[derive(Debug, Clone)]
struct EdgeFeatures {
    pixels: Vec<(usize, usize)>,
    distance: Vec<i32>,
}

/// 精排预计算上下文：参考图预热全部结构/边缘特征，候选图按需惰性计算以支持阈值短路。
#[derive(Debug)]
pub struct PreparedIcon {
    icon: NormalizedIcon,
    light: PreparedSsimImage,
    dark: PreparedSsimImage,
    alpha_pixel_count: usize,
    structure: OnceLock<PreparedSsimImage>,
    edge: OnceLock<EdgeFeatures>,
}

impl PreparedIcon {
    pub fn prepare_reference(icon: NormalizedIcon) -> Self {
        let prepared = Self::prepare_candidate(icon);
        let _ = prepared.structure();
        let _ = prepared.edge();
        prepared
    }

    pub fn prepare_candidate(icon: NormalizedIcon) -> Self {
        let light = prepare_ssim(&icon.light_luma, icon.size);
        let dark = prepare_ssim(&icon.dark_luma, icon.size);
        let alpha_pixel_count = icon.alpha_mask.iter().filter(|&&v| v != 0).count();
        Self {
            icon,
            light,
            dark,
            alpha_pixel_count,
            structure: OnceLock::new(),
            edge: OnceLock::new(),
        }
    }

    fn structure(&self) -> &PreparedSsimImage {
        self.structure
            .get_or_init(|| prepare_ssim(&self.icon.structure, self.icon.size))
    }

    fn edge(&self) -> &EdgeFeatures {
        self.edge.get_or_init(|| {
            let pixels = edge_pixels(&self.icon.structure, self.icon.size);
            let distance = if pixels.is_empty() {
                Vec::new()
            } else {
                distance_transform(&pixels, self.icon.size)
            };
            EdgeFeatures { pixels, distance }
        })
    }
}

/// 128px 精排比较器（按计算成本由低到高执行阈值短路）。
pub fn compare_if_accepted(
    reference: &PreparedIcon,
    candidate: &PreparedIcon,
    fast_score: f64,
    criteria: Option<&MatchCriteria>,
) -> Option<PreciseScores> {
    assert_eq!(reference.icon.size, candidate.icon.size);

    if let Some(c) = criteria
        && !MatchCriteria::accepts_metric(c.fast_hash, fast_score)
    {
        return None;
    }

    let light_score = compare_ssim(&reference.light, &candidate.light);
    let dark_score = compare_ssim(&reference.dark, &candidate.dark);
    let visual_score = (light_score + dark_score) / 2.0;
    if let Some(c) = criteria
        && !MatchCriteria::accepts_metric(c.visual, visual_score)
    {
        return None;
    }

    let gradient_score = compare_ssim(reference.structure(), candidate.structure());
    if let Some(c) = criteria
        && !MatchCriteria::accepts_metric(c.gradient, gradient_score)
    {
        return None;
    }

    let structural_score =
        visual_score * VISUAL_STRUCTURE_WEIGHT + gradient_score * GRADIENT_STRUCTURE_WEIGHT;
    if let Some(c) = criteria
        && !MatchCriteria::accepts_metric(c.structural, structural_score)
    {
        return None;
    }

    let edge_score = edge_similarity(reference.edge(), candidate.edge(), reference.icon.size);
    if let Some(c) = criteria
        && !MatchCriteria::accepts_metric(c.edge, edge_score)
    {
        return None;
    }

    let alpha_score = dice(reference, candidate);
    let exact = reference.icon.exact_visual_equals(&candidate.icon);
    let raw_final = visual_score * FINAL_VISUAL_WEIGHT
        + gradient_score * FINAL_GRADIENT_WEIGHT
        + edge_score * FINAL_EDGE_WEIGHT
        + fast_score * FINAL_HASH_WEIGHT
        + alpha_score * FINAL_ALPHA_WEIGHT;
    let final_score = if exact {
        1.0
    } else {
        raw_final.clamp(0.0, MAX_NON_EXACT_SCORE)
    };

    Some(PreciseScores {
        visual_score,
        gradient_score,
        structural_score,
        edge_score,
        alpha_score,
        final_score,
    })
}

fn dice(reference: &PreparedIcon, candidate: &PreparedIcon) -> f64 {
    let mut intersection = 0usize;
    for (&a, &b) in reference
        .icon
        .alpha_mask
        .iter()
        .zip(candidate.icon.alpha_mask.iter())
    {
        if a != 0 && b != 0 {
            intersection += 1;
        }
    }
    let total = reference.alpha_pixel_count + candidate.alpha_pixel_count;
    if total == 0 {
        1.0
    } else {
        2.0 * intersection as f64 / total as f64
    }
}

fn edge_pixels(structure: &[u8], size: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if size < 3 {
        return out;
    }
    for y in 1..(size - 1) {
        for x in 1..(size - 1) {
            if structure[y * size + x] >= EDGE_THRESHOLD {
                out.push((x, y));
            }
        }
    }
    out
}

fn edge_similarity(first: &EdgeFeatures, second: &EdgeFeatures, size: usize) -> f64 {
    if first.pixels.is_empty() || second.pixels.is_empty() {
        return if first.pixels.is_empty() && second.pixels.is_empty() {
            1.0
        } else {
            0.0
        };
    }
    (one_way(&first.distance, &second.pixels, size)
        + one_way(&second.distance, &first.pixels, size))
        / 2.0
}

fn one_way(base_distance: &[i32], query_edges: &[(usize, usize)], size: usize) -> f64 {
    let mut sum = 0i64;
    for &(x, y) in query_edges {
        sum += base_distance[y * size + x] as i64;
    }
    let mean_pixels = sum as f64 / query_edges.len() as f64 / CHAMFER_UNIT;
    (1.0 - mean_pixels / NORMALIZE_DISTANCE).clamp(0.0, 1.0)
}

/// 两遍 3/4 Chamfer Distance Transform，边缘周围 ±2px 设为零距离容差。
fn distance_transform(edges: &[(usize, usize)], size: usize) -> Vec<i32> {
    let mut distance = vec![INF; size * size];
    let size_i = size as i32;
    for &(x, y) in edges {
        let xi = x as i32;
        let yi = y as i32;
        for dy in -TRANSLATION_TOLERANCE..=TRANSLATION_TOLERANCE {
            let ny = yi + dy;
            if !(0..size_i).contains(&ny) {
                continue;
            }
            for dx in -TRANSLATION_TOLERANCE..=TRANSLATION_TOLERANCE {
                let nx = xi + dx;
                if (0..size_i).contains(&nx) {
                    distance[ny as usize * size + nx as usize] = 0;
                }
            }
        }
    }

    for y in 0..size {
        for x in 0..size {
            let idx = y * size + x;
            let mut best = distance[idx];
            if x > 0 {
                best = best.min(distance[idx - 1] + 3);
            }
            if y > 0 {
                best = best.min(distance[idx - size] + 3);
                if x > 0 {
                    best = best.min(distance[idx - size - 1] + 4);
                }
                if x + 1 < size {
                    best = best.min(distance[idx - size + 1] + 4);
                }
            }
            distance[idx] = best;
        }
    }

    for y in (0..size).rev() {
        for x in (0..size).rev() {
            let idx = y * size + x;
            let mut best = distance[idx];
            if x + 1 < size {
                best = best.min(distance[idx + 1] + 3);
            }
            if y + 1 < size {
                best = best.min(distance[idx + size] + 3);
                if x + 1 < size {
                    best = best.min(distance[idx + size + 1] + 4);
                }
                if x > 0 {
                    best = best.min(distance[idx + size - 1] + 4);
                }
            }
            distance[idx] = best;
        }
    }

    distance
}

#[cfg(test)]
mod tests {
    use image::{Rgba, RgbaImage};

    use super::*;
    use crate::process::normalizer::{PRECISE_SIZE, normalize_rgba_image};

    fn make_badge(plus: bool) -> RgbaImage {
        let mut img = RgbaImage::from_pixel(64, 64, Rgba([0, 0, 0, 0]));
        for y in 0..64i32 {
            for x in 0..64i32 {
                let dx = x - 32;
                let dy = y - 32;
                if dx * dx + dy * dy <= 28 * 28 {
                    img.put_pixel(x as u32, y as u32, Rgba([220, 60, 60, 255]));
                }
            }
        }
        // 横条
        for y in 29..35 {
            for x in 18..46 {
                img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        if plus {
            for y in 18..46 {
                for x in 29..35 {
                    img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
                }
            }
        }
        img
    }

    #[test]
    fn exact_match_is_one_and_short_circuit_filters_low_scores() {
        let plus = normalize_rgba_image(&make_badge(true), PRECISE_SIZE).unwrap();
        let minus = normalize_rgba_image(&make_badge(false), PRECISE_SIZE).unwrap();

        let pref = PreparedIcon::prepare_reference(plus.clone());
        let pcand_same = PreparedIcon::prepare_candidate(plus);
        let pcand_diff = PreparedIcon::prepare_candidate(minus);

        let same = compare_if_accepted(&pref, &pcand_same, 1.0, None).unwrap();
        assert!((same.final_score - 1.0).abs() < 1e-9);

        let diff = compare_if_accepted(&pref, &pcand_diff, 0.85, None).unwrap();
        assert!(diff.final_score < 0.999);
        assert!(diff.gradient_score < 0.95);

        let strict = MatchCriteria {
            fast_hash: 0.75,
            visual: 0.99,
            gradient: 0.99,
            edge: 0.99,
            structural: 0.99,
        };
        assert!(compare_if_accepted(&pref, &pcand_diff, 0.85, Some(&strict)).is_none());
    }
}
