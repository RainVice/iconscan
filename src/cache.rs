use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::detect::{canonical_clean_path, path_key};
use crate::model::{BinaryHash, FastFeatures, NormalizedIcon};

const CACHE_MAGIC: u32 = 0x4943_5343; // "ICSC"
const CACHE_FORMAT_VERSION: u32 = 1;
const MAX_HASH_BITS: usize = 4096;
const MAX_NORMALIZED_SIZE: usize = 512;
const MAX_STRING_BYTES: usize = 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: u64 = 4 * 1024 * 1024;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 缓存统计信息。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CacheStats {
    pub entry_count: usize,
    pub total_bytes: u64,
}

/// 缓存优化结果。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CacheOptimizeResult {
    pub scanned_entries: usize,
    pub removed_entries: usize,
    pub reclaimed_bytes: u64,
}

/// 缓存读取结果（带是否命中标识）。
#[derive(Debug, Clone)]
pub struct CachedValue<T> {
    pub value: T,
    pub from_cache: bool,
}

/// 返回默认缓存根目录：位于系统临时目录下（Windows: `%TEMP%\ics-cache`），
/// 避免 CLI 删除后在系统用户数据目录长期残留孤儿缓存。
pub fn default_cache_root() -> PathBuf {
    std::env::temp_dir().join("ics-cache")
}

/// 按 `--cache-dir` > `ICS_CACHE_DIR` > OS 默认路径解析缓存根。
pub fn resolve_cache_root(cli_override: Option<&Path>) -> PathBuf {
    if let Some(dir) = cli_override {
        return canonical_clean_path(dir);
    }
    if let Ok(env_dir) = std::env::var("ICS_CACHE_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return canonical_clean_path(Path::new(trimmed));
        }
    }
    default_cache_root()
}

/// 全局共享特征缓存目录：缓存键已包含文件规范路径、大小、时间戳与系统文件标识，
/// 跨 `--project` / `--dir` 及目录列表微调均可安全复用，避免增删单个目录导致全项目缓存失效。
pub fn shared_cache_dir(cache_root: &Path) -> PathBuf {
    cache_root.join("shared")
}

/// 为项目根目录生成稳定标识（`p_<sha256前12位>`）。
pub fn project_scope_id(project_root: &Path) -> String {
    let canonical = canonical_clean_path(project_root);
    let key = path_key(&canonical);
    format!("p_{}", &sha256_hex(key.as_bytes())[..12])
}

/// 为显式 `--dir` 集合生成稳定标识（`d_<sha256前12位>`）。
pub fn dirs_scope_id(dirs: &[PathBuf]) -> String {
    let mut keys: Vec<String> = dirs
        .iter()
        .map(|d| path_key(&canonical_clean_path(d)))
        .collect();
    keys.sort();
    keys.dedup();
    let joined = keys.join("\0");
    format!("d_{}", &sha256_hex(joined.as_bytes())[..12])
}

/// 返回项目模式使用的缓存目录（统一落入共享特征缓存，实现跨入口复用）。
pub fn project_cache_dir(cache_root: &Path, _project_root: &Path) -> PathBuf {
    shared_cache_dir(cache_root)
}

/// 返回显式目录模式使用的缓存目录（统一落入共享特征缓存，增删目录不触发整库失效）。
pub fn dirs_cache_dir(cache_root: &Path, _dirs: &[PathBuf]) -> PathBuf {
    shared_cache_dir(cache_root)
}

/// 特征缓存抽象：支持磁盘缓存与 `--no-cache` 透传模式。
#[derive(Debug, Clone)]
pub enum FeatureCache {
    Disk(FeatureCacheStore),
    Disabled,
}

impl FeatureCache {
    pub fn get_or_compute_fast<F>(&self, file: &Path, producer: F) -> Option<CachedValue<FastFeatures>>
    where
        F: FnOnce() -> Option<FastFeatures>,
    {
        match self {
            FeatureCache::Disk(store) => store.get_or_compute_fast(file, producer),
            FeatureCache::Disabled => producer().map(|value| CachedValue {
                value,
                from_cache: false,
            }),
        }
    }

