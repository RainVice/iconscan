use std::cell::RefCell;

const SCALE_WEIGHTS: [f64; 5] = [0.0448, 0.2856, 0.3001, 0.2363, 0.1333];
const WINDOW_SIZE: usize = 8;
const MIN_DOWNSAMPLE_SIZE: usize = 16;
const MAX_I32_INTEGRAL_SIZE: usize = 180;
const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0);
const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0);
const EPSILON: f64 = 1e-9;

thread_local! {
    static PRODUCT_WORKSPACE: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
}

/// 预计算后的多尺度 SSIM 金字塔及各层积分图（128px 下最大累积平方和 ~1.06e9 < i32::MAX，使用 i32 减半内存与带宽）。
#[derive(Debug, Clone)]
pub struct PreparedSsimImage {
    size: usize,
    scales: Vec<PreparedScale>,
}

#[derive(Debug, Clone)]
struct PreparedScale {
    pixels: Vec<u8>,
    size: usize,
    stride: usize,
    sum: Vec<i32>,
    square: Vec<i32>,
    positions: Vec<usize>,
    window: usize,
}

/// 纯 Rust 五尺度积分图 MS-SSIM，与 Kotlin 版 MultiScaleStructuralSimilarity 算法严格对齐。
pub fn prepare_ssim(pixels: &[u8], size: usize) -> PreparedSsimImage {
    assert_eq!(pixels.len(), size * size);
    assert!(
        size <= MAX_I32_INTEGRAL_SIZE,
        "prepare_ssim requires size <= {MAX_I32_INTEGRAL_SIZE} for i32 integral tables"
    );
    let mut scales = Vec::with_capacity(SCALE_WEIGHTS.len());
    let mut current_pixels = pixels.to_vec();
    let mut current_size = size;

    for scale_idx in 0..SCALE_WEIGHTS.len() {
        let next = if scale_idx + 1 == SCALE_WEIGHTS.len() || current_size < MIN_DOWNSAMPLE_SIZE {
            None
        } else {
            Some((downsample(&current_pixels, current_size), current_size / 2))
        };
        scales.push(prepare_scale(current_pixels, current_size));
        match next {
            Some((downsampled, next_size)) => {
                current_pixels = downsampled;
                current_size = next_size;
            }
            None => break,
        }
    }

    PreparedSsimImage { size, scales }
}

pub fn compare_ssim(first: &PreparedSsimImage, second: &PreparedSsimImage) -> f64 {
    assert_eq!(first.size, second.size);
    assert_eq!(first.scales.len(), second.scales.len());
    if first.scales[0].pixels == second.scales[0].pixels {
        return 1.0;
    }

    let mut weighted_log = 0.0;
    let mut used_weight = 0.0;
    for (scale_idx, (s1, s2)) in first.scales.iter().zip(second.scales.iter()).enumerate() {
        let score = mean_local_ssim(s1, s2).clamp(EPSILON, 1.0);
        let weight = SCALE_WEIGHTS[scale_idx];
        weighted_log += weight * score.ln();
        used_weight += weight;
    }
    (weighted_log / used_weight).exp().clamp(0.0, 1.0)
}

fn prepare_scale(pixels: Vec<u8>, size: usize) -> PreparedScale {
    let stride = size + 1;
    let mut sum = vec![0i32; stride * stride];
    let mut square = vec![0i32; stride * stride];

    for y in 1..=size {
        let mut row_sum = 0i32;
        let mut row_sq = 0i32;
        let src_row = (y - 1) * size;
        let dst_row = y * stride;
        let above_row = (y - 1) * stride;
        for x in 1..=size {
            let value = pixels[src_row + (x - 1)] as i32;
            row_sum += value;
            row_sq += value * value;
            sum[dst_row + x] = sum[above_row + x] + row_sum;
            square[dst_row + x] = square[above_row + x] + row_sq;
        }
    }

    let window = WINDOW_SIZE.min(size);
    let step = (window / 2).max(1);
    PreparedScale {
        pixels,
        size,
        stride,
        sum,
        square,
        positions: window_positions(size, window, step),
        window,
    }
}

