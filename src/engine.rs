use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};

use rayon::prelude::*;
use serde::Serialize;

use crate::cache::FeatureCache;
use crate::decode::IconDecoder;
use crate::detect::{canonical_clean_path, path_key};
use crate::model::{
    FastFeatures, MatchCriteria, MatchItem, MatchScores, NormalizedIcon, SearchRoot, round_score,
};
use crate::process::comparator::{PreparedIcon, compare_if_accepted};
use crate::process::hash::FastFeatureExtractor;
use crate::process::normalizer::{FAST_SIZE, PRECISE_SIZE, normalize_icon};
use crate::scan::{CancelledError, ExclusionSet, ScannedCandidate, scan_roots};

const CANDIDATES_PER_RESULT: usize = 100;
const MIN_CANDIDATE_LIMIT: usize = 500;
const MAX_CANDIDATE_LIMIT: usize = 2_000;
const MIN_PREPARED_LRU_SIZE: usize = 16;

/// 单次搜索运行参数。
#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub criteria: MatchCriteria,
    /// `0` 表示不限制返回数量；正整数表示最多返回 N 条。
    pub max_results: usize,
    pub threads: usize,
    /// 为 true 时不跳过隐藏子目录与构建/依赖子目录。
    pub include_ignored: bool,
}

/// 单个参考图的搜索结果。
#[derive(Debug, Clone, Serialize)]
pub struct QuerySearchOutcome {
    pub query: String,
    pub matches: Vec<MatchItem>,
    pub has_more: bool,
}

/// 批量/单图搜索运行汇总统计。
#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct SearchStats {
    pub scanned_files: usize,
    pub decoded_fast: usize,
    pub cache_hits_fast: usize,
    pub cache_hits_precise: usize,
    pub skipped_dirs: usize,
}

/// 搜索错误类型。
#[derive(Debug)]
pub enum SearchError {
    Cancelled,
    UnreadableQuery(PathBuf),
    ThreadPool(String),
}

impl std::fmt::Display for SearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SearchError::Cancelled => write!(f, "搜索已取消"),
            SearchError::UnreadableQuery(p) => {
                write!(f, "无法解码或提取查询图片特征：{}", p.display())
            }
            SearchError::ThreadPool(msg) => write!(f, "初始化线程池失败：{msg}"),
        }
    }
}

impl std::error::Error for SearchError {}

impl From<CancelledError> for SearchError {
    fn from(_: CancelledError) -> Self {
        SearchError::Cancelled
    }
}

/// 搜索引擎：支持单图与多图/参考文件夹批量搜索（搜索根只扫描一遍）。
pub struct SearchEngine {
    decoder: IconDecoder,
    extractor: FastFeatureExtractor,
    cache: FeatureCache,
    cancel: Arc<AtomicBool>,
}

impl SearchEngine {
    pub fn new(cache: FeatureCache, cancel: Arc<AtomicBool>) -> Self {
        Self {
            decoder: IconDecoder::new(),
            extractor: FastFeatureExtractor,
            cache,
            cancel,
        }
    }

