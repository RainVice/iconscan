use std::fmt::Write as _;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use image::RgbaImage;
use roxmltree::{Document, Node};

use super::svg::render_svg_bytes;

const HEAD_BYTES: usize = 2048;
const ANDROID_NS: &str = "http://schemas.android.com/apk/res/android";

/// 快速检查 XML 文件头部（最多 2KB），只放行根标签为 `<vector>` 的 Android VectorDrawable。
pub fn is_vector_drawable(path: &Path) -> bool {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut buf = [0u8; HEAD_BYTES];
    let n = match file.read(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return false,
    };
    let head = String::from_utf8_lossy(&buf[..n]);
    looks_like_vector(&head)
}

/// 跳过 XML 声明、注释、DOCTYPE，判断首个根标签名是否为 `vector`。
pub fn looks_like_vector(head: &str) -> bool {
    let s = head.trim_start_matches('\u{feff}');
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(rel) = s[i..].find('<') else {
            return false;
        };
        let tag_start = i + rel;
        let next = match bytes.get(tag_start + 1) {
            Some(&b) => b,
            None => return false,
        };
        if next == b'?' {
            match s[tag_start + 2..].find("?>") {
                Some(end) => i = tag_start + 2 + end + 2,
                None => return false,
            }
        } else if s[tag_start..].starts_with("<!--") {
            match s[tag_start + 4..].find("-->") {
                Some(end) => i = tag_start + 4 + end + 3,
                None => return false,
            }
        } else if next == b'!' || next == b'/' {
            match s[tag_start + 1..].find('>') {
                Some(end) => i = tag_start + 1 + end + 1,
                None => return false,
            }
        } else {
            let mut end = tag_start + 1;
            while end < bytes.len() && is_tag_name_byte(bytes[end]) {
                end += 1;
            }
            return &s[tag_start + 1..end] == "vector";
        }
    }
    false
}

fn is_tag_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b':'
}

/// 将 Android VectorDrawable XML 渲染为非预乘 RGBA 图像。
pub fn render_vector_xml_file(path: &Path, max_dim: u32) -> Option<RgbaImage> {
    let xml = std::fs::read_to_string(path).ok()?;
    render_vector_xml_str(&xml, max_dim)
}

/// 解析并渲染 VectorDrawable XML 字符串。
pub fn render_vector_xml_str(xml: &str, max_dim: u32) -> Option<RgbaImage> {
    let converted = convert_vector_xml_to_svg(xml)?;
    let mut image = render_svg_bytes(converted.svg.as_bytes(), max_dim)?;
    if let Some((r, g, b, a)) = converted.root_tint {
        apply_src_in_tint(&mut image, r, g, b, a);
    }
    Some(image)
}

/// 转换结果：生成的标准 SVG 与可选的根级静态 tint 颜色。
pub struct ConvertedVector {
    pub svg: String,
    /// 若 `<vector android:tint="...">` 为静态颜色，渲染后按 Android SRC_IN 语义叠加。
    pub root_tint: Option<(u8, u8, u8, u8)>,
}

