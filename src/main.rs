use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use clap::Parser;
use serde::Serialize;

use iconscan::cache::{
    CacheOptimizeResult, CacheStats, FeatureCache, FeatureCacheStore, clear_all, dirs_cache_dir,
    optimize_all, project_cache_dir, resolve_cache_root, stats_all,
};
use iconscan::cli::{CacheAction, CacheTargetArgs, Cli, Command, OutputFormat, RootsArgs, SearchArgs};
use iconscan::detect::{
    ProviderKind, canonical_clean_path, detect_project_resources, find_owning_module_name,
    is_same_or_inside, path_key, resolve_search_roots,
};
use iconscan::engine::{
    QuerySearchOutcome, SearchEngine, SearchError, SearchOptions, SearchStats, default_thread_count,
};
use iconscan::model::{MatchCriteria, MatchItem, SearchRoot};
use iconscan::scan::{ExclusionSet, collect_reference_images};

const EXIT_OK: u8 = 0;
const EXIT_RUNTIME_ERR: u8 = 1;
const EXIT_INVALID_ARGS: u8 = 2;
const EXIT_UNREADABLE_QUERY: u8 = 3;
const EXIT_CANCELLED: u8 = 130;

struct CliError {
    code: u8,
    message: String,
}

impl CliError {
    fn invalid(msg: impl Into<String>) -> Self {
        Self {
            code: EXIT_INVALID_ARGS,
            message: msg.into(),
        }
    }

    fn unreadable(msg: impl Into<String>) -> Self {
        Self {
            code: EXIT_UNREADABLE_QUERY,
            message: msg.into(),
        }
    }

    fn runtime(msg: impl Into<String>) -> Self {
        Self {
            code: EXIT_RUNTIME_ERR,
            message: msg.into(),
        }
    }
}

static GLOBAL_CANCEL: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();

#[cfg(windows)]
fn install_cancel_handler(cancel: Arc<AtomicBool>) {
    let _ = GLOBAL_CANCEL.set(cancel);
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }
    unsafe extern "system" fn handler(_ctrl_type: u32) -> i32 {
        if let Some(flag) = GLOBAL_CANCEL.get() {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            1
        } else {
            0
        }
    }
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(handler), 1);
    }
}

#[cfg(not(windows))]
fn install_cancel_handler(cancel: Arc<AtomicBool>) {
    let _ = GLOBAL_CANCEL.set(cancel);
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let cancel = Arc::new(AtomicBool::new(false));
    install_cancel_handler(Arc::clone(&cancel));

    let result = match cli.command {
        Command::Search(args) => run_search(args, cancel),
        Command::Roots(args) => run_roots(args),
        Command::Cache(args) => run_cache(args.action),
    };

    match result {
        Ok(()) => ExitCode::from(EXIT_OK),
        Err(err) => {
            eprintln!("error: {}", err.message);
            ExitCode::from(err.code)
        }
    }
}

struct ResolvedScope {
    project_root: Option<PathBuf>,
    roots: Vec<SearchRoot>,
    module_roots: Vec<iconscan::detect::ResourceModuleRoot>,
    detected_paths: Vec<iconscan::detect::DetectedResourcePath>,
    cache_scope_dir: PathBuf,
}

fn resolve_scope(
    project: Option<&Path>,
    explicit_dirs: &[PathBuf],
    extra_dirs: &[PathBuf],
    providers_spec: &str,
    max_depth: usize,
    cache_dir_override: Option<&Path>,
) -> Result<ResolvedScope, CliError> {
    let cache_root = resolve_cache_root(cache_dir_override);

    if !explicit_dirs.is_empty() {
        for dir in explicit_dirs {
            if !dir.is_dir() {
                return Err(CliError::invalid(format!(
                    "指定的扫描目录不存在或不是目录：{}",
                    dir.display()
                )));
            }
        }
        let mut all_dirs: Vec<PathBuf> = explicit_dirs.to_vec();
        for extra in extra_dirs {
            if !extra.is_dir() {
                return Err(CliError::invalid(format!(
                    "追加目录不存在或不是目录：{}",
                    extra.display()
                )));
            }
            all_dirs.push(extra.clone());
        }
        let roots = resolve_search_roots(&[], &all_dirs);
        let scope_dir = dirs_cache_dir(&cache_root, &all_dirs);
        return Ok(ResolvedScope {
            project_root: None,
            roots,
            module_roots: Vec::new(),
            detected_paths: Vec::new(),
            cache_scope_dir: scope_dir,
        });
    }

    let project_path = project
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    if !project_path.is_dir() {
        return Err(CliError::invalid(format!(
            "项目根目录不存在或不是目录：{}",
            project_path.display()
        )));
    }
    for extra in extra_dirs {
        if !extra.is_dir() {
            return Err(CliError::invalid(format!(
                "追加目录不存在或不是目录：{}",
                extra.display()
            )));
        }
    }

    let providers = ProviderKind::parse_list(providers_spec).map_err(CliError::invalid)?;
    let detection = detect_project_resources(&project_path, &providers, max_depth);
    let roots = resolve_search_roots(&detection.detected_paths, extra_dirs);
    let scope_dir = project_cache_dir(&cache_root, &detection.project_root);

    Ok(ResolvedScope {
        project_root: Some(detection.project_root),
        roots,
        module_roots: detection.module_roots,
        detected_paths: detection.detected_paths,
        cache_scope_dir: scope_dir,
    })
}

