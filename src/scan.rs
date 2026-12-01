use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::decode::vector_xml;
use crate::detect::{canonical_clean_path, ensure_trailing_sep, is_ignored_dir_name, path_key};
use crate::model::{IconFormat, RootOrigin, SearchRoot};

/// 搜索排除规则（规范化路径键）。
#[derive(Debug, Default, Clone)]
pub struct ExclusionSet {
    pub files: HashSet<String>,
    pub dir_prefixes: Vec<String>,
}

impl ExclusionSet {
    pub fn add_file(&mut self, path: &Path) {
        let canonical = canonical_clean_path(path);
        self.files.insert(path_key(&canonical));
    }

    pub fn add_dir(&mut self, path: &Path) {
        let canonical = canonical_clean_path(path);
        let prefix = ensure_trailing_sep(&path_key(&canonical));
        if !self.dir_prefixes.contains(&prefix) {
            self.dir_prefixes.push(prefix);
        }
    }

    pub fn is_dir_excluded(&self, dir_canonical: &Path) -> bool {
        let key = ensure_trailing_sep(&path_key(dir_canonical));
        self.dir_prefixes.iter().any(|p| key.starts_with(p))
    }

    pub fn is_file_excluded(&self, file_canonical: &Path) -> bool {
        let key = path_key(file_canonical);
        if self.files.contains(&key) {
            return true;
        }
        self.dir_prefixes.iter().any(|p| key.starts_with(p))
    }
}

/// 扫描产出的候选文件条目。
#[derive(Debug, Clone)]
pub struct ScannedCandidate {
    pub path: PathBuf,
    pub format: IconFormat,
    pub module_name: Option<String>,
}

/// 扫描结果与告警统计。
#[derive(Debug, Default)]
pub struct ScanResult {
    pub candidates: Vec<ScannedCandidate>,
    pub skipped_dirs: usize,
}

/// 取消信号错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CancelledError;

/// 按 `SearchRoot` 列表遍历候选图片：
/// - 维护已访问目录集合防止 symlink / Windows junction 循环
/// - `skip_ignored_dirs` 开启时，递归向下默认跳过隐藏目录（`.` 开头）及 `build`/`node_modules`/`oh_modules` 等目录（起始根目录本身不受此过滤影响）
/// - 对 `.xml` 执行 2KB 头部 `<vector>` 闸门
/// - 响应取消信号
pub fn scan_roots(
    roots: &[SearchRoot],
    exclusions: &ExclusionSet,
    skip_ignored_dirs: bool,
    cancel: &AtomicBool,
) -> Result<ScanResult, CancelledError> {
    let mut visited_dirs = HashSet::new();
    let mut seen_files = HashSet::new();
    let mut result = ScanResult::default();

    for root in roots {
        if cancel.load(Ordering::Relaxed) {
            return Err(CancelledError);
        }
        let module_name = if root.origin == RootOrigin::Module {
            root.module_name.clone().or_else(|| {
                root.directory
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(ToString::to_string)
            })
        } else {
            None
        };
        walk_root(
            &root.directory,
            root.recursive,
            skip_ignored_dirs,
            &root.skip_prefixes,
            module_name.as_deref(),
            exclusions,
            cancel,
            &mut visited_dirs,
            &mut seen_files,
            &mut result,
        )?;
    }

    // 确定性排序，保证扫描结果与测试行为可复现。
    result
        .candidates
        .sort_by(|a, b| path_key(&a.path).cmp(&path_key(&b.path)));
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn walk_root(
    start: &Path,
    recursive: bool,
    skip_ignored_dirs: bool,
    skip_prefixes: &[String],
    module_name: Option<&str>,
    exclusions: &ExclusionSet,
    cancel: &AtomicBool,
    visited_dirs: &mut HashSet<String>,
    seen_files: &mut HashSet<String>,
    out: &mut ScanResult,
) -> Result<(), CancelledError> {
    let mut stack = vec![start.to_path_buf()];

    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err(CancelledError);
        }
        let canonical_dir = canonical_clean_path(&dir);
        let dir_key = path_key(&canonical_dir);
        if !visited_dirs.insert(dir_key.clone()) {
            continue;
        }
        if exclusions.is_dir_excluded(&canonical_dir) {
            continue;
        }
        if skip_prefixes.iter().any(|p| dir_key.starts_with(p)) {
            continue;
        }

        let entries = match std::fs::read_dir(&canonical_dir) {
            Ok(rd) => rd,
            Err(_) => {
                out.skipped_dirs += 1;
                continue;
            }
        };

        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return Err(CancelledError);
            }
            let child = entry.path();
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };

            let is_dir = if file_type.is_symlink() {
                child.is_dir()
            } else {
                file_type.is_dir()
            };

            if is_dir {
                if recursive {
                    if skip_ignored_dirs
                        && entry
                            .file_name()
                            .to_str()
                            .is_some_and(is_ignored_dir_name)
                    {
                        continue;
                    }
                    stack.push(child);
                }
                continue;
            }

            let Some(format) = IconFormat::from_path(&child) else {
                continue;
            };
            // 父目录已完成规范化；普通文件直接拼接即可，避免 Windows 上逐文件重复执行重解析点查询。
            let canonical_file = if file_type.is_symlink() {
                canonical_clean_path(&child)
            } else {
                canonical_dir.join(entry.file_name())
            };
            if exclusions.is_file_excluded(&canonical_file) {
                continue;
            }
            if !seen_files.insert(path_key(&canonical_file)) {
                continue;
            }
            if format == IconFormat::VectorXml && !vector_xml::is_vector_drawable(&canonical_file) {
                continue;
            }

            out.candidates.push(ScannedCandidate {
                path: canonical_file,
                format,
                module_name: module_name.map(ToString::to_string),
            });
        }
    }

    Ok(())
}

