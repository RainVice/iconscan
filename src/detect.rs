use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::{RootOrigin, SearchRoot};

/// 默认文件系统模块探测深度（略深于 IDE 兜底值 4，以覆盖深层子模块）。
pub const DEFAULT_DISCOVERY_DEPTH: usize = 6;

const SRC_DIR: &str = "src";
const RESOURCES_DIR: &str = "resources";
const APP_SCOPE_DIR: &str = "AppScope";
const APP_DESCRIPTOR: &str = "app.json5";
const STAGE_MODULE_DESCRIPTOR: &str = "module.json5";
const FA_MODULE_DESCRIPTOR: &str = "config.json";
const BUILD_PROFILE: &str = "build-profile.json5";
const OH_PACKAGE: &str = "oh-package.json5";
const HVIGOR_SCRIPT: &str = "hvigorfile.ts";

const GENERIC_ROOT_NAMES: &[&str] = &["resources", "assets", "public", "static"];
const MODULE_MARKER_FILES: &[&str] = &[
    "build.gradle",
    "build.gradle.kts",
    "oh-package.json5",
    "build-profile.json5",
    "package.json",
    "pubspec.yaml",
    "Cargo.toml",
];
const EXCLUDED_SEGMENTS: &[&str] = &[
    "build",
    "generated",
    "intermediates",
    ".gradle",
    ".idea",
    ".git",
    ".hvigor",
    ".ohpm",
    "node_modules",
    "oh_modules",
    "out",
    "target",
    ".kotlin",
    ".cxx",
    "dist",
];
const LOWERCASE_TEST_SOURCE_SETS: &[&str] = &[
    "ohostest",
    "androidtest",
    "unittest",
    "integrationtest",
    "commontest",
    "testfixtures",
];

/// 内置项目资源布局探测器类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Harmony,
    Android,
    Compose,
    Kmp,
    Generic,
}

impl ProviderKind {
    pub fn all_ordered() -> &'static [ProviderKind] {
        &[
            ProviderKind::Harmony,
            ProviderKind::Android,
            ProviderKind::Compose,
            ProviderKind::Kmp,
            ProviderKind::Generic,
        ]
    }

    pub fn id(self) -> &'static str {
        match self {
            ProviderKind::Harmony => "HARMONY",
            ProviderKind::Android => "ANDROID",
            ProviderKind::Compose => "COMPOSE",
            ProviderKind::Kmp => "KMP",
            ProviderKind::Generic => "GENERIC",
        }
    }

    pub fn order(self) -> usize {
        match self {
            ProviderKind::Harmony => 50,
            ProviderKind::Android => 100,
            ProviderKind::Compose => 200,
            ProviderKind::Kmp => 300,
            ProviderKind::Generic => 400,
        }
    }

    pub fn parse_list(spec: &str) -> Result<Vec<ProviderKind>, String> {
        let trimmed = spec.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("auto")
            || trimmed.eq_ignore_ascii_case("all")
        {
            return Ok(Self::all_ordered().to_vec());
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for token in trimmed.split(',') {
            let t = token.trim().to_ascii_lowercase();
            if t.is_empty() {
                continue;
            }
            let kind = match t.as_str() {
                "harmony" | "harmonyos" | "ohos" => ProviderKind::Harmony,
                "android" => ProviderKind::Android,
                "compose" | "cmp" => ProviderKind::Compose,
                "kmp" => ProviderKind::Kmp,
                "generic" | "common" => ProviderKind::Generic,
                other => {
                    return Err(format!(
                        "未知的 provider: '{other}'（可选值: auto, harmony, android, compose, kmp, generic）"
                    ));
                }
            };
            if seen.insert(kind) {
                out.push(kind);
            }
        }
        if out.is_empty() {
            return Err("providers 列表不能为空".to_string());
        }
        out.sort_by_key(|k| k.order());
        Ok(out)
    }
}

/// 探测到的项目模块根目录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceModuleRoot {
    pub directory: PathBuf,
    pub module_name: String,
}

/// 单个探测到的模块资源目录条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedResourcePath {
    pub path: PathBuf,
    pub module_name: String,
    pub source_set: String,
    pub resource_kind: String,
}

/// 项目探测结果：包含所有模块根与识别出的资源目录。
#[derive(Debug, Clone)]
pub struct ProjectDetection {
    pub project_root: PathBuf,
    pub module_roots: Vec<ResourceModuleRoot>,
    pub detected_paths: Vec<DetectedResourcePath>,
}

