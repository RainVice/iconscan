pub mod svg;
pub mod vector_xml;

use std::path::Path;

use crate::model::{DecodedIcon, IconFormat};

/// 统一图片解码器：支持 PNG / WebP / JPG / SVG / Android VectorDrawable XML。
/// 位图按文件内容魔数自动识别真实格式（兼容扩展名与真实编码不一致的文件，如 PNG 内容保存为 .webp）。
/// 单张图片损坏或不支持时返回 None，不中断整次搜索。
#[derive(Debug, Default, Clone, Copy)]
pub struct IconDecoder {
    pub max_dim: u32,
}

impl IconDecoder {
    pub const DEFAULT_MAX_DIM: u32 = svg::DEFAULT_MAX_DIM;

    pub fn new() -> Self {
        Self {
            max_dim: Self::DEFAULT_MAX_DIM,
        }
    }

    pub fn decode(&self, path: &Path) -> Option<DecodedIcon> {
        let format = IconFormat::from_path(path)?;
        let image = match format {
            IconFormat::Png | IconFormat::Webp | IconFormat::Jpg => {
                image::ImageReader::open(path)
                    .ok()?
                    .with_guessed_format()
                    .ok()?
                    .decode()
                    .ok()?
                    .to_rgba8()
            }
            IconFormat::Svg => svg::render_svg_file(path, self.max_dim)?,
            IconFormat::VectorXml => vector_xml::render_vector_xml_file(path, self.max_dim)?,
        };
        if image.width() == 0 || image.height() == 0 {
            return None;
        }
        Some(DecodedIcon { image, format })
    }
}

#[cfg(test)]
mod tests {
    use image::{ImageFormat, Rgba, RgbaImage};

    use super::*;
    use crate::test_util::TempDir;

    #[test]
    fn decodes_raster_when_extension_differs_from_actual_magic_bytes() {
        let tmp = TempDir::new().unwrap();
        let misnamed = tmp.path().join("actually_png.webp");
        let img = RgbaImage::from_pixel(16, 16, Rgba([10, 200, 100, 255]));
        img.save_with_format(&misnamed, ImageFormat::Png).unwrap();

        let decoded = IconDecoder::new()
            .decode(&misnamed)
            .expect("should sniff PNG bytes despite .webp extension");
        assert_eq!(decoded.image.width(), 16);
        assert_eq!(decoded.image.height(), 16);
        assert_eq!(decoded.format, IconFormat::Webp);
    }
}
