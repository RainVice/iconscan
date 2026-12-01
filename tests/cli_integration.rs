use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use image::{ImageFormat, Rgba, RgbaImage};
use serde_json::Value;

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "iconscan-it-{}-{}-{}",
            std::process::id(),
            nanos,
            seq
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn ics_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ics")
}

fn draw_badge_icon(size: u32, bg: [u8; 4], symbol: &str) -> RgbaImage {
    let mut img = RgbaImage::from_pixel(size, size, Rgba([0, 0, 0, 0]));
    let center = size as i32 / 2;
    let radius = (size as i32 * 42) / 100;
    for y in 0..size as i32 {
        for x in 0..size as i32 {
            let dx = x - center;
            let dy = y - center;
            if dx * dx + dy * dy <= radius * radius {
                img.put_pixel(x as u32, y as u32, Rgba(bg));
            }
        }
    }
    let white = Rgba([255, 255, 255, 255]);
    let thick = (size as i32 / 10).max(2);
    let span = (size as i32 * 24) / 100;
    match symbol {
        "plus" => {
            for y in (center - thick / 2)..=(center + thick / 2) {
                for x in (center - span)..=(center + span) {
                    img.put_pixel(x as u32, y as u32, white);
                }
            }
            for y in (center - span)..=(center + span) {
                for x in (center - thick / 2)..=(center + thick / 2) {
                    img.put_pixel(x as u32, y as u32, white);
                }
            }
        }
        "minus" => {
            for y in (center - thick / 2)..=(center + thick / 2) {
                for x in (center - span)..=(center + span) {
                    img.put_pixel(x as u32, y as u32, white);
                }
            }
        }
        "square" => {
            let half = span * 3 / 4;
            for y in (center - half)..=(center + half) {
                for x in (center - half)..=(center + half) {
                    img.put_pixel(x as u32, y as u32, white);
                }
            }
        }
        _ => {}
    }
    img
}

fn save_png(path: &Path, img: &RgbaImage) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    img.save_with_format(path, ImageFormat::Png).unwrap();
}

fn save_webp(path: &Path, img: &RgbaImage) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    img.save_with_format(path, ImageFormat::WebP).unwrap();
}

fn save_jpg(path: &Path, img: &RgbaImage) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    let rgb = image::DynamicImage::ImageRgba8(img.clone()).to_rgb8();
    rgb.save_with_format(path, ImageFormat::Jpeg).unwrap();
}

fn red_square_svg() -> &'static str {
    r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
        <rect x="10" y="10" width="80" height="80" fill="#E63946"/>
        <rect x="30" y="42" width="40" height="16" fill="#FFFFFF"/>
    </svg>"##
}

fn red_square_vector_xml() -> &'static str {
    r##"<?xml version="1.0" encoding="utf-8"?>
    <vector xmlns:android="http://schemas.android.com/apk/res/android"
        android:width="24dp"
        android:height="24dp"
        android:viewportWidth="100"
        android:viewportHeight="100">
        <path android:pathData="M10,10 L90,10 L90,90 L10,90 Z" android:fillColor="#FFE63946"/>
        <path android:pathData="M30,42 L70,42 L70,58 L30,58 Z" android:fillColor="#FFFFFFFF"/>
    </vector>"##
}