fn run_search(args: SearchArgs, cancel: Arc<AtomicBool>) -> Result<(), CliError> {
    let criteria = MatchCriteria {
        fast_hash: args.fast_hash,
        visual: args.visual,
        gradient: args.gradient,
        edge: args.edge,
        structural: args.structural,
    };
    criteria.validate().map_err(CliError::invalid)?;

    let scope = resolve_scope(
        args.project.as_deref(),
        &args.dirs,
        &args.extra_dirs,
        &args.providers,
        args.max_depth,
        args.cache_dir.as_deref(),
    )?;

    let mut exclusions = ExclusionSet::default();
    for ex in &args.exclude {
        let canonical = canonical_clean_path(ex);
        if canonical.is_dir() {
            exclusions.add_dir(&canonical);
        } else {
            exclusions.add_file(&canonical);
        }
    }

    // 展开所有 --query 参数（支持单图、多图、参考文件夹混用）。
    let mut is_batch = args.query.len() > 1;
    let mut query_files: Vec<PathBuf> = Vec::new();
    let mut seen_queries = std::collections::HashSet::new();

    for raw_q in &args.query {
        if !raw_q.exists() {
            return Err(CliError::invalid(format!(
                "查询路径不存在：{}",
                raw_q.display()
            )));
        }
        let canonical = canonical_clean_path(raw_q);
        if canonical.is_dir() {
            is_batch = true;
            let folder_images = collect_reference_images(&canonical, &cancel).map_err(|_| {
                CliError {
                    code: EXIT_CANCELLED,
                    message: "搜索已取消".to_string(),
                }
            })?;
            if folder_images.is_empty() {
                return Err(CliError::unreadable(format!(
                    "参考文件夹下未找到受支持的图片文件：{}",
                    canonical.display()
                )));
            }
            // 参考文件夹排除：排除文件夹内全部参考图及位于其中的目录。
            exclusions.add_dir(&canonical);
            for img in &folder_images {
                exclusions.add_file(img);
                if seen_queries.insert(path_key(img)) {
                    query_files.push(img.clone());
                }
            }
            // 若参考文件夹位于项目某模块内且未显式关闭同模块排除，则排除该模块的资源目录（语义：去其他模块找重复资源）。
            if !args.include_self_module
                && let Some(owning_module) = find_owning_module_name(&canonical, &scope.module_roots)
            {
                for detected in &scope.detected_paths {
                    if detected.module_name == owning_module
                        || is_same_or_inside(&canonical, &detected.path)
                    {
                        exclusions.add_dir(&detected.path);
                    }
                }
            }
        } else if canonical.is_file() {
            if seen_queries.insert(path_key(&canonical)) {
                query_files.push(canonical);
            }
        } else {
            return Err(CliError::invalid(format!(
                "查询路径既不是普通文件也不是目录：{}",
                canonical.display()
            )));
        }
    }

    if query_files.is_empty() {
        return Err(CliError::unreadable("未提供可解码的查询图片"));
    }

    let cache = if args.no_cache {
        FeatureCache::Disabled
    } else {
        FeatureCache::Disk(FeatureCacheStore::new(scope.cache_scope_dir.clone()))
    };

    let threads = args.threads.unwrap_or_else(default_thread_count);
    if threads == 0 {
        return Err(CliError::invalid("threads 必须大于 0"));
    }

    let engine = SearchEngine::new(cache, cancel);
    let options = SearchOptions {
        criteria,
        max_results: args.max_results,
        threads,
        include_ignored: args.include_ignored,
    };

    let warnings = scope_warnings(&scope);

    let (outcomes, stats) = engine
        .search_queries(&query_files, &scope.roots, &exclusions, &options)
        .map_err(|err| match err {
            SearchError::Cancelled => CliError {
                code: EXIT_CANCELLED,
                message: err.to_string(),
            },
            SearchError::UnreadableQuery(_) => CliError::unreadable(err.to_string()),
            SearchError::ThreadPool(_) => CliError::runtime(err.to_string()),
        })?;

    if !is_batch {
        let single = outcomes.into_iter().next().expect("single outcome");
        match args.format {
            OutputFormat::Json => {
                let payload = SingleSearchJson {
                    mode: "single",
                    project_root: scope
                        .project_root
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned()),
                    roots_count: scope.roots.len(),
                    query: single.query,
                    applied_thresholds: criteria,
                    matches: single.matches,
                    has_more: single.has_more,
                    stats,
                    warnings,
                };
                print_json(&payload)?;
            }
            OutputFormat::Text => {
                print_single_text(&single.query, &single.matches, single.has_more, &stats, &warnings);
            }
        }
    } else {
        match args.format {
            OutputFormat::Json => {
                let payload = BatchSearchJson {
                    mode: "batch",
                    project_root: scope
                        .project_root
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned()),
                    roots_count: scope.roots.len(),
                    applied_thresholds: criteria,
                    groups: outcomes,
                    stats,
                    warnings,
                };
                print_json(&payload)?;
            }
            OutputFormat::Text => {
                for w in &warnings {
                    println!("Warning: {w}");
                }
                for group in &outcomes {
                    print_single_text(&group.query, &group.matches, group.has_more, &stats, &[]);
                }
            }
        }
    }

    Ok(())
}