/// 将 Android `<vector>` DOM 转换为可由 resvg 直接光栅化的标准 SVG 字符串。
pub fn convert_vector_xml_to_svg(xml: &str) -> Option<ConvertedVector> {
    let doc = Document::parse(xml).ok()?;
    let root = doc.root_element();
    if root.tag_name().name() != "vector" {
        return None;
    }

    let vw = android_attr(root, "viewportWidth")
        .and_then(parse_f32_dim)
        .or_else(|| android_attr(root, "width").and_then(parse_f32_dim))?;
    let vh = android_attr(root, "viewportHeight")
        .and_then(parse_f32_dim)
        .or_else(|| android_attr(root, "height").and_then(parse_f32_dim))?;
    if !(vw > 0.0 && vh > 0.0 && vw.is_finite() && vh.is_finite()) {
        return None;
    }

    let root_alpha = android_attr(root, "alpha")
        .and_then(|v| v.trim().parse::<f32>().ok())
        .map(|a| a.clamp(0.0, 1.0))
        .unwrap_or(1.0);

    let root_tint = android_attr(root, "tint").and_then(|raw| match parse_android_color(raw) {
        ParsedColor::Solid(r, g, b, a) => Some((r, g, b, a)),
        _ => None,
    });

    let mut ctx = SvgBuilder {
        defs: String::new(),
        body: String::new(),
        next_id: 1,
    };
    ctx.emit_children(root);

    let mut svg = String::with_capacity(ctx.defs.len() + ctx.body.len() + 256);
    let _ = write!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {vw} {vh}" width="{vw}" height="{vh}">"#
    );
    if !ctx.defs.is_empty() {
        svg.push_str("<defs>");
        svg.push_str(&ctx.defs);
        svg.push_str("</defs>");
    }
    if (root_alpha - 1.0).abs() > 1e-4 {
        let _ = write!(svg, r#"<g opacity="{root_alpha}">"#);
        svg.push_str(&ctx.body);
        svg.push_str("</g>");
    } else {
        svg.push_str(&ctx.body);
    }
    svg.push_str("</svg>");

    Some(ConvertedVector { svg, root_tint })
}

struct SvgBuilder {
    defs: String,
    body: String,
    next_id: usize,
}