    /// 对一个或多个查询图片执行搜索；搜索根目录只扫描一遍、每个候选文件最多粗筛解码一次。
    pub fn search_queries(
        &self,
        queries: &[PathBuf],
        roots: &[SearchRoot],
        exclusions: &ExclusionSet,
        options: &SearchOptions,
    ) -> Result<(Vec<QuerySearchOutcome>, SearchStats), SearchError> {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(options.threads.max(1))
            .build()
            .map_err(|e| SearchError::ThreadPool(e.to_string()))?;

        let decoded_fast = AtomicUsize::new(0);
        let cache_hits_fast = AtomicUsize::new(0);
        let cache_hits_precise = AtomicUsize::new(0);

        // 1. 提取全部参考图的粗筛特征。
        let canonical_queries: Vec<PathBuf> =
            queries.iter().map(|p| canonical_clean_path(p)).collect();
        let mut ref_entries: Vec<(PathBuf, String, FastFeatures)> =
            Vec::with_capacity(canonical_queries.len());
        for query_path in &canonical_queries {
            if self.cancel.load(AtomicOrdering::Relaxed) {
                return Err(SearchError::Cancelled);
            }
            let features = self
                .fast_features_or_none(query_path, &decoded_fast, &cache_hits_fast)
                .ok_or_else(|| SearchError::UnreadableQuery(query_path.clone()))?;
            ref_entries.push((query_path.clone(), path_key(query_path), features));
        }

        // 2. 扫描搜索根目录（单遍）。
        let scan = scan_roots(roots, exclusions, !options.include_ignored, &self.cancel)?;
        let scanned_files = scan.candidates.len();
        let skipped_dirs = scan.skipped_dirs;

        if scanned_files == 0 {
            let empty_outcomes = ref_entries
                .into_iter()
                .map(|(path, _, _)| QuerySearchOutcome {
                    query: path.to_string_lossy().into_owned(),
                    matches: Vec::new(),
                    has_more: false,
                })
                .collect();
            return Ok((
                empty_outcomes,
                SearchStats {
                    scanned_files: 0,
                    decoded_fast: decoded_fast.load(AtomicOrdering::Relaxed),
                    cache_hits_fast: cache_hits_fast.load(AtomicOrdering::Relaxed),
                    cache_hits_precise: 0,
                    skipped_dirs,
                },
            ));
        }

        // 3. 并行提取候选粗筛特征并同时与所有参考图做位运算比对，每个参考图维护各自有界 Top-K。
        let fast_threshold = options.criteria.fast_prefilter_threshold();
        let candidate_limit = candidate_limit_for(options.max_results);
        let collectors: Vec<Mutex<BoundedTopK<RankedCandidate>>> = (0..ref_entries.len())
            .map(|_| Mutex::new(BoundedTopK::new(candidate_limit)))
            .collect();

        let fast_result: Result<(), SearchError> = pool.install(|| {
            scan.candidates.par_iter().try_for_each(|candidate| {
                if self.cancel.load(AtomicOrdering::Relaxed) {
                    return Err(SearchError::Cancelled);
                }
                let cand_key = path_key(&candidate.path);
                // 若候选文件与全部参考图相同（典型如单图查重遇到查询图自身），直接跳过避免无效缓存/解码开销。
                if ref_entries.iter().all(|(_, ref_key, _)| *ref_key == cand_key) {
                    return Ok(());
                }
                let Some(features) =
                    self.fast_features_or_none(&candidate.path, &decoded_fast, &cache_hits_fast)
                else {
                    return Ok(());
                };
                for (idx, (_, ref_key, ref_features)) in ref_entries.iter().enumerate() {
                    // 单图或多图模式下始终排除参考图自身。
                    if cand_key == *ref_key {
                        continue;
                    }
                    let score = self.extractor.fast_score(ref_features, &features);
                    if score < fast_threshold {
                        continue;
                    }
                    let mut guard = collectors[idx].lock().unwrap();
                    guard.offer(RankedCandidate {
                        score,
                        path_sort_key: cand_key.clone(),
                        candidate: candidate.clone(),
                    });
                }
                Ok(())
            })
        });
        fast_result?;

        // 4. 精排：对每个参考图预计算一次上下文，并在多参考图之间用小型会话 LRU 复用重叠候选的 PreparedIcon。
        let prepared_lru = PreparedLru::new(MIN_PREPARED_LRU_SIZE.max(options.threads * 4));
        let result_limit = if options.max_results == 0 {
            None
        } else {
            Some(options.max_results + 1)
        };

        let mut outcomes = Vec::with_capacity(ref_entries.len());
        for ((query_path, _, _), collector) in ref_entries.into_iter().zip(collectors.into_iter()) {
            if self.cancel.load(AtomicOrdering::Relaxed) {
                return Err(SearchError::Cancelled);
            }
            let (ranked, cand_truncated) = collector.into_inner().unwrap().into_sorted();
            if ranked.is_empty() {
                outcomes.push(QuerySearchOutcome {
                    query: query_path.to_string_lossy().into_owned(),
                    matches: Vec::new(),
                    has_more: cand_truncated,
                });
                continue;
            }

            let Some(ref_norm) = self.precise_or_none(&query_path, &cache_hits_precise) else {
                return Err(SearchError::UnreadableQuery(query_path));
            };
            let prepared_ref = PreparedIcon::prepare_reference(ref_norm);

            let matches_collector = Mutex::new(BoundedTopK::<RankedMatch>::new(result_limit));
            let rerank_res: Result<(), SearchError> = pool.install(|| {
                ranked.par_iter().try_for_each(|item| {
                    if self.cancel.load(AtomicOrdering::Relaxed) {
                        return Err(SearchError::Cancelled);
                    }
                    let prepared_cand = match prepared_lru.get_or_load(&item.path_sort_key, || {
                        let norm = self.precise_or_none(&item.candidate.path, &cache_hits_precise)?;
                        Some(Arc::new(PreparedIcon::prepare_candidate(norm)))
                    }) {
                        Some(p) => p,
                        None => return Ok(()),
                    };

                    if let Some(scores) = compare_if_accepted(
                        &prepared_ref,
                        &prepared_cand,
                        item.score,
                        Some(&options.criteria),
                    ) {
                        let match_item = MatchItem {
                            path: item.candidate.path.to_string_lossy().into_owned(),
                            module: item.candidate.module_name.clone(),
                            format: item.candidate.format,
                            similarity: round_score(scores.final_score),
                            scores: MatchScores {
                                fast_hash: round_score(item.score),
                                visual: round_score(scores.visual_score),
                                gradient: round_score(scores.gradient_score),
                                edge: round_score(scores.edge_score),
                                structural: round_score(scores.structural_score),
                            },
                        };
                        let mut guard = matches_collector.lock().unwrap();
                        guard.offer(RankedMatch {
                            raw_final: scores.final_score,
                            path_sort_key: item.path_sort_key.clone(),
                            item: match_item,
                        });
                    }
                    Ok(())
                })
            });
            rerank_res?;

            let (all_matches, res_truncated) =
                matches_collector.into_inner().unwrap().into_sorted();
            let has_more = if options.max_results > 0 {
                all_matches.len() > options.max_results || cand_truncated || res_truncated
            } else {
                false
            };
            let visible: Vec<MatchItem> = if options.max_results > 0 {
                all_matches
                    .into_iter()
                    .take(options.max_results)
                    .map(|m| m.item)
                    .collect()
            } else {
                all_matches.into_iter().map(|m| m.item).collect()
            };

            outcomes.push(QuerySearchOutcome {
                query: query_path.to_string_lossy().into_owned(),
                matches: visible,
                has_more,
            });
        }

        let stats = SearchStats {
            scanned_files,
            decoded_fast: decoded_fast.load(AtomicOrdering::Relaxed),
            cache_hits_fast: cache_hits_fast.load(AtomicOrdering::Relaxed),
            cache_hits_precise: cache_hits_precise.load(AtomicOrdering::Relaxed),
            skipped_dirs,
        };
        Ok((outcomes, stats))
    }