fn scope_warnings(scope: &ResolvedScope) -> Vec<String> {
    if scope.roots.is_empty() && scope.project_root.is_some() {
        vec![
            "未在项目目录下自动探测到标准图片资源目录；若目标是纯图片文件夹或非标准结构，请改用 --dir <目录>，或运行 ics roots 排查".to_string(),
        ]
    } else {
        Vec::new()
    }
}

fn run_roots(args: RootsArgs) -> Result<(), CliError> {
    let scope = resolve_scope(
        args.project.as_deref(),
        &args.dirs,
        &args.extra_dirs,
        &args.providers,
        args.max_depth,
        args.cache_dir.as_deref(),
    )?;
    let warnings = scope_warnings(&scope);

    match args.format {
        OutputFormat::Json => {
            let payload = RootsJson {
                project_root: scope
                    .project_root
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
                cache_dir: scope.cache_scope_dir.to_string_lossy().into_owned(),
                roots: scope
                    .roots
                    .iter()
                    .map(|r| RootJsonItem {
                        path: r.directory.to_string_lossy().into_owned(),
                        origin: r.origin,
                        module: r.module_name.clone(),
                        source_set: r.source_set.clone(),
                        resource_kind: r.resource_kind.clone(),
                    })
                    .collect(),
                warnings,
            };
            print_json(&payload)?;
        }
        OutputFormat::Text => {
            if let Some(root) = &scope.project_root {
                println!("Project: {}", root.display());
            }
            println!("Cache:   {}", scope.cache_scope_dir.display());
            println!("Roots ({}):", scope.roots.len());
            for r in &scope.roots {
                let tag = r
                    .resource_kind
                    .as_deref()
                    .unwrap_or("CUSTOM");
                let module = r.module_name.as_deref().unwrap_or("-");
                println!("  [{tag}] ({module}) {}", r.directory.display());
            }
            for w in &warnings {
                println!("Warning: {w}");
            }
        }
    }
    Ok(())
}

fn run_cache(action: CacheAction) -> Result<(), CliError> {
    match action {
        CacheAction::Stats(target) => {
            let (scope_label, dir, is_all) = resolve_cache_target(&target)?;
            let stats = if is_all {
                stats_all(&dir)
            } else {
                FeatureCacheStore::new(dir.clone()).stats()
            };
            emit_cache_stats("stats", &scope_label, &dir, stats, target.format)
        }
        CacheAction::Clear(target) => {
            let (scope_label, dir, is_all) = resolve_cache_target(&target)?;
            let cleared = if is_all {
                clear_all(&dir)
            } else {
                FeatureCacheStore::new(dir.clone()).clear()
            };
            emit_cache_stats("clear", &scope_label, &dir, cleared, target.format)
        }
        CacheAction::Optimize(target) => {
            let (scope_label, dir, is_all) = resolve_cache_target(&target)?;
            let opt = if is_all {
                optimize_all(&dir)
            } else {
                FeatureCacheStore::new(dir.clone()).optimize()
            };
            match target.format {
                OutputFormat::Json => {
                    let payload = CacheOptimizeJson {
                        action: "optimize",
                        scope: scope_label,
                        cache_dir: dir.to_string_lossy().into_owned(),
                        result: opt,
                    };
                    print_json(&payload)
                }
                OutputFormat::Text => {
                    println!(
                        "Cache optimize ({}): scanned={}, removed={}, reclaimed={} bytes [{}]",
                        scope_label,
                        opt.scanned_entries,
                        opt.removed_entries,
                        opt.reclaimed_bytes,
                        dir.display()
                    );
                    Ok(())
                }
            }
        }
    }
}