fn build_multi_module_project(root: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    let blue = [40, 120, 230, 255];

    // Android module: plus PNG + non-vector selector XML + vector XML
    let app_plus_png = root.join("app/src/main/res/drawable-xhdpi/ic_plus.png");
    save_png(&app_plus_png, &draw_badge_icon(96, blue, "plus"));

    let app_selector = root.join("app/src/main/res/drawable/bg_selector.xml");
    fs::create_dir_all(app_selector.parent().unwrap()).unwrap();
    fs::write(
        &app_selector,
        r#"<selector xmlns:android="http://schemas.android.com/apk/res/android"/>"#,
    )
    .unwrap();

    let app_vector = root.join("app/src/main/res/drawable/ic_red_minus.xml");
    fs::write(&app_vector, red_square_vector_xml()).unwrap();

    // Compose module: same plus icon as WebP + different inner symbol (minus) + unsafe SVG
    let cmp_plus_webp = root.join("shared/src/commonMain/composeResources/drawable/ic_plus_dup.webp");
    save_webp(&cmp_plus_webp, &draw_badge_icon(64, blue, "plus"));

    let cmp_minus_png = root.join("shared/src/commonMain/composeResources/drawable/ic_minus.png");
    save_png(&cmp_minus_png, &draw_badge_icon(64, blue, "minus"));

    let unsafe_svg = root.join("shared/src/commonMain/composeResources/drawable/evil.svg");
    fs::write(
        &unsafe_svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#,
    )
    .unwrap();

    // Harmony module: red square SVG matching Android VectorDrawable XML!
    let ohos_desc = root.join("entry/src/main/module.json5");
    fs::create_dir_all(ohos_desc.parent().unwrap()).unwrap();
    fs::write(&ohos_desc, "{}").unwrap();
    let ohos_svg = root.join("entry/src/main/resources/base/media/ic_red_minus.svg");
    fs::create_dir_all(ohos_svg.parent().unwrap()).unwrap();
    fs::write(&ohos_svg, red_square_svg()).unwrap();

    // Test source set (must be excluded by auto-detection)
    let test_dup = root.join("app/src/androidTest/res/drawable/ic_plus_test.png");
    save_png(&test_dup, &draw_badge_icon(64, blue, "plus"));

    // Dependency directory (must be excluded)
    let dep_dup = root.join("oh_modules/lib/src/main/resources/base/media/ic_plus_dep.png");
    fs::create_dir_all(dep_dup.parent().unwrap()).unwrap();
    fs::write(root.join("oh_modules/lib/src/main/module.json5"), "{}").unwrap();
    save_png(&dep_dup, &draw_badge_icon(64, blue, "plus"));

    // Also a JPG icon in another module
    let jpg_square = root.join("feature/src/main/res/drawable/ic_square.jpg");
    save_jpg(&jpg_square, &draw_badge_icon(64, [20, 180, 90, 255], "square"));

    (app_plus_png, cmp_plus_webp, cmp_minus_png, app_vector, ohos_svg)
}