    fn fast_features_or_none(
        &self,
        path: &Path,
        decoded_counter: &AtomicUsize,
        cache_hit_counter: &AtomicUsize,
    ) -> Option<FastFeatures> {
        let cached = self.cache.get_or_compute_fast_canonical(path, || {
            let decoded = self.decoder.decode(path)?;
            decoded_counter.fetch_add(1, AtomicOrdering::Relaxed);
            let normalized = normalize_icon(&decoded, FAST_SIZE)?;
            Some(self.extractor.extract(&normalized))
        })?;
        if cached.from_cache {
            cache_hit_counter.fetch_add(1, AtomicOrdering::Relaxed);
        }
        Some(cached.value)
    }

    fn precise_or_none(
        &self,
        path: &Path,
        cache_hit_counter: &AtomicUsize,
    ) -> Option<NormalizedIcon> {
        let cached = self.cache.get_or_compute_precise_canonical(path, || {
            let decoded = self.decoder.decode(path)?;
            normalize_icon(&decoded, PRECISE_SIZE)
        })?;
        if cached.from_cache {
            cache_hit_counter.fetch_add(1, AtomicOrdering::Relaxed);
        }
        Some(cached.value)
    }
}

fn candidate_limit_for(max_results: usize) -> Option<usize> {
    if max_results == 0 {
        None
    } else {
        Some(
            max_results
                .saturating_mul(CANDIDATES_PER_RESULT)
                .clamp(MIN_CANDIDATE_LIMIT, MAX_CANDIDATE_LIMIT),
        )
    }
}

trait ScoredItem {
    fn score(&self) -> f64;
    fn tie_key(&self) -> &str;
}

#[derive(Clone)]
struct RankedCandidate {
    score: f64,
    path_sort_key: String,
    candidate: ScannedCandidate,
}

impl ScoredItem for RankedCandidate {
    fn score(&self) -> f64 {
        self.score
    }
    fn tie_key(&self) -> &str {
        &self.path_sort_key
    }
}

struct RankedMatch {
    raw_final: f64,
    path_sort_key: String,
    item: MatchItem,
}

impl ScoredItem for RankedMatch {
    fn score(&self) -> f64 {
        self.raw_final
    }
    fn tie_key(&self) -> &str {
        &self.path_sort_key
    }
}

/// 最小堆包装：使 `BinaryHeap` 堆顶永远是“最弱元素”（分数最小，同分路径字典序最大）。
struct MinHeapEntry<T>(T);