/// 规范化绝对路径，并在 Windows 上剥离 `\\?\` verbatim 前缀，避免路径对比和 JSON 输出割裂。
pub fn canonical_clean_path(path: &Path) -> PathBuf {
    let resolved = match std::fs::canonicalize(path) {
        Ok(p) => p,
        Err(_) => lexical_absolute(path),
    };
    strip_windows_verbatim(resolved)
}

fn lexical_absolute(path: &Path) -> PathBuf {
    let base = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut out = PathBuf::new();
    for comp in base.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(windows)]
fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        // 仅在普通盘符路径下剥离；避免误伤特殊设备路径。
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path
}

#[cfg(not(windows))]
fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    path
}

/// 用于去重与前缀比对的规范路径键（Windows 大小写不敏感）。
pub fn path_key(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        s.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        s.into_owned()
    }
}

/// 判断 `inner` 是否严格位于 `outer` 目录内部。
pub fn is_strictly_inside(outer: &Path, inner: &Path) -> bool {
    let outer_key = path_key(outer);
    let inner_key = path_key(inner);
    if outer_key == inner_key {
        return false;
    }
    let prefix = ensure_trailing_sep(&outer_key);
    inner_key.starts_with(&prefix)
}

/// 判断 `candidate` 是否等于 `dir` 或位于 `dir` 内部。
pub fn is_same_or_inside(dir: &Path, candidate: &Path) -> bool {
    let dir_key = path_key(dir);
    let cand_key = path_key(candidate);
    if dir_key == cand_key {
        return true;
    }
    let prefix = ensure_trailing_sep(&dir_key);
    cand_key.starts_with(&prefix)
}

pub fn ensure_trailing_sep(key: &str) -> String {
    if key.ends_with(std::path::MAIN_SEPARATOR) || key.ends_with('/') {
        key.to_string()
    } else {
        format!("{key}{}", std::path::MAIN_SEPARATOR)
    }
}

/// 纯文件系统探测项目中的所有模块根目录。
pub fn discover_module_roots(base: &Path, max_depth: usize) -> Vec<ResourceModuleRoot> {
    if !base.is_dir() {
        return Vec::new();
    }
    let canonical_base = canonical_clean_path(base);
    let root_name = canonical_base
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("project")
        .to_string();

    let mut discovered = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(path_key(&canonical_base));
    discovered.push(ResourceModuleRoot {
        directory: canonical_base.clone(),
        module_name: root_name,
    });

    let mut queue = VecDeque::new();
    queue.push_back((canonical_base.clone(), 0usize));

    while let Some((dir, depth)) = queue.pop_front() {
        if dir != canonical_base && looks_like_module_dir(&dir) {
            let key = path_key(&dir);
            if seen.insert(key) {
                let module_name = dir
                    .strip_prefix(&canonical_base)
                    .ok()
                    .map(|rel| {
                        rel.components()
                            .filter_map(|c| c.as_os_str().to_str())
                            .collect::<Vec<_>>()
                            .join(":")
                    })
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        dir.file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("module")
                            .to_string()
                    });
                discovered.push(ResourceModuleRoot {
                    directory: dir.clone(),
                    module_name,
                });
            }
        }
        if depth >= max_depth {
            continue;
        }
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<(String, PathBuf, bool)> = Vec::new();
        for entry in read_dir.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let is_symlink = ft.is_symlink();
            let path = if is_symlink {
                entry.path()
            } else {
                dir.join(entry.file_name())
            };
            let is_dir = if is_symlink { path.is_dir() } else { ft.is_dir() };
            if !is_dir {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
                continue;
            };
            if name.eq_ignore_ascii_case(SRC_DIR) || is_ignored_dir_name(&name) {
                continue;
            }
            children.push((name, path, is_symlink));
        }
        children.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, child, is_symlink) in children {
            let resolved_child = if is_symlink {
                let c = canonical_clean_path(&child);
                if !is_same_or_inside(&canonical_base, &c) {
                    continue;
                }
                c
            } else {
                child
            };
            queue.push_back((resolved_child, depth + 1));
        }
    }

    discovered
}

fn looks_like_module_dir(dir: &Path) -> bool {
    if dir.join(SRC_DIR).is_dir() {
        return true;
    }
    if dir.join(APP_SCOPE_DIR).join(APP_DESCRIPTOR).is_file() {
        return true;
    }
    MODULE_MARKER_FILES.iter().any(|m| dir.join(m).is_file())
}

/// 统一判断自动探测与递归扫描应默认跳过的目录名：
/// 所有以 `.` 开头的隐藏目录 + 常见构建产物与依赖安装目录。
pub fn is_ignored_dir_name(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    EXCLUDED_SEGMENTS.contains(&lower.as_str())
}