fn resolve_cache_target(target: &CacheTargetArgs) -> Result<(String, PathBuf, bool), CliError> {
    let cache_root = resolve_cache_root(target.cache_dir.as_deref());
    if target.all {
        return Ok(("all".to_string(), cache_root, true));
    }
    if !target.dirs.is_empty() {
        let dir = dirs_cache_dir(&cache_root, &target.dirs);
        return Ok(("dirs".to_string(), dir, false));
    }
    let project = target
        .project
        .clone()
        .unwrap_or_else(|| PathBuf::from("."));
    let canonical = canonical_clean_path(&project);
    let dir = project_cache_dir(&cache_root, &canonical);
    Ok(("project".to_string(), dir, false))
}

fn emit_cache_stats(
    action: &'static str,
    scope: &str,
    dir: &Path,
    stats: CacheStats,
    format: OutputFormat,
) -> Result<(), CliError> {
    match format {
        OutputFormat::Json => {
            let payload = CacheStatsJson {
                action,
                scope: scope.to_string(),
                cache_dir: dir.to_string_lossy().into_owned(),
                entry_count: stats.entry_count,
                total_bytes: stats.total_bytes,
            };
            print_json(&payload)
        }
        OutputFormat::Text => {
            println!(
                "Cache {action} ({scope}): entries={}, bytes={} [{}]",
                stats.entry_count,
                stats.total_bytes,
                dir.display()
            );
            Ok(())
        }
    }
}

fn print_single_text(
    query: &str,
    matches: &[MatchItem],
    has_more: bool,
    stats: &SearchStats,
    warnings: &[String],
) {
    for w in warnings {
        println!("Warning: {w}");
    }
    println!("Query: {query}");
    if matches.is_empty() {
        println!("  (no matches)");
    } else {
        for m in matches {
            println!(
                "  {:.4}  {}  [fast={:.4} vis={:.4} grad={:.4} edge={:.4} str={:.4}]",
                m.similarity,
                m.path,
                m.scores.fast_hash,
                m.scores.visual,
                m.scores.gradient,
                m.scores.edge,
                m.scores.structural
            );
        }
    }
    if has_more {
        println!("  ... (more matches available; increase --max-results)");
    }
    println!(
        "  stats: scanned={}, decoded_fast={}, cache_hits_fast={}, cache_hits_precise={}",
        stats.scanned_files,
        stats.decoded_fast,
        stats.cache_hits_fast,
        stats.cache_hits_precise
    );
}

fn print_json<T: Serialize>(value: &T) -> Result<(), CliError> {
    let text = serde_json::to_string(value).map_err(|e| CliError::runtime(e.to_string()))?;
    println!("{text}");
    Ok(())
}

#[derive(Serialize)]
struct SingleSearchJson {
    mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_root: Option<String>,
    roots_count: usize,
    query: String,
    applied_thresholds: MatchCriteria,
    matches: Vec<MatchItem>,
    has_more: bool,
    stats: SearchStats,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct BatchSearchJson {
    mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_root: Option<String>,
    roots_count: usize,
    applied_thresholds: MatchCriteria,
    groups: Vec<QuerySearchOutcome>,
    stats: SearchStats,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct RootsJson {
    #[serde(skip_serializing_if = "Option::is_none")]
    project_root: Option<String>,
    cache_dir: String,
    roots: Vec<RootJsonItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct RootJsonItem {
    path: String,
    origin: iconscan::model::RootOrigin,
    #[serde(skip_serializing_if = "Option::is_none")]
    module: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_set: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resource_kind: Option<String>,
}

#[derive(Serialize)]
struct CacheStatsJson {
    action: &'static str,
    scope: String,
    cache_dir: String,
    entry_count: usize,
    total_bytes: u64,
}

#[derive(Serialize)]
struct CacheOptimizeJson {
    action: &'static str,
    scope: String,
    cache_dir: String,
    result: CacheOptimizeResult,
}