    /// 供已持有规范化路径的扫描引擎调用，避免 Windows 上逐文件重复执行 canonicalize。
    pub fn get_or_compute_fast_canonical<F>(
        &self,
        canonical_file: &Path,
        producer: F,
    ) -> Option<CachedValue<FastFeatures>>
    where
        F: FnOnce() -> Option<FastFeatures>,
    {
        match self {
            FeatureCache::Disk(store) => store.get_or_compute_fast_canonical(canonical_file, producer),
            FeatureCache::Disabled => producer().map(|value| CachedValue {
                value,
                from_cache: false,
            }),
        }
    }

    pub fn get_or_compute_precise<F>(
        &self,
        file: &Path,
        producer: F,
    ) -> Option<CachedValue<NormalizedIcon>>
    where
        F: FnOnce() -> Option<NormalizedIcon>,
    {
        match self {
            FeatureCache::Disk(store) => store.get_or_compute_precise(file, producer),
            FeatureCache::Disabled => producer().map(|value| CachedValue {
                value,
                from_cache: false,
            }),
        }
    }

    /// 供已持有规范化路径的扫描引擎调用，避免 Windows 上逐文件重复执行 canonicalize。
    pub fn get_or_compute_precise_canonical<F>(
        &self,
        canonical_file: &Path,
        producer: F,
    ) -> Option<CachedValue<NormalizedIcon>>
    where
        F: FnOnce() -> Option<NormalizedIcon>,
    {
        match self {
            FeatureCache::Disk(store) => {
                store.get_or_compute_precise_canonical(canonical_file, producer)
            }
            FeatureCache::Disabled => producer().map(|value| CachedValue {
                value,
                from_cache: false,
            }),
        }
    }
}

/// 磁盘特征缓存存储实现：使用整块内存缓冲 + 快速 GZIP（level 1），避免逐像素小块 I/O。
#[derive(Debug, Clone)]
pub struct FeatureCacheStore {
    root: PathBuf,
}