/// 递归收集某个参考文件夹下所有受支持的图片文件。
pub fn collect_reference_images(
    folder: &Path,
    cancel: &AtomicBool,
) -> Result<Vec<PathBuf>, CancelledError> {
    let canonical = canonical_clean_path(folder);
    let root = SearchRoot {
        directory: canonical,
        origin: RootOrigin::Custom,
        module_name: None,
        source_set: None,
        resource_kind: None,
        recursive: true,
        skip_prefixes: Vec::new(),
    };
    let scan = scan_roots(&[root], &ExclusionSet::default(), true, cancel)?;
    Ok(scan.candidates.into_iter().map(|c| c.path).collect())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::test_util::TempDir;

    use super::*;

    #[test]
    fn scanner_filters_non_vector_xml_and_respects_exclusions() {
        let tmp = TempDir::new().unwrap();
        let res = tmp.path().join("drawable");
        fs::create_dir_all(&res).unwrap();

        let png = res.join("ic_ok.png");
        fs::write(&png, b"fake").unwrap();

        let vector_xml = res.join("ic_vec.xml");
        fs::write(
            &vector_xml,
            r#"<vector xmlns:android="http://schemas.android.com/apk/res/android"/>"#,
        )
        .unwrap();

        let selector_xml = res.join("bg_btn.xml");
        fs::write(
            &selector_xml,
            r#"<selector xmlns:android="http://schemas.android.com/apk/res/android"/>"#,
        )
        .unwrap();

        let excluded_png = res.join("ic_self.png");
        fs::write(&excluded_png, b"fake").unwrap();

        // 隐藏子目录与构建子目录默认跳过，开启 include_ignored 后可见
        fs::create_dir_all(res.join(".git")).unwrap();
        fs::write(res.join(".git/hidden.png"), b"fake").unwrap();
        fs::create_dir_all(res.join("build")).unwrap();
        fs::write(res.join("build/generated.png"), b"fake").unwrap();

        let root = SearchRoot {
            directory: canonical_clean_path(&res),
            origin: RootOrigin::Module,
            module_name: Some("app".to_string()),
            source_set: Some("main".to_string()),
            resource_kind: Some("ANDROID".to_string()),
            recursive: true,
            skip_prefixes: Vec::new(),
        };

        let mut exclusions = ExclusionSet::default();
        exclusions.add_file(&excluded_png);

        let cancel = AtomicBool::new(false);
        let scan = scan_roots(&[root.clone()], &exclusions, true, &cancel).unwrap();

        let names: Vec<String> = scan
            .candidates
            .iter()
            .map(|c| c.path.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["ic_ok.png", "ic_vec.xml"]);

        let scan_all = scan_roots(&[root], &exclusions, false, &cancel).unwrap();
        assert_eq!(scan_all.candidates.len(), 4);
    }
}
