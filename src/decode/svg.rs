use std::path::Path;
use std::sync::OnceLock;

use image::RgbaImage;
use regex::Regex;

/// 默认矢量光栅化最大边长，与插件 IconDecoder.DEFAULT_MAX_DIM 对齐。
pub const DEFAULT_MAX_DIM: u32 = 192;

const REJECT_PATTERNS: &[&str] = &[
    "<script",
    "<!doctype",
    "<!entity",
    "<foreignobject",
    "javascript:",
    "data:text",
];

fn external_attribute_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?is-u)\b(?:href|xlink:href|src)\s*=\s*['"]?\s*(?:https?:|ftp:|file:|jar:|//)"#,
        )
        .expect("valid external attribute regex")
    })
}

fn external_css_url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is-u)url\s*\(\s*['"]?\s*(?:https?:|ftp:|file:|jar:|//)"#)
            .expect("valid external css url regex")
    })
}

fn external_css_import_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is-u)@import\s+(?:url\s*\()?\s*['"]?\s*(?:https?:|ftp:|file:|jar:|//)"#)
            .expect("valid external css import regex")
    })
}

/// 廉价文本安全预检：拒绝外部资源引用、脚本、DTD 实体与 foreignObject，
/// 同时保留标准 `http://www.w3.org/2000/svg` 命名空间。
pub fn is_safe_svg_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    for pattern in REJECT_PATTERNS {
        if lower.contains(pattern) {
            return false;
        }
    }
    !external_attribute_regex().is_match(text)
        && !external_css_url_regex().is_match(text)
        && !external_css_import_regex().is_match(text)
}

/// 读取本地 SVG 文件（先按 UTF-8，失败后按 ISO-8859-1 兜底）并渲染为非预乘 RGBA 图像。
pub fn render_svg_file(path: &Path, max_dim: u32) -> Option<RgbaImage> {
    let raw = std::fs::read(path).ok()?;
    let text = match String::from_utf8(raw.clone()) {
        Ok(s) => s,
        Err(_) => raw.iter().map(|&b| b as char).collect(),
    };
    if !is_safe_svg_text(&text) {
        return None;
    }
    render_svg_bytes(text.as_bytes(), max_dim)
}

/// 将已通过安全校验（或内部转换生成）的 SVG 字节光栅化为非预乘 RGBA 图像。
pub fn render_svg_bytes(bytes: &[u8], max_dim: u32) -> Option<RgbaImage> {
    if max_dim == 0 {
        return None;
    }
    let opt = resvg::usvg::Options {
        resources_dir: None,
        ..resvg::usvg::Options::default()
    };
    let tree = resvg::usvg::Tree::from_data(bytes, &opt).ok()?;
    let size = tree.size();
    let width = size.width();
    let height = size.height();
    if !(width > 0.0 && height > 0.0 && width.is_finite() && height.is_finite()) {
        return None;
    }

    let scale = max_dim as f32 / width.max(height);
    let target_w = ((width * scale) as u32).max(1);
    let target_h = ((height * scale) as u32).max(1);

    let mut pixmap = resvg::tiny_skia::Pixmap::new(target_w, target_h)?;
    let transform =
        resvg::tiny_skia::Transform::from_scale(target_w as f32 / width, target_h as f32 / height);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // tiny-skia Pixmap 存储预乘 Alpha，这里反预乘为直通 RGBA 以匹配归一化器输入契约。
    let mut out = Vec::with_capacity((target_w as usize) * (target_h as usize) * 4);
    for px in pixmap.pixels() {
        let straight = px.demultiply();
        out.push(straight.red());
        out.push(straight.green());
        out.push(straight.blue());
        out.push(straight.alpha());
    }
    RgbaImage::from_raw(target_w, target_h, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_standard_svg_namespace_and_internal_refs() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 24 24">
            <defs><linearGradient id="g"><stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/></linearGradient></defs>
            <rect width="20" height="20" x="2" y="2" fill="url(#g)"/>
        </svg>"##;
        assert!(is_safe_svg_text(svg));
        let img = render_svg_bytes(svg.as_bytes(), 64).expect("should render standard svg");
        assert_eq!(img.width(), 64);
        assert_eq!(img.height(), 64);
    }

    #[test]
    fn rejects_external_references_and_scripts() {
        assert!(!is_safe_svg_text(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#
        ));
        assert!(!is_safe_svg_text(
            r#"<!DOCTYPE svg><svg xmlns="http://www.w3.org/2000/svg"></svg>"#
        ));
        assert!(!is_safe_svg_text(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><image href="https://evil.example/a.png"/></svg>"#
        ));
        assert!(!is_safe_svg_text(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@import url("http://evil.example/a.css");</style></svg>"#
        ));
    }

    #[test]
    fn demultiplies_semi_transparent_svg_pixels() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect x="0" y="0" width="10" height="10" fill="#ff0000" fill-opacity="0.5"/>
        </svg>"##;
        let img = render_svg_bytes(svg.as_bytes(), 10).expect("should render");
        let px = img.get_pixel(5, 5);
        assert!(px[0] >= 250, "red should remain bright after demultiply, got {}", px[0]);
        assert!(px[1] <= 5);
        assert!(px[2] <= 5);
        assert!((px[3] as i32 - 128).abs() <= 2, "alpha ~128, got {}", px[3]);
    }
}