/// 按给定 Provider 集合探测整个项目的资源目录。
pub fn detect_project_resources(
    project_root: &Path,
    providers: &[ProviderKind],
    max_depth: usize,
) -> ProjectDetection {
    let canonical_root = canonical_clean_path(project_root);
    let module_roots = discover_module_roots(&canonical_root, max_depth);

    let mut ordered_providers = providers.to_vec();
    ordered_providers.sort_by_key(|p| p.order());

    let mut by_key: BTreeMap<String, (usize, DetectedResourcePath)> = BTreeMap::new();
    for (p_idx, &provider) in ordered_providers.iter().enumerate() {
        for module_root in &module_roots {
            for item in detect_in_module(module_root, provider) {
                let canonical = canonical_clean_path(&item.path);
                if !canonical.is_dir() {
                    continue;
                }
                let key = path_key(&canonical);
                by_key.entry(key).or_insert_with(|| {
                    (
                        p_idx,
                        DetectedResourcePath {
                            path: canonical,
                            ..item
                        },
                    )
                });
            }
        }
    }

    let mut detected_paths: Vec<(usize, DetectedResourcePath)> = by_key.into_values().collect();
    detected_paths.sort_by(|(pa, a), (pb, b)| {
        a.module_name
            .to_ascii_lowercase()
            .cmp(&b.module_name.to_ascii_lowercase())
            .then_with(|| {
                a.source_set
                    .to_ascii_lowercase()
                    .cmp(&b.source_set.to_ascii_lowercase())
            })
            .then_with(|| pa.cmp(pb))
            .then_with(|| path_key(&a.path).cmp(&path_key(&b.path)))
    });

    ProjectDetection {
        project_root: canonical_root,
        module_roots,
        detected_paths: detected_paths.into_iter().map(|(_, item)| item).collect(),
    }
}

fn detect_in_module(
    module_root: &ResourceModuleRoot,
    provider: ProviderKind,
) -> Vec<DetectedResourcePath> {
    let mut results = Vec::new();
    let sets = production_source_sets(&module_root.directory);
    let kind = provider.id().to_string();

    match provider {
        ProviderKind::Harmony => {
            let all_sets = list_source_sets(&module_root.directory);
            if is_harmony_module(&module_root.directory, &all_sets) {
                for set in &sets {
                    let res = set.directory.join(RESOURCES_DIR);
                    if res.is_dir() {
                        results.push(DetectedResourcePath {
                            path: res,
                            module_name: module_root.module_name.clone(),
                            source_set: set.name.clone(),
                            resource_kind: kind.clone(),
                        });
                    }
                }
            }
            let app_scope = module_root.directory.join(APP_SCOPE_DIR);
            if app_scope.join(APP_DESCRIPTOR).is_file() {
                let res = app_scope.join(RESOURCES_DIR);
                if res.is_dir() {
                    results.push(DetectedResourcePath {
                        path: res,
                        module_name: module_root.module_name.clone(),
                        source_set: APP_SCOPE_DIR.to_string(),
                        resource_kind: kind,
                    });
                }
            }
        }
        ProviderKind::Android => {
            for set in &sets {
                for dir in image_resource_children(&set.directory.join("res")) {
                    results.push(DetectedResourcePath {
                        path: dir,
                        module_name: module_root.module_name.clone(),
                        source_set: set.name.clone(),
                        resource_kind: kind.clone(),
                    });
                }
            }
        }
        ProviderKind::Compose => {
            for set in &sets {
                for dir in image_resource_children(&set.directory.join("composeResources")) {
                    results.push(DetectedResourcePath {
                        path: dir,
                        module_name: module_root.module_name.clone(),
                        source_set: set.name.clone(),
                        resource_kind: kind.clone(),
                    });
                }
            }
        }
        ProviderKind::Kmp => {
            for set in &sets {
                let res = set.directory.join(RESOURCES_DIR);
                if is_kmp_source_set(&set.name) && res.is_dir() {
                    results.push(DetectedResourcePath {
                        path: res,
                        module_name: module_root.module_name.clone(),
                        source_set: set.name.clone(),
                        resource_kind: kind.clone(),
                    });
                }
            }
        }
        ProviderKind::Generic => {
            for set in &sets {
                for sub in [RESOURCES_DIR, "assets"] {
                    let dir = set.directory.join(sub);
                    if dir.is_dir() {
                        results.push(DetectedResourcePath {
                            path: dir,
                            module_name: module_root.module_name.clone(),
                            source_set: set.name.clone(),
                            resource_kind: kind.clone(),
                        });
                    }
                }
            }
            // 前端项目常见的 `src/assets`（Vue / React / Vite 等）。
            let src_assets = module_root.directory.join(SRC_DIR).join("assets");
            if src_assets.is_dir() {
                results.push(DetectedResourcePath {
                    path: src_assets,
                    module_name: module_root.module_name.clone(),
                    source_set: SRC_DIR.to_string(),
                    resource_kind: kind.clone(),
                });
            }
            for &name in GENERIC_ROOT_NAMES {
                let dir = module_root.directory.join(name);
                if dir.is_dir() {
                    results.push(DetectedResourcePath {
                        path: dir,
                        module_name: module_root.module_name.clone(),
                        source_set: "project".to_string(),
                        resource_kind: kind.clone(),
                    });
                }
            }
        }
    }

    results
}