#[test]
fn end_to_end_roots_cross_format_search_and_cache_lifecycle() {
    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join("repo");
    let cache_root = tmp.path().join("cache_root");
    let (app_plus_png, cmp_plus_webp, _cmp_minus_png, app_vector, ohos_svg) =
        build_multi_module_project(&project);

    // 1. ics roots detects Android, Compose, Harmony and ignores androidTest & oh_modules
    let roots_out = Command::new(ics_bin())
        .args([
            "roots",
            "--project",
            project.to_str().unwrap(),
            "--cache-dir",
            cache_root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(roots_out.status.success(), "stderr: {}", String::from_utf8_lossy(&roots_out.stderr));
    let roots_json: Value = serde_json::from_slice(&roots_out.stdout).unwrap();
    let roots = roots_json["roots"].as_array().unwrap();
    assert!(roots.len() >= 4, "expected >=4 roots, got {roots_json}");
    assert!(roots.iter().all(|r| !r["path"].as_str().unwrap().contains("androidTest")));
    assert!(roots.iter().all(|r| !r["path"].as_str().unwrap().contains("oh_modules")));

    // 2. Single-image search: query app_plus_png -> ranks cmp_plus_webp #1, excludes self & unrelated icons
    let search_out = Command::new(ics_bin())
        .args([
            "search",
            "--project",
            project.to_str().unwrap(),
            "--query",
            app_plus_png.to_str().unwrap(),
            "--cache-dir",
            cache_root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        search_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&search_out.stderr)
    );
    let search_json: Value = serde_json::from_slice(&search_out.stdout).unwrap();
    assert_eq!(search_json["mode"], "single");
    let matches = search_json["matches"].as_array().unwrap();
    assert!(!matches.is_empty(), "expected webp duplicate, got {search_json}");
    assert!(
        matches[0]["path"]
            .as_str()
            .unwrap()
            .ends_with("ic_plus_dup.webp"),
        "top match should be ic_plus_dup.webp, got {search_json}"
    );
    assert!(matches[0]["similarity"].as_f64().unwrap() >= 0.94);
    assert!(
        matches
            .iter()
            .all(|m| !m["path"].as_str().unwrap().ends_with("ic_plus.png")),
        "query file itself must be excluded"
    );
    assert!(
        matches
            .iter()
            .all(|m| !m["path"].as_str().unwrap().contains("ic_red_minus")
                && !m["path"].as_str().unwrap().contains("ic_square")),
        "unrelated icons must not match: {search_json}"
    );
    if matches.len() > 1 {
        assert!(
            matches[0]["similarity"].as_f64().unwrap() > matches[1]["similarity"].as_f64().unwrap() + 0.05
        );
    }
    assert!(search_json["stats"]["decoded_fast"].as_u64().unwrap() > 0);
    assert_eq!(search_json["stats"]["cache_hits_fast"].as_u64().unwrap(), 0);

    // 2b. Stricter thresholds isolate only the exact same plus icon
    let strict_out = Command::new(ics_bin())
        .args([
            "search",
            "--project",
            project.to_str().unwrap(),
            "--query",
            app_plus_png.to_str().unwrap(),
            "--visual",
            "0.90",
            "--gradient",
            "0.90",
            "--cache-dir",
            cache_root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(strict_out.status.success());
    let strict_json: Value = serde_json::from_slice(&strict_out.stdout).unwrap();
    let strict_matches = strict_json["matches"].as_array().unwrap();
    assert_eq!(strict_matches.len(), 1, "strict threshold should leave only plus duplicate: {strict_json}");
    assert!(strict_matches[0]["path"].as_str().unwrap().ends_with("ic_plus_dup.webp"));

    // 3. Second identical search hits disk feature cache (zero fast decodes!)
    let second_out = Command::new(ics_bin())
        .args([
            "search",
            "--project",
            project.to_str().unwrap(),
            "--query",
            app_plus_png.to_str().unwrap(),
            "--cache-dir",
            cache_root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(second_out.status.success());
    let second_json: Value = serde_json::from_slice(&second_out.stdout).unwrap();
    assert_eq!(second_json["stats"]["decoded_fast"].as_u64().unwrap(), 0);
    assert!(second_json["stats"]["cache_hits_fast"].as_u64().unwrap() >= 5);
    assert!(second_json["stats"]["cache_hits_precise"].as_u64().unwrap() >= 2);

    // 4. Cross-format VectorDrawable XML <-> SVG search matches with very high score
    let vec_out = Command::new(ics_bin())
        .args([
            "search",
            "--project",
            project.to_str().unwrap(),
            "--query",
            app_vector.to_str().unwrap(),
            "--cache-dir",
            cache_root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        vec_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&vec_out.stderr)
    );
    let vec_json: Value = serde_json::from_slice(&vec_out.stdout).unwrap();
    let vec_matches = vec_json["matches"].as_array().unwrap();
    assert_eq!(vec_matches.len(), 1, "expected SVG match for VectorDrawable XML: {vec_json}");
    assert!(
        vec_matches[0]["path"]
            .as_str()
            .unwrap()
            .eq_ignore_ascii_case(ohos_svg.to_str().unwrap())
            || vec_matches[0]["path"]
                .as_str()
                .unwrap()
                .ends_with("ic_red_minus.svg")
    );
    assert!(vec_matches[0]["similarity"].as_f64().unwrap() >= 0.95);

    // 5. Cache stats -> delete a source file -> optimize reclaims stale entries -> clear empties cache
    let stats_out = Command::new(ics_bin())
        .args([
            "cache",
            "stats",
            "--project",
            project.to_str().unwrap(),
            "--cache-dir",
            cache_root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(stats_out.status.success());
    let stats_json: Value = serde_json::from_slice(&stats_out.stdout).unwrap();
    let before_entries = stats_json["entry_count"].as_u64().unwrap();
    assert!(before_entries >= 6);

    fs::remove_file(&cmp_plus_webp).unwrap();
    let opt_out = Command::new(ics_bin())
        .args([
            "cache",
            "optimize",
            "--project",
            project.to_str().unwrap(),
            "--cache-dir",
            cache_root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(opt_out.status.success());
    let opt_json: Value = serde_json::from_slice(&opt_out.stdout).unwrap();
    assert!(opt_json["result"]["removed_entries"].as_u64().unwrap() >= 2);

    let clear_out = Command::new(ics_bin())
        .args([
            "cache",
            "clear",
            "--all",
            "--cache-dir",
            cache_root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(clear_out.status.success());

    let after_clear = Command::new(ics_bin())
        .args([
            "cache",
            "stats",
            "--all",
            "--cache-dir",
            cache_root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let after_json: Value = serde_json::from_slice(&after_clear.stdout).unwrap();
    assert_eq!(after_json["entry_count"].as_u64().unwrap(), 0);
}

#[test]
fn folder_batch_search_excludes_self_module_unless_overridden() {
    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join("repo");
    let cache_root = tmp.path().join("cache");
    let blue = [40, 120, 230, 255];

    // Same module has two directories with identical icon; another module also has identical icon
    let mod_a_ref_dir = project.join("mod_a/src/main/res/drawable-mdpi");
    let mod_a_other_dir = project.join("mod_a/src/main/res/drawable-xhdpi");
    let mod_b_dir = project.join("mod_b/src/main/res/drawable-xhdpi");
    save_png(&mod_a_ref_dir.join("ic_a.png"), &draw_badge_icon(64, blue, "plus"));
    save_png(&mod_a_other_dir.join("ic_a_same_mod.png"), &draw_badge_icon(64, blue, "plus"));
    save_png(&mod_b_dir.join("ic_b_other_mod.png"), &draw_badge_icon(64, blue, "plus"));

    // Default folder search: excludes mod_a's other dirs, only returns mod_b
    let out = Command::new(ics_bin())
        .args([
            "search",
            "--project",
            project.to_str().unwrap(),
            "--query",
            mod_a_ref_dir.to_str().unwrap(),
            "--cache-dir",
            cache_root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["mode"], "batch");
    let matches = json["groups"][0]["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1, "expected only mod_b match: {json}");
    assert!(matches[0]["path"].as_str().unwrap().contains("ic_b_other_mod.png"));

    // With --include-self-module: returns both mod_a_other_dir and mod_b
    let out_inc = Command::new(ics_bin())
        .args([
            "search",
            "--project",
            project.to_str().unwrap(),
            "--query",
            mod_a_ref_dir.to_str().unwrap(),
            "--include-self-module",
            "--no-cache",
        ])
        .output()
        .unwrap();
    assert!(out_inc.status.success());
    let json_inc: Value = serde_json::from_slice(&out_inc.stdout).unwrap();
    let matches_inc = json_inc["groups"][0]["matches"].as_array().unwrap();
    assert_eq!(matches_inc.len(), 2, "expected both matches: {json_inc}");
}

#[test]
fn explicit_dir_no_cache_threshold_limits_and_exit_codes() {
    let tmp = TempDir::new().unwrap();
    let custom_dir = tmp.path().join("custom_assets");
    let cache_root = tmp.path().join("never_created_cache");
    let blue = [40, 120, 230, 255];

    let query = tmp.path().join("query.png");
    save_png(&query, &draw_badge_icon(64, blue, "plus"));
    for i in 0..4 {
        save_png(&custom_dir.join(format!("dup_{i}.png")), &draw_badge_icon(64, blue, "plus"));
    }

    // --max-results 2 with 4 matches should set has_more = true and --no-cache creates no cache dir
    let out = Command::new(ics_bin())
        .args([
            "search",
            "--dir",
            custom_dir.to_str().unwrap(),
            "--query",
            query.to_str().unwrap(),
            "--max-results",
            "2",
            "--no-cache",
            "--cache-dir",
            cache_root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["matches"].as_array().unwrap().len(), 2);
    assert_eq!(json["has_more"], true);
    assert!(!cache_root.exists(), "--no-cache must not create cache files");

    // Exit code 2 for invalid threshold
    let bad_threshold = Command::new(ics_bin())
        .args([
            "search",
            "--dir",
            custom_dir.to_str().unwrap(),
            "--query",
            query.to_str().unwrap(),
            "--visual",
            "1.5",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_threshold.status.code(), Some(2));
    assert!(bad_threshold.stdout.is_empty());

    // Exit code 3 for unreadable query image
    let bad_img = tmp.path().join("corrupt.png");
    fs::write(&bad_img, b"not a valid png").unwrap();
    let unreadable = Command::new(ics_bin())
        .args([
            "search",
            "--dir",
            custom_dir.to_str().unwrap(),
            "--query",
            bad_img.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(unreadable.status.code(), Some(3));
    assert!(unreadable.stdout.is_empty());
}

#[test]
fn env_cache_dir_providers_filter_exclude_and_text_format_work() {
    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join("repo");
    let env_cache = tmp.path().join("env_cache");
    let extra_dir = tmp.path().join("extra_bank");
    let blue = [40, 120, 230, 255];

    let android_icon = project.join("app/src/main/res/drawable/ic_android.png");
    let compose_icon = project.join("shared/src/commonMain/composeResources/drawable/ic_cmp.png");
    let extra_icon = extra_dir.join("ic_extra.png");
    let query = tmp.path().join("q.png");
    save_png(&android_icon, &draw_badge_icon(64, blue, "plus"));
    save_png(&compose_icon, &draw_badge_icon(64, blue, "plus"));
    save_png(&extra_icon, &draw_badge_icon(64, blue, "plus"));
    save_png(&query, &draw_badge_icon(64, blue, "plus"));

    // Restrict --providers android + --extra-dir + --exclude android_icon -> only extra_icon matches
    let out = Command::new(ics_bin())
        .env("ICS_CACHE_DIR", &env_cache)
        .args([
            "search",
            "--project",
            project.to_str().unwrap(),
            "--providers",
            "android",
            "--extra-dir",
            extra_dir.to_str().unwrap(),
            "--exclude",
            android_icon.to_str().unwrap(),
            "--query",
            query.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    let matches = json["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1, "expected only extra_icon: {json}");
    assert!(matches[0]["path"].as_str().unwrap().ends_with("ic_extra.png"));
    assert!(env_cache.exists(), "ICS_CACHE_DIR env var should be used");

    // Text format smoke check for search, roots, and cache stats
    let text_out = Command::new(ics_bin())
        .env("ICS_CACHE_DIR", &env_cache)
        .args([
            "search",
            "--project",
            project.to_str().unwrap(),
            "--query",
            query.to_str().unwrap(),
            "--format",
            "text",
        ])
        .output()
        .unwrap();
    assert!(text_out.status.success());
    let text = String::from_utf8_lossy(&text_out.stdout);
    assert!(text.contains("Query:"));
    assert!(text.contains("ic_android.png"));
    assert!(text.contains("ic_cmp.png"));
}

#[test]
fn cli_conflict_empty_roots_warning_ignored_subdirs_and_src_assets() {
    let tmp = TempDir::new().unwrap();
    let blue = [40, 120, 230, 255];
    let query = tmp.path().join("q.png");
    save_png(&query, &draw_badge_icon(64, blue, "plus"));

    // 1. --project and --dir are mutually exclusive (exit code 2)
    let flat_dir = tmp.path().join("flat_icons");
    save_png(&flat_dir.join("dup.png"), &draw_badge_icon(64, blue, "plus"));
    let conflict = Command::new(ics_bin())
        .args([
            "search",
            "--project",
            flat_dir.to_str().unwrap(),
            "--dir",
            flat_dir.to_str().unwrap(),
            "--query",
            query.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(2));
    assert!(conflict.stdout.is_empty());

    // 2. Plain flat folder passed to --project emits structured warning and roots_count = 0
    let flat_proj = Command::new(ics_bin())
        .args([
            "search",
            "--project",
            flat_dir.to_str().unwrap(),
            "--query",
            query.to_str().unwrap(),
            "--no-cache",
        ])
        .output()
        .unwrap();
    assert!(flat_proj.status.success());
    let flat_json: Value = serde_json::from_slice(&flat_proj.stdout).unwrap();
    assert_eq!(flat_json["roots_count"].as_u64().unwrap(), 0);
    assert!(flat_json["warnings"].as_array().is_some_and(|w| !w.is_empty()));

    // 3. Explicit --dir skips .git/build/node_modules by default, and scans them with --include-ignored
    let dir_with_ignored = tmp.path().join("mixed_dir");
    save_png(&dir_with_ignored.join("real.png"), &draw_badge_icon(64, blue, "plus"));
    save_png(&dir_with_ignored.join("build/copied.png"), &draw_badge_icon(64, blue, "plus"));
    save_png(&dir_with_ignored.join("node_modules/pkg/dup.png"), &draw_badge_icon(64, blue, "plus"));
    save_png(&dir_with_ignored.join(".git/hidden.png"), &draw_badge_icon(64, blue, "plus"));

    let skipped = Command::new(ics_bin())
        .args([
            "search",
            "--dir",
            dir_with_ignored.to_str().unwrap(),
            "--query",
            query.to_str().unwrap(),
            "--no-cache",
        ])
        .output()
        .unwrap();
    assert!(skipped.status.success());
    let skipped_json: Value = serde_json::from_slice(&skipped.stdout).unwrap();
    assert_eq!(skipped_json["matches"].as_array().unwrap().len(), 1);
    assert!(skipped_json["matches"][0]["path"].as_str().unwrap().ends_with("real.png"));

    let included = Command::new(ics_bin())
        .args([
            "search",
            "--dir",
            dir_with_ignored.to_str().unwrap(),
            "--query",
            query.to_str().unwrap(),
            "--include-ignored",
            "--no-cache",
        ])
        .output()
        .unwrap();
    assert!(included.status.success());
    let included_json: Value = serde_json::from_slice(&included.stdout).unwrap();
    assert_eq!(included_json["matches"].as_array().unwrap().len(), 4);

    // 4. Frontend src/assets and Android src/main/assets are auto-detected
    let web_and_android = tmp.path().join("polyglot_repo");
    fs::create_dir_all(web_and_android.join("web")).unwrap();
    fs::write(web_and_android.join("web/package.json"), "{}").unwrap();
    save_png(
        &web_and_android.join("web/src/assets/ic_web.png"),
        &draw_badge_icon(64, blue, "plus"),
    );
    save_png(
        &web_and_android.join("app/src/main/assets/ic_android_asset.png"),
        &draw_badge_icon(64, blue, "plus"),
    );

    let poly = Command::new(ics_bin())
        .args([
            "search",
            "--project",
            web_and_android.to_str().unwrap(),
            "--query",
            query.to_str().unwrap(),
            "--no-cache",
        ])
        .output()
        .unwrap();
    assert!(poly.status.success());
    let poly_json: Value = serde_json::from_slice(&poly.stdout).unwrap();
    assert_eq!(poly_json["matches"].as_array().unwrap().len(), 2);
}