impl FeatureCacheStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn get_or_compute_fast<F>(
        &self,
        file: &Path,
        producer: F,
    ) -> Option<CachedValue<FastFeatures>>
    where
        F: FnOnce() -> Option<FastFeatures>,
    {
        let canonical = canonical_clean_path(file);
        self.get_or_compute_fast_canonical(&canonical, producer)
    }

    pub fn get_or_compute_fast_canonical<F>(
        &self,
        canonical_file: &Path,
        producer: F,
    ) -> Option<CachedValue<FastFeatures>>
    where
        F: FnOnce() -> Option<FastFeatures>,
    {
        self.get_or_compute(
            canonical_file,
            CacheFeatureKind::Fast,
            read_fast_features,
            write_fast_features,
            producer,
        )
    }

    pub fn get_or_compute_precise<F>(
        &self,
        file: &Path,
        producer: F,
    ) -> Option<CachedValue<NormalizedIcon>>
    where
        F: FnOnce() -> Option<NormalizedIcon>,
    {
        let canonical = canonical_clean_path(file);
        self.get_or_compute_precise_canonical(&canonical, producer)
    }

    pub fn get_or_compute_precise_canonical<F>(
        &self,
        canonical_file: &Path,
        producer: F,
    ) -> Option<CachedValue<NormalizedIcon>>
    where
        F: FnOnce() -> Option<NormalizedIcon>,
    {
        self.get_or_compute(
            canonical_file,
            CacheFeatureKind::Precise,
            read_normalized_icon,
            write_normalized_icon,
            producer,
        )
    }

    pub fn stats(&self) -> CacheStats {
        stats_dir(&self.root)
    }

    pub fn clear(&self) -> CacheStats {
        let _lock = acquire_exclusive_lock(&self.root);
        let before = stats_dir(&self.root);
        remove_cache_files(&self.root);
        before
    }

    pub fn optimize(&self) -> CacheOptimizeResult {
        let _lock = acquire_exclusive_lock(&self.root);
        optimize_dir(&self.root, &self.root)
    }

    fn get_or_compute<T, R, W, F>(
        &self,
        canonical: &Path,
        kind: CacheFeatureKind,
        reader: R,
        writer: W,
        producer: F,
    ) -> Option<CachedValue<T>>
    where
        R: Fn(&mut ByteCursor<'_>) -> Option<T>,
        W: Fn(&mut Vec<u8>, &T),
        F: FnOnce() -> Option<T>,
    {
        let identity = CacheFileIdentity::capture_resolved(canonical)?;
        if let Some(cached) = self.load(&identity, kind, &reader) {
            return Some(CachedValue {
                value: cached,
                from_cache: true,
            });
        }

        let produced = producer()?;
        if CacheFileIdentity::capture_resolved(canonical).as_ref() == Some(&identity) {
            self.store(&identity, kind, &produced, &writer);
        }
        Some(CachedValue {
            value: produced,
            from_cache: false,
        })
    }

    fn load<T, R>(
        &self,
        identity: &CacheFileIdentity,
        kind: CacheFeatureKind,
        reader: &R,
    ) -> Option<T>
    where
        R: Fn(&mut ByteCursor<'_>) -> Option<T>,
    {
        let path = entry_path(&self.root, identity, kind);
        let compressed = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(_) => return None,
        };
        let parsed = decode_entry_bytes(&compressed, kind, identity, reader);
        if parsed.is_none() {
            let _ = fs::remove_file(&path);
        }
        parsed
    }

    fn store<T, W>(
        &self,
        identity: &CacheFileIdentity,
        kind: CacheFeatureKind,
        value: &T,
        writer: &W,
    ) where
        W: Fn(&mut Vec<u8>, &T),
    {
        let target = entry_path(&self.root, identity, kind);
        let Some(parent) = target.parent() else {
            return;
        };

        let initial_cap = match kind {
            CacheFeatureKind::Fast => 512,
            CacheFeatureKind::Precise => 136 * 1024,
        };
        let mut raw = Vec::with_capacity(initial_cap);
        if !write_header(
            &mut raw,
            &CacheEntryHeader {
                kind,
                identity: identity.clone(),
            },
        ) {
            return;
        }
        writer(&mut raw, value);

        let compressed = match compress_fast(&raw) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };

        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(
            "{}.{}.{}.tmp",
            target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("entry"),
            std::process::id(),
            seq
        );
        let tmp_path = parent.join(tmp_name);

        let file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(f) => f,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                if fs::create_dir_all(parent).is_err() {
                    return;
                }
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&tmp_path)
                {
                    Ok(f) => f,
                    Err(_) => return,
                }
            }
            Err(_) => return,
        };

        let mut file = file;
        let write_ok = file.write_all(&compressed).is_ok();
        drop(file);

        if write_ok {
            if fs::rename(&tmp_path, &target).is_err() {
                let _ = fs::remove_file(&tmp_path);
            }
        } else {
            let _ = fs::remove_file(&tmp_path);
        }
    }
}

fn compress_fast(raw: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(raw.len() / 4 + 64), Compression::fast());
    encoder.write_all(raw)?;
    encoder.finish()
}

fn decompress_bounded(compressed: &[u8]) -> Option<Vec<u8>> {
    let mut raw = Vec::with_capacity(compressed.len().saturating_mul(4).min(256 * 1024));
    let mut decoder = GzDecoder::new(compressed).take(MAX_DECOMPRESSED_BYTES + 1);
    decoder.read_to_end(&mut raw).ok()?;
    if raw.len() as u64 > MAX_DECOMPRESSED_BYTES {
        return None;
    }
    Some(raw)
}