struct SourceSetDir {
    name: String,
    directory: PathBuf,
}

fn list_source_sets(module_dir: &Path) -> Vec<SourceSetDir> {
    let src_dir = module_dir.join(SRC_DIR);
    let Ok(read_dir) = std::fs::read_dir(&src_dir) else {
        return Vec::new();
    };
    let mut sets = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_ignored_dir_name(name) {
            continue;
        }
        sets.push(SourceSetDir {
            name: name.to_string(),
            directory: path,
        });
    }
    sets.sort_by(|a, b| a.name.cmp(&b.name));
    sets
}

fn production_source_sets(module_dir: &Path) -> Vec<SourceSetDir> {
    list_source_sets(module_dir)
        .into_iter()
        .filter(|s| !is_test_source_set(&s.name))
        .collect()
}

fn is_test_source_set(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("test")
        || name.contains("Test")
        || LOWERCASE_TEST_SOURCE_SETS.contains(&lower.as_str())
}

fn image_resource_children(res_root: &Path) -> Vec<PathBuf> {
    let Ok(read_dir) = std::fs::read_dir(res_root) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("drawable") || lower.starts_with("mipmap") {
            dirs.push(path);
        }
    }
    dirs.sort();
    dirs
}

fn is_kmp_source_set(name: &str) -> bool {
    name != "main" && (name == "commonMain" || name.ends_with("Main"))
}

fn is_harmony_module(module_dir: &Path, source_sets: &[SourceSetDir]) -> bool {
    source_sets.iter().any(|s| {
        s.directory.join(STAGE_MODULE_DESCRIPTOR).is_file()
            || s.directory.join(FA_MODULE_DESCRIPTOR).is_file()
    }) || (module_dir.join(BUILD_PROFILE).is_file()
        && (module_dir.join(OH_PACKAGE).is_file() || module_dir.join(HVIGOR_SCRIPT).is_file()))
}

/// 将探测结果与自定义目录合并为去重且嵌套收敛后的 `SearchRoot` 列表。
pub fn resolve_search_roots(
    detected: &[DetectedResourcePath],
    custom_dirs: &[PathBuf],
) -> Vec<SearchRoot> {
    let mut roots: Vec<SearchRoot> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for entry in detected {
        let canonical = canonical_clean_path(&entry.path);
        if !canonical.is_dir() {
            continue;
        }
        if !seen.insert(path_key(&canonical)) {
            continue;
        }
        roots.push(SearchRoot {
            directory: canonical,
            origin: RootOrigin::Module,
            module_name: if entry.module_name.is_empty() {
                None
            } else {
                Some(entry.module_name.clone())
            },
            source_set: if entry.source_set.is_empty() {
                None
            } else {
                Some(entry.source_set.clone())
            },
            resource_kind: if entry.resource_kind.is_empty() {
                None
            } else {
                Some(entry.resource_kind.clone())
            },
            recursive: true,
            skip_prefixes: Vec::new(),
        });
    }

    for custom in custom_dirs {
        let canonical = canonical_clean_path(custom);
        if !canonical.is_dir() {
            continue;
        }
        if !seen.insert(path_key(&canonical)) {
            continue;
        }
        roots.push(SearchRoot {
            directory: canonical,
            origin: RootOrigin::Custom,
            module_name: None,
            source_set: None,
            resource_kind: None,
            recursive: true,
            skip_prefixes: Vec::new(),
        });
    }

    apply_nesting_dedupe(roots)
}

fn apply_nesting_dedupe(roots: Vec<SearchRoot>) -> Vec<SearchRoot> {
    let mut kept: Vec<SearchRoot> = Vec::new();
    for root in roots {
        if kept
            .iter()
            .any(|existing| is_strictly_inside(&existing.directory, &root.directory))
        {
            continue;
        }
        kept.retain(|existing| !is_strictly_inside(&root.directory, &existing.directory));
        kept.push(root);
    }
    kept
}