impl<T: ScoredItem> PartialEq for MinHeapEntry<T> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl<T: ScoredItem> Eq for MinHeapEntry<T> {}
impl<T: ScoredItem> PartialOrd for MinHeapEntry<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl<T: ScoredItem> Ord for MinHeapEntry<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        // 反向比较使分数最小的位于最大堆顶；分数相同时路径较大的先被淘汰。
        other
            .0
            .score()
            .total_cmp(&self.0.score())
            .then_with(|| self.0.tie_key().cmp(other.0.tie_key()))
    }
}

struct BoundedTopK<T: ScoredItem> {
    capacity: Option<usize>,
    heap: BinaryHeap<MinHeapEntry<T>>,
    unbounded: Vec<T>,
    truncated: bool,
}

impl<T: ScoredItem> BoundedTopK<T> {
    fn new(capacity: Option<usize>) -> Self {
        Self {
            capacity,
            heap: BinaryHeap::new(),
            unbounded: Vec::new(),
            truncated: false,
        }
    }

    fn offer(&mut self, item: T) {
        let Some(cap) = self.capacity else {
            self.unbounded.push(item);
            return;
        };
        if self.heap.len() < cap {
            self.heap.push(MinHeapEntry(item));
            return;
        }
        self.truncated = true;
        if let Some(weakest) = self.heap.peek() {
            let better = item.score().total_cmp(&weakest.0.score()).then_with(|| {
                weakest.0.tie_key().cmp(item.tie_key())
            }) == Ordering::Greater;
            if better {
                self.heap.pop();
                self.heap.push(MinHeapEntry(item));
            }
        }
    }

    fn into_sorted(self) -> (Vec<T>, bool) {
        let mut items: Vec<T> = if self.capacity.is_some() {
            self.heap.into_iter().map(|e| e.0).collect()
        } else {
            self.unbounded
        };
        items.sort_by(|a, b| {
            b.score()
                .total_cmp(&a.score())
                .then_with(|| a.tie_key().cmp(b.tie_key()))
        });
        (items, self.truncated)
    }
}

/// 精排阶段小型线程安全 LRU，避免多参考图重叠候选重复解码与构建积分图。
struct PreparedLru {
    capacity: usize,
    inner: Mutex<PreparedLruState>,
}

struct PreparedLruState {
    map: HashMap<String, Arc<PreparedIcon>>,
    order: VecDeque<String>,
}

impl PreparedLru {
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            inner: Mutex::new(PreparedLruState {
                map: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    fn get_or_load<F>(&self, key: &str, loader: F) -> Option<Arc<PreparedIcon>>
    where
        F: FnOnce() -> Option<Arc<PreparedIcon>>,
    {
        {
            let mut guard = self.inner.lock().unwrap();
            if let Some(existing) = guard.map.get(key).cloned() {
                if let Some(pos) = guard.order.iter().position(|k| k == key) {
                    guard.order.remove(pos);
                }
                guard.order.push_back(key.to_string());
                return Some(existing);
            }
        }
        let loaded = loader()?;
        let mut guard = self.inner.lock().unwrap();
        if let Some(existing) = guard.map.get(key).cloned() {
            return Some(existing);
        }
        if guard.map.len() >= self.capacity
            && let Some(oldest) = guard.order.pop_front()
        {
            guard.map.remove(&oldest);
        }
        guard.map.insert(key.to_string(), Arc::clone(&loaded));
        guard.order.push_back(key.to_string());
        Some(loaded)
    }
}

/// 默认工作线程数：单进程 CLI 下合理利用多核但不盲目开满全部线程。
pub fn default_thread_count() -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    cpus.clamp(2, 6)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dummy(f64, &'static str);
    impl ScoredItem for Dummy {
        fn score(&self) -> f64 {
            self.0
        }
        fn tie_key(&self) -> &str {
            self.1
        }
    }

    #[test]
    fn bounded_top_k_keeps_highest_and_breaks_ties_deterministically() {
        let mut top = BoundedTopK::new(Some(3));
        top.offer(Dummy(0.5, "c"));
        top.offer(Dummy(0.9, "b"));
        top.offer(Dummy(0.9, "a"));
        top.offer(Dummy(0.7, "d"));
        top.offer(Dummy(0.95, "e"));

        let (sorted, truncated) = top.into_sorted();
        assert!(truncated);
        let keys: Vec<&str> = sorted.iter().map(|x| x.1).collect();
        assert_eq!(keys, vec!["e", "a", "b"]);
    }
}