fn decode_entry_bytes<T, R>(
    compressed: &[u8],
    expected_kind: CacheFeatureKind,
    expected_identity: &CacheFileIdentity,
    reader: &R,
) -> Option<T>
where
    R: Fn(&mut ByteCursor<'_>) -> Option<T>,
{
    let raw = decompress_bounded(compressed)?;
    let mut cursor = ByteCursor::new(&raw);
    let header = read_header(&mut cursor)?;
    if header.kind != expected_kind || header.identity != *expected_identity {
        return None;
    }
    let value = reader(&mut cursor)?;
    if cursor.remaining() != 0 {
        return None;
    }
    Some(value)
}

/// 统计整个缓存根目录下的全部作用域缓存。
pub fn stats_all(cache_root: &Path) -> CacheStats {
    stats_dir(cache_root)
}

/// 清空整个缓存根目录下的全部作用域缓存。
pub fn clear_all(cache_root: &Path) -> CacheStats {
    let _lock = acquire_exclusive_lock(cache_root);
    let before = stats_dir(cache_root);
    remove_cache_files(cache_root);
    before
}

/// 优化整个缓存根目录下的全部作用域缓存（含共享目录与旧版 `projects/`、`scopes/` 残留）。
pub fn optimize_all(cache_root: &Path) -> CacheOptimizeResult {
    let _lock = acquire_exclusive_lock(cache_root);
    let mut total = CacheOptimizeResult::default();

    let shared = shared_cache_dir(cache_root);
    if shared.is_dir() {
        let part = optimize_dir(&shared, &shared);
        total.scanned_entries += part.scanned_entries;
        total.removed_entries += part.removed_entries;
        total.reclaimed_bytes += part.reclaimed_bytes;
        let _ = fs::remove_dir(&shared);
    }

    for group in ["projects", "scopes"] {
        let group_dir = cache_root.join(group);
        let Ok(entries) = fs::read_dir(&group_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let scope_root = entry.path();
            if !scope_root.is_dir() {
                continue;
            }
            let part = optimize_dir(&scope_root, &scope_root);
            total.scanned_entries += part.scanned_entries;
            total.removed_entries += part.removed_entries;
            total.reclaimed_bytes += part.reclaimed_bytes;
            let _ = fs::remove_dir(&scope_root);
        }
        let _ = fs::remove_dir(&group_dir);
    }
    total
}

fn acquire_exclusive_lock(dir: &Path) -> Option<File> {
    fs::create_dir_all(dir).ok()?;
    let lock_path = dir.join(".cache.lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(lock_path)
        .ok()?;
    let _ = file.lock();
    Some(file)
}

fn stats_dir(dir: &Path) -> CacheStats {
    let mut stats = CacheStats::default();
    for file in collect_feature_files(dir) {
        stats.entry_count += 1;
        stats.total_bytes += fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
    }
    stats
}

fn remove_cache_files(dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.file_name().and_then(|n| n.to_str()) == Some(".cache.lock") {
            continue;
        }
        if path.is_dir() {
            let _ = fs::remove_dir_all(&path);
        } else {
            let _ = fs::remove_file(&path);
        }
    }
}

fn optimize_dir(scope_root: &Path, scan_root: &Path) -> CacheOptimizeResult {
    if !scan_root.is_dir() {
        return CacheOptimizeResult::default();
    }
    let mut result = CacheOptimizeResult::default();
    for cache_file in collect_feature_files(scan_root) {
        result.scanned_entries += 1;
        let bytes = fs::metadata(&cache_file).map(|m| m.len()).unwrap_or(0);
        if !is_valid_cache_entry(scope_root, &cache_file) && fs::remove_file(&cache_file).is_ok() {
            result.removed_entries += 1;
            result.reclaimed_bytes += bytes;
        }
    }
    remove_empty_subdirs(scan_root);
    result
}

fn is_valid_cache_entry(scope_root: &Path, cache_file: &Path) -> bool {
    let Ok(compressed) = fs::read(cache_file) else {
        return false;
    };
    let Some(raw) = decompress_bounded(&compressed) else {
        return false;
    };
    let mut cursor = ByteCursor::new(&raw);
    let Some(header) = read_header(&mut cursor) else {
        return false;
    };
    let expected = entry_path(scope_root, &header.identity, header.kind);
    if path_key(&canonical_clean_path(&expected)) != path_key(&canonical_clean_path(cache_file)) {
        return false;
    }
    let source_path = Path::new(&header.identity.normalized_path);
    if CacheFileIdentity::capture(source_path).as_ref() != Some(&header.identity) {
        return false;
    }
    let payload_ok = match header.kind {
        CacheFeatureKind::Fast => read_fast_features(&mut cursor).is_some(),
        CacheFeatureKind::Precise => read_normalized_icon(&mut cursor).is_some(),
    };
    payload_ok && cursor.remaining() == 0
}

fn collect_feature_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if !root.is_dir() {
        return files;
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".feature.gz"))
            {
                files.push(path);
            }
        }
    }
    files
}