impl SvgBuilder {
    fn next_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}{}", self.next_id);
        self.next_id += 1;
        id
    }

    fn emit_children(&mut self, parent: Node<'_, '_>) {
        let mut open_clips = 0usize;
        for child in parent.children().filter(|n| n.is_element()) {
            match child.tag_name().name() {
                "clip-path" => {
                    if let Some(d) = android_attr(child, "pathData").map(str::trim)
                        && !d.is_empty()
                    {
                        let cid = self.next_id("clip");
                        let _ = write!(
                            self.defs,
                            r#"<clipPath id="{cid}"><path d="{}"/></clipPath>"#,
                            escape_xml_attr(d)
                        );
                        let _ = write!(self.body, r#"<g clip-path="url(#{cid})">"#);
                        open_clips += 1;
                    }
                }
                "group" => self.emit_group(child),
                "path" => self.emit_path(child),
                _ => {}
            }
        }
        for _ in 0..open_clips {
            self.body.push_str("</g>");
        }
    }

    fn emit_group(&mut self, node: Node<'_, '_>) {
        let tx = attr_f32(node, "translateX", 0.0);
        let ty = attr_f32(node, "translateY", 0.0);
        let px = attr_f32(node, "pivotX", 0.0);
        let py = attr_f32(node, "pivotY", 0.0);
        let rot = attr_f32(node, "rotation", 0.0);
        let sx = attr_f32(node, "scaleX", 1.0);
        let sy = attr_f32(node, "scaleY", 1.0);

        let needs_pivot =
            (px != 0.0 || py != 0.0) && (rot != 0.0 || (sx - 1.0).abs() > 1e-6 || (sy - 1.0).abs() > 1e-6);

        let mut transforms = Vec::new();
        if tx != 0.0 || ty != 0.0 {
            transforms.push(format!("translate({tx} {ty})"));
        }
        if needs_pivot {
            transforms.push(format!("translate({px} {py})"));
        }
        if rot != 0.0 {
            transforms.push(format!("rotate({rot})"));
        }
        if (sx - 1.0).abs() > 1e-6 || (sy - 1.0).abs() > 1e-6 {
            transforms.push(format!("scale({sx} {sy})"));
        }
        if needs_pivot {
            transforms.push(format!("translate({} {})", -px, -py));
        }

        if transforms.is_empty() {
            self.body.push_str("<g>");
        } else {
            let _ = write!(self.body, r#"<g transform="{}">"#, transforms.join(" "));
        }
        self.emit_children(node);
        self.body.push_str("</g>");
    }

    fn emit_path(&mut self, node: Node<'_, '_>) {
        let Some(d) = android_attr(node, "pathData").map(str::trim) else {
            return;
        };
        if d.is_empty() {
            return;
        }

        let fill_alpha_attr = attr_f32(node, "fillAlpha", 1.0).clamp(0.0, 1.0);
        let stroke_alpha_attr = attr_f32(node, "strokeAlpha", 1.0).clamp(0.0, 1.0);
        let stroke_width = attr_f32(node, "strokeWidth", 0.0);

        // 优先解析 <aapt:attr> 嵌套渐变，再读常规颜色属性。
        let fill_paint = self
            .resolve_aapt_gradient(node, "fillColor")
            .or_else(|| android_attr(node, "fillColor").map(parse_paint_from_color));
        let stroke_paint = self
            .resolve_aapt_gradient(node, "strokeColor")
            .or_else(|| android_attr(node, "strokeColor").map(parse_paint_from_color));

        let _ = write!(self.body, r#"<path d="{}""#, escape_xml_attr(d));

        match fill_paint {
            Some(Paint::Color(hex, alpha)) => {
                let effective = (alpha * fill_alpha_attr).clamp(0.0, 1.0);
                let _ = write!(self.body, r#" fill="{hex}""#);
                if (effective - 1.0).abs() > 1e-4 {
                    let _ = write!(self.body, r#" fill-opacity="{effective}""#);
                }
            }
            Some(Paint::Url(url)) => {
                let _ = write!(self.body, r#" fill="{url}""#);
                if (fill_alpha_attr - 1.0).abs() > 1e-4 {
                    let _ = write!(self.body, r#" fill-opacity="{fill_alpha_attr}""#);
                }
            }
            Some(Paint::None) | None => {
                self.body.push_str(r#" fill="none""#);
            }
        }

        if let Some(fill_type) = android_attr(node, "fillType")
            && fill_type.trim().eq_ignore_ascii_case("evenOdd")
        {
            self.body.push_str(r#" fill-rule="evenodd""#);
        }

        if stroke_width > 0.0 {
            match stroke_paint {
                Some(Paint::Color(hex, alpha)) => {
                    let effective = (alpha * stroke_alpha_attr).clamp(0.0, 1.0);
                    let _ = write!(self.body, r#" stroke="{hex}" stroke-width="{stroke_width}""#);
                    if (effective - 1.0).abs() > 1e-4 {
                        let _ = write!(self.body, r#" stroke-opacity="{effective}""#);
                    }
                }
                Some(Paint::Url(url)) => {
                    let _ = write!(self.body, r#" stroke="{url}" stroke-width="{stroke_width}""#);
                    if (stroke_alpha_attr - 1.0).abs() > 1e-4 {
                        let _ = write!(self.body, r#" stroke-opacity="{stroke_alpha_attr}""#);
                    }
                }
                Some(Paint::None) | None => {}
            }
            if let Some(cap) = android_attr(node, "strokeLineCap") {
                let cap_lower = cap.trim().to_ascii_lowercase();
                if matches!(cap_lower.as_str(), "butt" | "round" | "square") {
                    let _ = write!(self.body, r#" stroke-linecap="{cap_lower}""#);
                }
            }
            if let Some(join) = android_attr(node, "strokeLineJoin") {
                let join_lower = join.trim().to_ascii_lowercase();
                if matches!(join_lower.as_str(), "miter" | "round" | "bevel") {
                    let _ = write!(self.body, r#" stroke-linejoin="{join_lower}""#);
                }
            }
            if let Some(miter) = android_attr(node, "strokeMiterLimit")
                .and_then(|v| v.trim().parse::<f32>().ok())
                && miter > 0.0
            {
                let _ = write!(self.body, r#" stroke-miterlimit="{miter}""#);
            }
        }

        self.body.push_str("/>");
    }

    fn resolve_aapt_gradient(&mut self, path_node: Node<'_, '_>, target_attr: &str) -> Option<Paint> {
        let attr_node = path_node.children().find(|child| {
            child.is_element()
                && child.tag_name().name() == "attr"
                && child.attribute("name").is_some_and(|name| {
                    name == target_attr || name.ends_with(&format!(":{target_attr}"))
                })
        })?;
        let grad = attr_node
            .children()
            .find(|child| child.is_element() && child.tag_name().name() == "gradient")?;

        let stops = collect_gradient_stops(grad);
        if stops.is_empty() {
            return None;
        }

        let grad_type = android_attr(grad, "type").unwrap_or("linear").trim();
        let spread = match android_attr(grad, "tileMode").unwrap_or("clamp").trim() {
            "repeat" => "repeat",
            "mirror" => "reflect",
            _ => "pad",
        };

        if grad_type.eq_ignore_ascii_case("sweep") {
            let (_, color, opacity) = stops[0].clone();
            return Some(Paint::Color(color, opacity));
        }

        let gid = self.next_id("grad");
        if grad_type.eq_ignore_ascii_case("radial") {
            let cx = attr_f32(grad, "centerX", 0.0);
            let cy = attr_f32(grad, "centerY", 0.0);
            let r = attr_f32(grad, "gradientRadius", 1.0).max(0.001);
            let _ = write!(
                self.defs,
                r#"<radialGradient id="{gid}" gradientUnits="userSpaceOnUse" cx="{cx}" cy="{cy}" r="{r}" spreadMethod="{spread}">"#
            );
            emit_stops(&mut self.defs, &stops);
            self.defs.push_str("</radialGradient>");
        } else {
            let x1 = attr_f32(grad, "startX", 0.0);
            let y1 = attr_f32(grad, "startY", 0.0);
            let x2 = attr_f32(grad, "endX", 0.0);
            let y2 = attr_f32(grad, "endY", 0.0);
            let _ = write!(
                self.defs,
                r#"<linearGradient id="{gid}" gradientUnits="userSpaceOnUse" x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}" spreadMethod="{spread}">"#
            );
            emit_stops(&mut self.defs, &stops);
            self.defs.push_str("</linearGradient>");
        }
        Some(Paint::Url(format!("url(#{gid})")))
    }
}

fn emit_stops(out: &mut String, stops: &[(f32, String, f32)]) {
    for (offset, hex, opacity) in stops {
        let _ = write!(
            out,
            r#"<stop offset="{offset}" stop-color="{hex}" stop-opacity="{opacity}"/>"#
        );
    }
}

fn collect_gradient_stops(grad: Node<'_, '_>) -> Vec<(f32, String, f32)> {
    let mut stops = Vec::new();
    for item in grad
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "item")
    {
        let offset = attr_f32(item, "offset", 0.0).clamp(0.0, 1.0);
        if let Some(raw_color) = android_attr(item, "color") {
            let (hex, alpha) = color_to_hex_alpha(raw_color);
            stops.push((offset, hex, alpha));
        }
    }
    if !stops.is_empty() {
        return stops;
    }

    if let Some(start) = android_attr(grad, "startColor") {
        let (hex, alpha) = color_to_hex_alpha(start);
        stops.push((0.0, hex, alpha));
    }
    if let Some(center) = android_attr(grad, "centerColor") {
        let (hex, alpha) = color_to_hex_alpha(center);
        stops.push((0.5, hex, alpha));
    }
    if let Some(end) = android_attr(grad, "endColor") {
        let (hex, alpha) = color_to_hex_alpha(end);
        stops.push((1.0, hex, alpha));
    }
    stops
}

enum Paint {
    Color(String, f32),
    Url(String),
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParsedColor {
    Solid(u8, u8, u8, u8),
    Transparent,
    UnresolvedRef,
}

fn parse_paint_from_color(raw: &str) -> Paint {
    match parse_android_color(raw) {
        ParsedColor::Solid(r, g, b, a) => {
            if a == 0 {
                Paint::None
            } else {
                Paint::Color(format!("#{r:02X}{g:02X}{b:02X}"), a as f32 / 255.0)
            }
        }
        ParsedColor::Transparent => Paint::None,
        // 无法在单文件内解析的主题/资源引用，白化兜底以保留几何结构与 alpha。
        ParsedColor::UnresolvedRef => Paint::Color("#FFFFFF".to_string(), 1.0),
    }
}

fn color_to_hex_alpha(raw: &str) -> (String, f32) {
    match parse_android_color(raw) {
        ParsedColor::Solid(r, g, b, a) => (format!("#{r:02X}{g:02X}{b:02X}"), a as f32 / 255.0),
        ParsedColor::Transparent => ("#000000".to_string(), 0.0),
        ParsedColor::UnresolvedRef => ("#FFFFFF".to_string(), 1.0),
    }
}

/// 解析 Android 颜色值：支持 `#RGB`、`#ARGB`、`#RRGGBB`、`#AARRGGBB` 与透明/主题引用。
fn parse_android_color(raw: &str) -> ParsedColor {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("@null")
        || trimmed.eq_ignore_ascii_case("transparent")
        || trimmed.eq_ignore_ascii_case("@android:color/transparent")
    {
        return ParsedColor::Transparent;
    }
    if trimmed.eq_ignore_ascii_case("@android:color/white") || trimmed.eq_ignore_ascii_case("white") {
        return ParsedColor::Solid(255, 255, 255, 255);
    }
    if trimmed.eq_ignore_ascii_case("@android:color/black") || trimmed.eq_ignore_ascii_case("black") {
        return ParsedColor::Solid(0, 0, 0, 255);
    }

    if let Some(hex) = trimmed.strip_prefix('#') {
        let bytes = hex.as_bytes();
        match bytes.len() {
            3 => {
                if let (Some(r), Some(g), Some(b)) =
                    (hex_nibble(bytes[0]), hex_nibble(bytes[1]), hex_nibble(bytes[2]))
                {
                    return ParsedColor::Solid(r * 17, g * 17, b * 17, 255);
                }
            }
            4 => {
                // Android #ARGB：首位是 Alpha！
                if let (Some(a), Some(r), Some(g), Some(b)) = (
                    hex_nibble(bytes[0]),
                    hex_nibble(bytes[1]),
                    hex_nibble(bytes[2]),
                    hex_nibble(bytes[3]),
                ) {
                    return ParsedColor::Solid(r * 17, g * 17, b * 17, a * 17);
                }
            }
            6 => {
                if let (Ok(r), Ok(g), Ok(b)) = (
                    u8::from_str_radix(&hex[0..2], 16),
                    u8::from_str_radix(&hex[2..4], 16),
                    u8::from_str_radix(&hex[4..6], 16),
                ) {
                    return ParsedColor::Solid(r, g, b, 255);
                }
            }
            8 => {
                // Android #AARRGGBB：前两位是 Alpha！
                if let (Ok(a), Ok(r), Ok(g), Ok(b)) = (
                    u8::from_str_radix(&hex[0..2], 16),
                    u8::from_str_radix(&hex[2..4], 16),
                    u8::from_str_radix(&hex[4..6], 16),
                    u8::from_str_radix(&hex[6..8], 16),
                ) {
                    return ParsedColor::Solid(r, g, b, a);
                }
            }
            _ => {}
        }
    }

    ParsedColor::UnresolvedRef
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn android_attr<'a>(node: Node<'a, 'a>, local_name: &str) -> Option<&'a str> {
    node.attribute((ANDROID_NS, local_name))
        .or_else(|| node.attribute(local_name))
}

fn attr_f32(node: Node<'_, '_>, local_name: &str, default: f32) -> f32 {
    android_attr(node, local_name)
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

fn parse_f32_dim(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    let numeric = trimmed
        .trim_end_matches("dip")
        .trim_end_matches("dp")
        .trim_end_matches("px")
        .trim();
    numeric.parse::<f32>().ok().filter(|v| v.is_finite())
}

fn escape_xml_attr(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn apply_src_in_tint(img: &mut RgbaImage, tr: u8, tg: u8, tb: u8, ta: u8) {
    for px in img.pixels_mut() {
        let a = px[3];
        if a == 0 {
            continue;
        }
        let out_a = ((a as u16 * ta as u16 + 127) / 255) as u8;
        if out_a == 0 {
            *px = image::Rgba([0, 0, 0, 0]);
        } else {
            *px = image::Rgba([tr, tg, tb, out_a]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_gate_accepts_vector_and_rejects_other_drawables() {
        assert!(looks_like_vector(
            r#"<?xml version="1.0" encoding="utf-8"?>
            <!-- comment with > inside -->
            <vector xmlns:android="http://schemas.android.com/apk/res/android" android:viewportWidth="24" android:viewportHeight="24"/>"#
        ));
        assert!(!looks_like_vector(
            r#"<?xml version="1.0"?><selector xmlns:android="http://schemas.android.com/apk/res/android"></selector>"#
        ));
        assert!(!looks_like_vector(
            r#"<shape xmlns:android="http://schemas.android.com/apk/res/android"></shape>"#
        ));
        assert!(!looks_like_vector(
            r#"<animated-vector xmlns:android="http://schemas.android.com/apk/res/android"></animated-vector>"#
        ));
    }

    #[test]
    fn converts_argb_colors_and_theme_refs_correctly() {
        assert_eq!(parse_android_color("#80FF0000"), ParsedColor::Solid(255, 0, 0, 128));
        assert_eq!(parse_android_color("#8F00"), ParsedColor::Solid(255, 0, 0, 136));
        assert_eq!(parse_android_color("#00FF00"), ParsedColor::Solid(0, 255, 0, 255));
        assert_eq!(parse_android_color("?attr/colorControlNormal"), ParsedColor::UnresolvedRef);
        assert_eq!(parse_android_color("@color/primary"), ParsedColor::UnresolvedRef);
        assert_eq!(parse_android_color("@android:color/transparent"), ParsedColor::Transparent);
    }

    #[test]
    fn renders_vector_with_group_transform_clip_gradient_and_theme_ref() {
        let xml = r##"<?xml version="1.0" encoding="utf-8"?>
        <vector xmlns:android="http://schemas.android.com/apk/res/android"
            xmlns:aapt="http://schemas.android.com/aapt"
            android:width="24dp"
            android:height="24dp"
            android:viewportWidth="24"
            android:viewportHeight="24">
            <group android:translateX="2" android:translateY="2" android:pivotX="10" android:pivotY="10" android:rotation="45">
                <clip-path android:pathData="M0,0 L20,0 L20,20 L0,20 Z"/>
                <path android:pathData="M2,2 L18,2 L18,18 L2,18 Z" android:fillType="evenOdd">
                    <aapt:attr name="android:fillColor">
                        <gradient android:type="linear" android:startX="2" android:startY="2" android:endX="18" android:endY="18">
                            <item android:offset="0.0" android:color="#FFFF0000"/>
                            <item android:offset="1.0" android:color="#FF0000FF"/>
                        </gradient>
                    </aapt:attr>
                </path>
                <path android:pathData="M6,6 L14,14" android:strokeColor="?attr/colorOnSurface" android:strokeWidth="2" android:strokeLineCap="round"/>
            </group>
        </vector>"##;

        let img = render_vector_xml_str(xml, 64).expect("should render complex vector xml");
        assert_eq!(img.width(), 64);
        assert_eq!(img.height(), 64);
        let opaque_count = img.pixels().filter(|p| p[3] > 200).count();
        assert!(opaque_count > 100, "rendered vector should contain visible pixels");
    }

    #[test]
    fn root_tint_recolors_rendered_vector() {
        let xml = r##"<vector xmlns:android="http://schemas.android.com/apk/res/android"
            android:viewportWidth="10" android:viewportHeight="10"
            android:tint="#FF00FF00">
            <path android:pathData="M0,0 L10,0 L10,10 L0,10 Z" android:fillColor="#FF000000"/>
        </vector>"##;
        let img = render_vector_xml_str(xml, 10).expect("should render tinted vector");
        let px = img.get_pixel(5, 5);
        assert_eq!(px.0, [0, 255, 0, 255]);
    }
}
