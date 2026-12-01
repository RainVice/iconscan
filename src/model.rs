use std::path::{Path, PathBuf};

use image::RgbaImage;
use serde::{Deserialize, Serialize};

/// 支持的图片资源格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconFormat {
    Png,
    Webp,
    Jpg,
    Svg,
    VectorXml,
}

impl IconFormat {
    pub fn from_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        Self::from_file_name(name)
    }

    pub fn from_file_name(file_name: &str) -> Option<Self> {
        let dot = file_name.rfind('.')?;
        if dot == 0 || dot + 1 >= file_name.len() {
            return None;
        }
        match file_name[dot + 1..].to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "webp" => Some(Self::Webp),
            "jpg" | "jpeg" => Some(Self::Jpg),
            "svg" => Some(Self::Svg),
            "xml" => Some(Self::VectorXml),
            _ => None,
        }
    }
}

/// 解码后的图标像素数据（统一为非预乘 RGBA）。
#[derive(Debug, Clone)]
pub struct DecodedIcon {
    pub image: RgbaImage,
    pub format: IconFormat,
}

/// 稳定的定长二进制感知哈希表示，支持按位异或与 popcount 快速比对。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryHash {
    words: Vec<u64>,
    bit_resolution: usize,
}

impl BinaryHash {
    pub fn from_bits(bits: &[bool]) -> Self {
        let bit_resolution = bits.len();
        assert!(bit_resolution > 0, "bit_resolution must be positive");
        let word_count = bit_resolution.div_ceil(64);
        let mut words = vec![0u64; word_count];
        for (idx, &bit) in bits.iter().enumerate() {
            if bit {
                words[idx / 64] |= 1u64 << (idx % 64);
            }
        }
        Self {
            words,
            bit_resolution,
        }
    }

    pub fn from_words(words: Vec<u64>, bit_resolution: usize) -> Option<Self> {
        if bit_resolution == 0 {
            return None;
        }
        let expected = bit_resolution.div_ceil(64);
        if words.len() != expected {
            return None;
        }
        Some(Self {
            words,
            bit_resolution,
        })
    }

    pub fn words(&self) -> &[u64] {
        &self.words
    }

    pub fn bit_resolution(&self) -> usize {
        self.bit_resolution
    }

    pub fn similarity(&self, other: &Self) -> f64 {
        assert_eq!(
            self.bit_resolution, other.bit_resolution,
            "hash bit resolutions must match"
        );
        let mut distance = 0u32;
        for (a, b) in self.words.iter().zip(other.words.iter()) {
            distance += (a ^ b).count_ones();
        }
        (1.0 - distance as f64 / self.bit_resolution as f64).clamp(0.0, 1.0)
    }
}

/// 64px 粗筛特征（浅/深背景 pHash + 内部结构 pHash/dHash）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastFeatures {
    pub light_perceptual_hash: BinaryHash,
    pub dark_perceptual_hash: BinaryHash,
    pub structure_perceptual_hash: BinaryHash,
    pub structure_difference_hash: BinaryHash,
    pub width: u32,
    pub height: u32,
}

/// 归一化后的图标表示（64px 用于粗筛提取，128px 用于精排比较）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedIcon {
    /// 打包的非预乘 ARGB 像素：`(a << 24) | (r << 16) | (g << 8) | b`。
    pub rgba: Vec<u32>,
    pub light_luma: Vec<u8>,
    pub dark_luma: Vec<u8>,
    pub structure: Vec<u8>,
    pub alpha_mask: Vec<u8>,
    pub size: usize,
    pub source_width: u32,
    pub source_height: u32,
}

impl NormalizedIcon {
    /// 只有规范化后的 RGBA 像素完全一致时才允许得到 1.0（100%）。
    pub fn exact_visual_equals(&self, other: &Self) -> bool {
        self.size == other.size && self.rgba == other.rgba
    }
}

/// 五项相似度过滤阈值（默认全为 0.75；0 表示关闭该项过滤，所有非零项按 AND 生效）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MatchCriteria {
    pub fast_hash: f64,
    pub visual: f64,
    pub gradient: f64,
    pub edge: f64,
    pub structural: f64,
}

impl Default for MatchCriteria {
    fn default() -> Self {
        Self {
            fast_hash: Self::DEFAULT_THRESHOLD,
            visual: Self::DEFAULT_THRESHOLD,
            gradient: Self::DEFAULT_THRESHOLD,
            edge: Self::DEFAULT_THRESHOLD,
            structural: Self::DEFAULT_THRESHOLD,
        }
    }
}

impl MatchCriteria {
    pub const DEFAULT_THRESHOLD: f64 = 0.75;

    pub fn validate(&self) -> Result<(), String> {
        for (name, value) in [
            ("fast_hash", self.fast_hash),
            ("visual", self.visual),
            ("gradient", self.gradient),
            ("edge", self.edge),
            ("structural", self.structural),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(format!("阈值 {name} 必须在 0.0..=1.0 范围内，当前为 {value}"));
            }
        }
        Ok(())
    }

    #[inline]
    pub fn accepts_metric(threshold: f64, score: f64) -> bool {
        threshold <= 0.0 || score >= threshold
    }

    pub fn fast_prefilter_threshold(&self) -> f64 {
        self.fast_hash
    }
}

/// 搜索根目录来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootOrigin {
    Module,
    Custom,
}

/// 去重规范化后的搜索根目录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRoot {
    pub directory: PathBuf,
    pub origin: RootOrigin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub module_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_set: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_kind: Option<String>,
    pub recursive: bool,
    #[serde(skip)]
    pub skip_prefixes: Vec<String>,
}

/// 五项分值明细。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MatchScores {
    pub fast_hash: f64,
    pub visual: f64,
    pub gradient: f64,
    pub edge: f64,
    pub structural: f64,
}

/// 单条相似匹配结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchItem {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    pub format: IconFormat,
    pub similarity: f64,
    pub scores: MatchScores,
}

/// 四舍五入到 4 位小数，与现有插件 MCP 输出精度一致。
pub fn round_score(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_format_recognizes_supported_extensions() {
        assert_eq!(IconFormat::from_file_name("ic_home.PNG"), Some(IconFormat::Png));
        assert_eq!(IconFormat::from_file_name("banner.webp"), Some(IconFormat::Webp));
        assert_eq!(IconFormat::from_file_name("photo.jpeg"), Some(IconFormat::Jpg));
        assert_eq!(IconFormat::from_file_name("logo.svg"), Some(IconFormat::Svg));
        assert_eq!(IconFormat::from_file_name("ic_back.xml"), Some(IconFormat::VectorXml));
        assert_eq!(IconFormat::from_file_name(".png"), None);
        assert_eq!(IconFormat::from_file_name("readme.md"), None);
    }

    #[test]
    fn binary_hash_hamming_similarity_is_accurate() {
        let a = BinaryHash::from_bits(&[true, false, true, false, true, true, false, false]);
        let b = BinaryHash::from_bits(&[true, false, true, false, false, false, false, false]);
        assert!((a.similarity(&a) - 1.0).abs() < 1e-9);
        assert!((a.similarity(&b) - 0.75).abs() < 1e-9);
    }

    #[test]
    fn match_criteria_zero_disables_filter() {
        assert!(MatchCriteria::accepts_metric(0.0, 0.01));
        assert!(MatchCriteria::accepts_metric(0.75, 0.75));
        assert!(!MatchCriteria::accepts_metric(0.75, 0.749));
    }
}