fn remove_empty_subdirs(root: &Path) {
    let mut dirs = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path.clone());
                stack.push(path);
            }
        }
    }
    dirs.sort_by_key(|d| std::cmp::Reverse(d.as_os_str().len()));
    for dir in dirs {
        let _ = fs::remove_dir(&dir);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheFeatureKind {
    Fast = 1,
    Precise = 2,
}

impl CacheFeatureKind {
    fn from_id(id: u8) -> Option<Self> {
        match id {
            1 => Some(Self::Fast),
            2 => Some(Self::Precise),
            _ => None,
        }
    }

    fn dir_name(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Precise => "precise",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheEntryHeader {
    kind: CacheFeatureKind,
    identity: CacheFileIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheFileIdentity {
    normalized_path: String,
    file_size: u64,
    last_modified_nanos: u128,
    creation_time_nanos: u128,
    file_key: String,
}

impl CacheFileIdentity {
    fn capture(file: &Path) -> Option<Self> {
        let canonical = canonical_clean_path(file);
        Self::capture_resolved(&canonical)
    }

    fn capture_resolved(canonical: &Path) -> Option<Self> {
        let meta = fs::metadata(canonical).ok()?;
        if !meta.is_file() {
            return None;
        }
        let last_modified_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let creation_time_nanos = meta
            .created()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let file_key = platform_file_key(&meta);

        Some(Self {
            normalized_path: canonical.to_string_lossy().into_owned(),
            file_size: meta.len(),
            last_modified_nanos,
            creation_time_nanos,
            file_key,
        })
    }
}

#[cfg(windows)]
fn platform_file_key(meta: &fs::Metadata) -> String {
    use std::os::windows::fs::MetadataExt;
    format!(
        "win:{}:{}:{}",
        meta.file_attributes(),
        meta.creation_time(),
        meta.last_write_time()
    )
}

#[cfg(unix)]
fn platform_file_key(meta: &fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!("unix:{}:{}", meta.dev(), meta.ino())
}

#[cfg(all(not(windows), not(unix)))]
fn platform_file_key(_meta: &fs::Metadata) -> String {
    String::new()
}

fn entry_path(root: &Path, identity: &CacheFileIdentity, kind: CacheFeatureKind) -> PathBuf {
    let key = cache_key(identity, kind);
    root.join(format!("features-v{CACHE_FORMAT_VERSION}"))
        .join(kind.dir_name())
        .join(format!("{key}.feature.gz"))
}

fn cache_key(identity: &CacheFileIdentity, kind: CacheFeatureKind) -> String {
    let raw = format!(
        "{CACHE_FORMAT_VERSION}\0{}\0{}\0{}\0{}\0{}\0{}",
        kind as u8,
        identity.normalized_path,
        identity.file_size,
        identity.last_modified_nanos,
        identity.creation_time_nanos,
        identity.file_key
    );
    sha256_hex(raw.as_bytes())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

struct ByteCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        if end > self.data.len() {
            return None;
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Some(slice)
    }

    fn read_u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn read_u32(&mut self) -> Option<u32> {
        let b = self.take(4)?;
        Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Option<u64> {
        let b = self.take(8)?;
        Some(u64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_u128(&mut self) -> Option<u128> {
        let b = self.take(16)?;
        Some(u128::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12],
            b[13], b[14], b[15],
        ]))
    }

    fn read_string(&mut self) -> Option<String> {
        let len = self.read_u32()? as usize;
        if len > MAX_STRING_BYTES {
            return None;
        }
        let slice = self.take(len)?;
        std::str::from_utf8(slice).ok().map(ToString::to_string)
    }
}

#[inline]
fn push_u8(buf: &mut Vec<u8>, v: u8) {
    buf.push(v);
}

#[inline]
fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_be_bytes());
}

#[inline]
fn push_u64(buf: &mut Vec<u8>, v: u64) {
    buf.extend_from_slice(&v.to_be_bytes());
}

#[inline]
fn push_u128(buf: &mut Vec<u8>, v: u128) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn push_string(buf: &mut Vec<u8>, s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() > MAX_STRING_BYTES {
        return false;
    }
    push_u32(buf, bytes.len() as u32);
    buf.extend_from_slice(bytes);
    true
}

fn write_header(buf: &mut Vec<u8>, header: &CacheEntryHeader) -> bool {
    push_u32(buf, CACHE_MAGIC);
    push_u32(buf, CACHE_FORMAT_VERSION);
    push_u8(buf, header.kind as u8);
    if !push_string(buf, &header.identity.normalized_path) {
        return false;
    }
    push_u64(buf, header.identity.file_size);
    push_u128(buf, header.identity.last_modified_nanos);
    push_u128(buf, header.identity.creation_time_nanos);
    push_string(buf, &header.identity.file_key)
}

fn read_header(cursor: &mut ByteCursor<'_>) -> Option<CacheEntryHeader> {
    if cursor.read_u32()? != CACHE_MAGIC {
        return None;
    }
    if cursor.read_u32()? != CACHE_FORMAT_VERSION {
        return None;
    }
    let kind = CacheFeatureKind::from_id(cursor.read_u8()?)?;
    let identity = CacheFileIdentity {
        normalized_path: cursor.read_string()?,
        file_size: cursor.read_u64()?,
        last_modified_nanos: cursor.read_u128()?,
        creation_time_nanos: cursor.read_u128()?,
        file_key: cursor.read_string()?,
    };
    Some(CacheEntryHeader { kind, identity })
}

fn write_hash(buf: &mut Vec<u8>, hash: &BinaryHash) {
    push_u32(buf, hash.bit_resolution() as u32);
    push_u32(buf, hash.words().len() as u32);
    for &word in hash.words() {
        push_u64(buf, word);
    }
}

fn read_hash(cursor: &mut ByteCursor<'_>) -> Option<BinaryHash> {
    let bits = cursor.read_u32()? as usize;
    if bits == 0 || bits > MAX_HASH_BITS {
        return None;
    }
    let expected_words = bits.div_ceil(64);
    let word_count = cursor.read_u32()? as usize;
    if word_count != expected_words {
        return None;
    }
    let mut words = Vec::with_capacity(word_count);
    for _ in 0..word_count {
        words.push(cursor.read_u64()?);
    }
    BinaryHash::from_words(words, bits)
}

fn write_fast_features(buf: &mut Vec<u8>, f: &FastFeatures) {
    push_u32(buf, f.width);
    push_u32(buf, f.height);
    write_hash(buf, &f.light_perceptual_hash);
    write_hash(buf, &f.dark_perceptual_hash);
    write_hash(buf, &f.structure_perceptual_hash);
    write_hash(buf, &f.structure_difference_hash);
}

fn read_fast_features(cursor: &mut ByteCursor<'_>) -> Option<FastFeatures> {
    let width = cursor.read_u32()?;
    let height = cursor.read_u32()?;
    if width == 0 || height == 0 {
        return None;
    }
    Some(FastFeatures {
        light_perceptual_hash: read_hash(cursor)?,
        dark_perceptual_hash: read_hash(cursor)?,
        structure_perceptual_hash: read_hash(cursor)?,
        structure_difference_hash: read_hash(cursor)?,
        width,
        height,
    })
}

fn write_normalized_icon(buf: &mut Vec<u8>, icon: &NormalizedIcon) {
    push_u32(buf, icon.size as u32);
    push_u32(buf, icon.source_width);
    push_u32(buf, icon.source_height);
    buf.reserve(icon.rgba.len() * 4 + icon.light_luma.len() * 4);
    for &px in &icon.rgba {
        buf.extend_from_slice(&px.to_be_bytes());
    }
    buf.extend_from_slice(&icon.light_luma);
    buf.extend_from_slice(&icon.dark_luma);
    buf.extend_from_slice(&icon.structure);
    buf.extend_from_slice(&icon.alpha_mask);
}

fn read_normalized_icon(cursor: &mut ByteCursor<'_>) -> Option<NormalizedIcon> {
    let size = cursor.read_u32()? as usize;
    if size == 0 || size > MAX_NORMALIZED_SIZE {
        return None;
    }
    let source_width = cursor.read_u32()?;
    let source_height = cursor.read_u32()?;
    if source_width == 0 || source_height == 0 {
        return None;
    }
    let pixel_count = size.checked_mul(size)?;
    let rgba_bytes = cursor.take(pixel_count.checked_mul(4)?)?;
    let mut rgba = Vec::with_capacity(pixel_count);
    for chunk in rgba_bytes.chunks_exact(4) {
        rgba.push(u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    let light_luma = cursor.take(pixel_count)?.to_vec();
    let dark_luma = cursor.take(pixel_count)?.to_vec();
    let structure = cursor.take(pixel_count)?.to_vec();
    let alpha_mask = cursor.take(pixel_count)?.to_vec();

    Some(NormalizedIcon {
        rgba,
        light_luma,
        dark_luma,
        structure,
        alpha_mask,
        size,
        source_width,
        source_height,
    })
}

#[cfg(test)]
mod tests {
    use crate::test_util::TempDir;

    use super::*;

    fn sample_fast() -> FastFeatures {
        let h = BinaryHash::from_bits(&[true, false, true, true, false, false, true, false]);
        FastFeatures {
            light_perceptual_hash: h.clone(),
            dark_perceptual_hash: h.clone(),
            structure_perceptual_hash: h.clone(),
            structure_difference_hash: h,
            width: 48,
            height: 48,
        }
    }

    fn sample_precise() -> NormalizedIcon {
        NormalizedIcon {
            rgba: vec![0xFF112233; 16],
            light_luma: vec![120; 16],
            dark_luma: vec![80; 16],
            structure: vec![15; 16],
            alpha_mask: vec![1; 16],
            size: 4,
            source_width: 48,
            source_height: 48,
        }
    }

    #[test]
    fn roundtrip_invalidation_optimize_and_clear() {
        let tmp = TempDir::new().unwrap();
        let cache_dir = tmp.path().join("cache");
        let img_file = tmp.path().join("icon.png");
        fs::write(&img_file, b"v1-data").unwrap();

        let store = FeatureCacheStore::new(cache_dir);

        // 首次未命中
        let mut produced = 0;
        let first = store
            .get_or_compute_fast(&img_file, || {
                produced += 1;
                Some(sample_fast())
            })
            .unwrap();
        assert!(!first.from_cache);
        assert_eq!(produced, 1);

        // 第二次命中
        let second = store
            .get_or_compute_fast(&img_file, || {
                produced += 1;
                Some(sample_fast())
            })
            .unwrap();
        assert!(second.from_cache);
        assert_eq!(produced, 1);
        assert_eq!(second.value, sample_fast());

        // Precise 读写命中
        let p1 = store
            .get_or_compute_precise(&img_file, || Some(sample_precise()))
            .unwrap();
        assert!(!p1.from_cache);
        let p2 = store
            .get_or_compute_precise(&img_file, || panic!("should hit cache"))
            .unwrap();
        assert!(p2.from_cache);
        assert_eq!(p2.value, sample_precise());
        assert_eq!(store.stats().entry_count, 2);

        // 文件变更后自动失效并触发重算
        fs::write(&img_file, b"v2-longer-content").unwrap();
        let third = store
            .get_or_compute_fast(&img_file, || {
                produced += 1;
                Some(sample_fast())
            })
            .unwrap();
        assert!(!third.from_cache);
        assert_eq!(produced, 2);
        assert_eq!(store.stats().entry_count, 3);

        // optimize 清理旧失效条目（旧 fast + 旧 precise）
        let opt = store.optimize();
        assert_eq!(opt.scanned_entries, 3);
        assert_eq!(opt.removed_entries, 2);
        assert_eq!(store.stats().entry_count, 1);

        // 删除源文件后 optimize 清空全部失效项
        fs::remove_file(&img_file).unwrap();
        let opt2 = store.optimize();
        assert_eq!(opt2.removed_entries, 1);
        assert_eq!(store.stats().entry_count, 0);

        // clear 测试
        fs::write(&img_file, b"v3").unwrap();
        let _ = store.get_or_compute_fast(&img_file, || Some(sample_fast()));
        let cleared = store.clear();
        assert_eq!(cleared.entry_count, 1);
        assert_eq!(store.stats().entry_count, 0);
    }

    #[test]
    fn default_cache_root_lives_inside_system_temp_dir() {
        assert_eq!(default_cache_root(), std::env::temp_dir().join("ics-cache"));
    }

    #[test]
    fn project_and_dirs_scopes_share_feature_cache_directory() {
        let root = Path::new("/tmp/ics-cache-test");
        let proj = project_cache_dir(root, Path::new("/repo"));
        let dirs = dirs_cache_dir(root, &[PathBuf::from("/repo/app/res")]);
        assert_eq!(proj, shared_cache_dir(root));
        assert_eq!(dirs, shared_cache_dir(root));
    }
}