/// 通过最长路径前缀匹配找到某目录所属的模块名（用于参考文件夹模式的同模块排除）。
pub fn find_owning_module_name(
    folder: &Path,
    module_roots: &[ResourceModuleRoot],
) -> Option<String> {
    let canonical_folder = canonical_clean_path(folder);
    module_roots
        .iter()
        .filter(|m| is_same_or_inside(&m.directory, &canonical_folder))
        .max_by_key(|m| path_key(&m.directory).len())
        .map(|m| m.module_name.clone())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::test_util::TempDir;

    use super::*;

    fn mkdir(base: &Path, rel: &str) -> PathBuf {
        let p = base.join(rel);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn touch(base: &Path, rel: &str) -> PathBuf {
        let p = base.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, "{}").unwrap();
        p
    }

    #[test]
    fn detects_android_compose_kmp_harmony_and_excludes_tests_and_deps() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        // Android + Compose + KMP module
        mkdir(root, "app/src/main/res/drawable-xhdpi");
        mkdir(root, "app/src/main/res/mipmap-xxhdpi");
        mkdir(root, "app/src/main/res/values");
        mkdir(root, "app/src/commonMain/composeResources/drawable");
        mkdir(root, "app/src/commonMain/composeResources/font");
        mkdir(root, "app/src/desktopMain/resources/icons");
        mkdir(root, "app/src/androidTest/res/drawable");
        mkdir(root, "app/src/commonTest/composeResources/drawable");

        // Harmony module + AppScope
        touch(root, "entry/src/main/module.json5");
        mkdir(root, "entry/src/main/resources/base/media");
        mkdir(root, "entry/src/ohosTest/resources/rawfile");
        touch(root, "AppScope/app.json5");
        mkdir(root, "AppScope/resources/base/media");

        // Dependency dirs that must be ignored
        touch(root, "oh_modules/vendor/src/main/module.json5");
        mkdir(root, "oh_modules/vendor/src/main/resources/base/media");
        mkdir(root, "node_modules/pkg/assets");

        let detection =
            detect_project_resources(root, ProviderKind::all_ordered(), DEFAULT_DISCOVERY_DEPTH);

        let kinds: HashSet<&str> = detection
            .detected_paths
            .iter()
            .map(|p| p.resource_kind.as_str())
            .collect();
        assert!(kinds.contains("ANDROID"));
        assert!(kinds.contains("COMPOSE"));
        assert!(kinds.contains("KMP"));
        assert!(kinds.contains("HARMONY"));

        assert!(
            !detection
                .detected_paths
                .iter()
                .any(|p| p.path.to_string_lossy().contains("oh_modules"))
        );
        assert!(
            !detection
                .detected_paths
                .iter()
                .any(|p| p.path.to_string_lossy().contains("node_modules"))
        );
        assert!(
            !detection
                .detected_paths
                .iter()
                .any(|p| p.source_set.contains("Test") || p.source_set == "ohosTest")
        );
        assert!(
            !detection
                .detected_paths
                .iter()
                .any(|p| p.path.ends_with("values") || p.path.ends_with("font"))
        );
    }

    #[test]
    fn nesting_dedupe_keeps_outer_root_only() {
        let tmp = TempDir::new().unwrap();
        let outer = mkdir(tmp.path(), "resources");
        let inner = mkdir(tmp.path(), "resources/icons/small");
        let roots = resolve_search_roots(&[], &[inner, outer.clone()]);
        assert_eq!(roots.len(), 1);
        assert_eq!(path_key(&roots[0].directory), path_key(&canonical_clean_path(&outer)));
    }

    #[test]
    fn detects_frontend_src_assets_android_main_assets_and_skips_hidden_dirs() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        // Android src/main/assets
        mkdir(root, "app/src/main/assets/icons");
        // Frontend src/assets
        touch(root, "web/package.json");
        mkdir(root, "web/src/assets/images");
        // Hidden directory should be skipped
        mkdir(root, ".agents/src/main/resources");
        mkdir(root, ".vscode/assets");

        let detection =
            detect_project_resources(root, ProviderKind::all_ordered(), DEFAULT_DISCOVERY_DEPTH);
        let paths: Vec<String> = detection
            .detected_paths
            .iter()
            .map(|p| p.path.to_string_lossy().replace('\\', "/"))
            .collect();

        assert!(paths.iter().any(|p| p.ends_with("app/src/main/assets")));
        assert!(paths.iter().any(|p| p.ends_with("web/src/assets")));
        assert!(!paths.iter().any(|p| p.contains(".agents") || p.contains(".vscode")));
    }
}
