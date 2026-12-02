use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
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
/// 批量参考图精排的分块大小：每块内每个候选图只加载并构建一次 PreparedIcon，
/// 避免小 LRU 反复抖动，同时把内存峰值严格限制在有界范围内（128 张约 ~70MB）。
const BATCH_REF_CHUNK_SIZE: usize = 128;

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

        // 4. 精排：
        // - 单图模式无共享候选，直接流式并行加载并立即释放（零 LRU 锁竞争）。
        // - 多图/文件夹模式按参考图分块做“候选在外、参考在内”倒排精排，每块内每个候选只加载和预处理一次。
        let result_limit = if options.max_results == 0 {
            None
        } else {
            Some(options.max_results + 1)
        };

        let outcomes = if ref_entries.len() == 1 {
            let (query_path, _, _) = ref_entries.into_iter().next().unwrap();
            let collector = collectors.into_iter().next().unwrap();
            let outcome = self.rerank_single(
                &pool,
                query_path,
                collector.into_inner().unwrap(),
                options,
                result_limit,
                &cache_hits_precise,
            )?;
            vec![outcome]
        } else {
            self.rerank_batch(
                &pool,
                ref_entries,
                collectors,
                options,
                result_limit,
                &cache_hits_precise,
            )?
        };

        let stats = SearchStats {
            scanned_files,
            decoded_fast: decoded_fast.load(AtomicOrdering::Relaxed),
            cache_hits_fast: cache_hits_fast.load(AtomicOrdering::Relaxed),
            cache_hits_precise: cache_hits_precise.load(AtomicOrdering::Relaxed),
            skipped_dirs,
        };
        Ok((outcomes, stats))
    }

    fn rerank_single(
        &self,
        pool: &rayon::ThreadPool,
        query_path: PathBuf,
        collector: BoundedTopK<RankedCandidate>,
        options: &SearchOptions,
        result_limit: Option<usize>,
        cache_hits_precise: &AtomicUsize,
    ) -> Result<QuerySearchOutcome, SearchError> {
        if self.cancel.load(AtomicOrdering::Relaxed) {
            return Err(SearchError::Cancelled);
        }
        let (ranked, cand_truncated) = collector.into_sorted();
        if ranked.is_empty() {
            return Ok(QuerySearchOutcome {
                query: query_path.to_string_lossy().into_owned(),
                matches: Vec::new(),
                has_more: cand_truncated,
            });
        }

        let Some(ref_norm) = self.precise_or_none(&query_path, cache_hits_precise) else {
            return Err(SearchError::UnreadableQuery(query_path));
        };
        let prepared_ref = PreparedIcon::prepare_reference(ref_norm);

        let matches_collector = Mutex::new(BoundedTopK::<RankedMatch>::new(result_limit));
        let rerank_res: Result<(), SearchError> = pool.install(|| {
            ranked.par_iter().try_for_each(|item| {
                if self.cancel.load(AtomicOrdering::Relaxed) {
                    return Err(SearchError::Cancelled);
                }
                let Some(norm) = self.precise_or_none(&item.candidate.path, cache_hits_precise)
                else {
                    return Ok(());
                };
                let prepared_cand = PreparedIcon::prepare_candidate(norm);
                if let Some(scores) = compare_if_accepted(
                    &prepared_ref,
                    &prepared_cand,
                    item.score,
                    Some(&options.criteria),
                ) {
                    let match_item = build_match_item(&item.candidate, item.score, scores);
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

        Ok(finalize_outcome(
            query_path,
            matches_collector.into_inner().unwrap(),
            cand_truncated,
            options.max_results,
        ))
    }

    fn rerank_batch(
        &self,
        pool: &rayon::ThreadPool,
        ref_entries: Vec<(PathBuf, String, FastFeatures)>,
        collectors: Vec<Mutex<BoundedTopK<RankedCandidate>>>,
        options: &SearchOptions,
        result_limit: Option<usize>,
        cache_hits_precise: &AtomicUsize,
    ) -> Result<Vec<QuerySearchOutcome>, SearchError> {
        let mut pairs: Vec<(PathBuf, Vec<RankedCandidate>, bool)> = ref_entries
            .into_iter()
            .zip(collectors)
            .map(|((path, _, _), col)| {
                let (ranked, truncated) = col.into_inner().unwrap().into_sorted();
                (path, ranked, truncated)
            })
            .collect();

        let mut outcomes = Vec::with_capacity(pairs.len());
        let mut cursor = 0usize;
        while cursor < pairs.len() {
            if self.cancel.load(AtomicOrdering::Relaxed) {
                return Err(SearchError::Cancelled);
            }
            let end = (cursor + BATCH_REF_CHUNK_SIZE).min(pairs.len());
            let chunk_len = end - cursor;

            // 1. 并行预计算本块所有有候选的参考图上下文。
            let prepared_refs: Vec<Option<PreparedIcon>> = pool.install(|| {
                (cursor..end)
                    .into_par_iter()
                    .map(|idx| {
                        if self.cancel.load(AtomicOrdering::Relaxed) {
                            return Err(SearchError::Cancelled);
                        }
                        if pairs[idx].1.is_empty() {
                            return Ok(None);
                        }
                        let Some(norm) =
                            self.precise_or_none(&pairs[idx].0, cache_hits_precise)
                        else {
                            return Err(SearchError::UnreadableQuery(pairs[idx].0.clone()));
                        };
                        Ok(Some(PreparedIcon::prepare_reference(norm)))
                    })
                    .collect::<Result<Vec<_>, SearchError>>()
            })?;

            // 2. 构建“候选图 -> 涉及的本块参考图列表”倒排表，确保每块内每个候选只加载/预处理一次。
            struct CandidateBatchWork {
                path_sort_key: String,
                candidate: ScannedCandidate,
                targets: Vec<(usize, f64)>,
            }
            let mut work_index: HashMap<String, usize> = HashMap::new();
            let mut work_items: Vec<CandidateBatchWork> = Vec::new();
            for local_idx in 0..chunk_len {
                let ranked = std::mem::take(&mut pairs[cursor + local_idx].1);
                for item in ranked {
                    if let Some(&slot) = work_index.get(&item.path_sort_key) {
                        work_items[slot].targets.push((local_idx, item.score));
                    } else {
                        let slot = work_items.len();
                        work_index.insert(item.path_sort_key.clone(), slot);
                        work_items.push(CandidateBatchWork {
                            path_sort_key: item.path_sort_key,
                            candidate: item.candidate,
                            targets: vec![(local_idx, item.score)],
                        });
                    }
                }
            }

            // 3. 并行处理每个唯一候选图，与命中的全部参考图完成精排后立即释放候选内存。
            let match_collectors: Vec<Mutex<BoundedTopK<RankedMatch>>> = (0..chunk_len)
                .map(|_| Mutex::new(BoundedTopK::new(result_limit)))
                .collect();

            let chunk_res: Result<(), SearchError> = pool.install(|| {
                work_items.par_iter().try_for_each(|work| {
                    if self.cancel.load(AtomicOrdering::Relaxed) {
                        return Err(SearchError::Cancelled);
                    }
                    let Some(norm) =
                        self.precise_or_none(&work.candidate.path, cache_hits_precise)
                    else {
                        return Ok(());
                    };
                    let prepared_cand = PreparedIcon::prepare_candidate(norm);
                    for &(local_idx, fast_score) in &work.targets {
                        let Some(prepared_ref) = prepared_refs[local_idx].as_ref() else {
                            continue;
                        };
                        if let Some(scores) = compare_if_accepted(
                            prepared_ref,
                            &prepared_cand,
                            fast_score,
                            Some(&options.criteria),
                        ) {
                            let match_item =
                                build_match_item(&work.candidate, fast_score, scores);
                            let mut guard = match_collectors[local_idx].lock().unwrap();
                            guard.offer(RankedMatch {
                                raw_final: scores.final_score,
                                path_sort_key: work.path_sort_key.clone(),
                                item: match_item,
                            });
                        }
                    }
                    Ok(())
                })
            });
            chunk_res?;

            for (local_idx, col_mutex) in match_collectors.into_iter().enumerate() {
                let global_idx = cursor + local_idx;
                let query_path = std::mem::take(&mut pairs[global_idx].0);
                let cand_truncated = pairs[global_idx].2;
                outcomes.push(finalize_outcome(
                    query_path,
                    col_mutex.into_inner().unwrap(),
                    cand_truncated,
                    options.max_results,
                ));
            }
            cursor = end;
        }

        Ok(outcomes)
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

fn build_match_item(
    candidate: &ScannedCandidate,
    fast_score: f64,
    scores: crate::process::comparator::PreciseScores,
) -> MatchItem {
    MatchItem {
        path: candidate.path.to_string_lossy().into_owned(),
        module: candidate.module_name.clone(),
        format: candidate.format,
        similarity: round_score(scores.final_score),
        scores: MatchScores {
            fast_hash: round_score(fast_score),
            visual: round_score(scores.visual_score),
            gradient: round_score(scores.gradient_score),
            edge: round_score(scores.edge_score),
            structural: round_score(scores.structural_score),
        },
    }
}

fn finalize_outcome(
    query_path: PathBuf,
    collector: BoundedTopK<RankedMatch>,
    cand_truncated: bool,
    max_results: usize,
) -> QuerySearchOutcome {
    let (all_matches, res_truncated) = collector.into_sorted();
    let has_more = if max_results > 0 {
        all_matches.len() > max_results || cand_truncated || res_truncated
    } else {
        false
    };
    let visible: Vec<MatchItem> = if max_results > 0 {
        all_matches
            .into_iter()
            .take(max_results)
            .map(|m| m.item)
            .collect()
    } else {
        all_matches.into_iter().map(|m| m.item).collect()
    };
    QuerySearchOutcome {
        query: query_path.to_string_lossy().into_owned(),
        matches: visible,
        has_more,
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

/// 默认工作线程数：保留 1 个逻辑核心给宿主机/IDE 响应，充分利用多核（2..=12）。
pub fn default_thread_count() -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    cpus.saturating_sub(1).clamp(2, 12)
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