fn mean_local_ssim(first: &PreparedScale, second: &PreparedScale) -> f64 {
    let size = first.size;
    let stride = first.stride;
    let required = stride * stride;

    PRODUCT_WORKSPACE.with(|cell| {
        let mut product = cell.borrow_mut();
        if product.len() < required {
            product.resize(required, 0);
        } else {
            // 第一行和第一列清零即可，其余元素会被下方循环完整覆写。
            product[..stride].fill(0);
            for y in 1..=size {
                product[y * stride] = 0;
            }
        }

        for y in 1..=size {
            let mut row_product = 0i32;
            let src_row = (y - 1) * size;
            let dst_row = y * stride;
            let above_row = (y - 1) * stride;
            for x in 1..=size {
                let src_idx = src_row + (x - 1);
                let a = first.pixels[src_idx] as i32;
                let b = second.pixels[src_idx] as i32;
                row_product += a * b;
                product[dst_row + x] = product[above_row + x] + row_product;
            }
        }

        let inv_count = 1.0 / (first.window * first.window) as f64;
        let mut total = 0.0;
        let mut windows = 0usize;
        for &y in &first.positions {
            for &x in &first.positions {
                let mean_a = region(&first.sum, stride, x, y, first.window) * inv_count;
                let mean_b = region(&second.sum, stride, x, y, first.window) * inv_count;
                let var_a =
                    (region(&first.square, stride, x, y, first.window) * inv_count - mean_a * mean_a)
                        .max(0.0);
                let var_b = (region(&second.square, stride, x, y, first.window) * inv_count
                    - mean_b * mean_b)
                    .max(0.0);
                let cov = region(&product, stride, x, y, first.window) * inv_count - mean_a * mean_b;
                let lum = (2.0 * mean_a * mean_b + C1) / (mean_a * mean_a + mean_b * mean_b + C1);
                let str_term = (2.0 * cov + C2) / (var_a + var_b + C2);
                total += (lum * str_term).clamp(0.0, 1.0);
                windows += 1;
            }
        }
        if windows == 0 {
            0.0
        } else {
            total / windows as f64
        }
    })
}

#[inline]
fn region(integral: &[i32], stride: usize, x: usize, y: usize, window: usize) -> f64 {
    let lt = y * stride + x;
    let rt = lt + window;
    let lb = (y + window) * stride + x;
    let rb = lb + window;
    (integral[rb] - integral[rt] - integral[lb] + integral[lt]) as f64
}

fn window_positions(size: usize, window: usize, step: usize) -> Vec<usize> {
    let mut result = Vec::new();
    let mut pos = 0usize;
    while pos + window < size {
        result.push(pos);
        pos += step;
    }
    let last = size - window;
    if result.last().copied() != Some(last) {
        result.push(last);
    }
    result
}

fn downsample(source: &[u8], size: usize) -> Vec<u8> {
    let target_size = size / 2;
    let mut target = vec![0u8; target_size * target_size];
    for y in 0..target_size {
        for x in 0..target_size {
            let s = y * 2 * size + x * 2;
            let avg = (source[s] as u32
                + source[s + 1] as u32
                + source[s + size] as u32
                + source[s + size + 1] as u32
                + 2)
                / 4;
            target[y * target_size + x] = avg as u8;
        }
    }
    target
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_and_inverted_images_behave_as_expected() {
        let size = 64;
        let a: Vec<u8> = (0..(size * size)).map(|i| ((i * 7) % 256) as u8).collect();
        let b: Vec<u8> = a.iter().map(|&v| 255 - v).collect();
        let pa = prepare_ssim(&a, size);
        let pb = prepare_ssim(&b, size);
        assert!((compare_ssim(&pa, &pa) - 1.0).abs() < 1e-9);
        assert!(compare_ssim(&pa, &pb) < 0.2);
    }
}
