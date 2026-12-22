//! Hybrid retrieval fusion for fingerprint candidates.
//!
//! When `FingerprintConfig::fusion` is enabled, the semantic backend
//! (`embedding` or `local_model`) and the local keyword matcher run on the
//! same query. Their candidates are merged by Reciprocal Rank Fusion (RRF)
//! and the fused ordering is truncated to `max_candidates`.
//!
//! RRF is used instead of raw score blending because keyword scores
//! (`raw / 2.0`, capped at 1.0) and cosine similarities have different and
//! query-dependent distributions. Rank-based fusion needs no per-backend
//! calibration while still preserving strong single-channel hits.

use crate::config::FingerprintConfig;
use crate::types::FingerprintCandidate;
use std::collections::HashMap;

/// RRF smoothing constant (larger values flatten the influence of rank).
pub(super) const RRF_K: f64 = 60.0;

/// Minimum keyword-channel score admitted into fusion.
///
/// Keyword candidates need at least two content keyword hits (`0.3 * 2 = 0.6`),
/// or a stronger filename/kind match on material inputs. Offline evaluation on
/// the real 0.6B model showed single-keyword hits add false positives on
/// OOD/ambiguous queries while two-hit candidates improve Top-1/Top-3/MRR.
pub(super) const FUSION_KEYWORD_MIN_SCORE: f64 = 0.6;

/// Number of candidates requested from each channel before fusion.
///
/// Without fusion the backend limit stays exactly `max_candidates` so the
/// existing single-backend behavior is unchanged. With fusion each channel
/// contributes a wider pool so a candidate ranked moderately by both channels
/// can still surface.
pub(super) fn pool_limit(config: &FingerprintConfig) -> usize {
    if !config.fusion {
        return config.max_candidates;
    }
    config.max_candidates.saturating_mul(4).clamp(12, 32)
}

/// Fuse semantic and keyword candidates with Reciprocal Rank Fusion.
///
/// * `semantic` and `keyword` are already sorted best-first by their own
///   backend and truncated to the per-channel pool.
/// * A candidate present in both channels receives contributions from both
///   ranks; a candidate present in one channel keeps its single-channel score.
/// * `score` is normalized so a candidate ranked first by both channels is
///   `1.0`; a candidate ranked first by one channel only is `0.5`.
/// * `matched_fields` records every channel/field marker from both sides plus
///   `"hybrid"` so the provenance stays explainable.
pub(super) fn fuse_candidates(
    semantic: Vec<FingerprintCandidate>,
    keyword: Vec<FingerprintCandidate>,
    max_candidates: usize,
) -> Vec<FingerprintCandidate> {
    if max_candidates == 0 {
        return Vec::new();
    }
    struct Entry {
        candidate: FingerprintCandidate,
        rank_score: f64,
        from_semantic: bool,
        from_keyword: bool,
    }

    let per_channel_max = 2.0 / (RRF_K + 1.0);
    let mut merged: HashMap<String, Entry> = HashMap::new();

    for (rank, candidate) in semantic.into_iter().enumerate() {
        let contribution = 1.0 / (RRF_K + rank as f64 + 1.0) / per_channel_max;
        merged
            .entry(candidate.kb_id.clone())
            .and_modify(|entry| {
                entry.rank_score += contribution;
                entry.from_semantic = true;
            })
            .or_insert_with(|| Entry {
                candidate,
                rank_score: contribution,
                from_semantic: true,
                from_keyword: false,
            });
    }

    for (rank, candidate) in keyword.into_iter().enumerate() {
        let contribution = 1.0 / (RRF_K + rank as f64 + 1.0) / per_channel_max;
        match merged.get_mut(&candidate.kb_id) {
            Some(entry) => {
                entry.rank_score += contribution;
                entry.from_keyword = true;
                if entry.candidate.material_version_id.is_none() {
                    entry.candidate.material_version_id = candidate.material_version_id;
                }
                if entry.candidate.kb_ref.is_none() {
                    entry.candidate.kb_ref = candidate.kb_ref;
                }
                for field in candidate.matched_fields {
                    if !entry.candidate.matched_fields.contains(&field) {
                        entry.candidate.matched_fields.push(field);
                    }
                }
            }
            None => {
                merged.insert(
                    candidate.kb_id.clone(),
                    Entry {
                        candidate,
                        rank_score: contribution,
                        from_semantic: false,
                        from_keyword: true,
                    },
                );
            }
        }
    }

    let mut out: Vec<FingerprintCandidate> = merged
        .into_values()
        .map(|mut entry| {
            entry.candidate.score = entry.rank_score.min(1.0);
            if entry.from_semantic && entry.from_keyword {
                entry
                    .candidate
                    .matched_fields
                    .push("hybrid:both".to_string());
            } else if entry.from_keyword {
                entry
                    .candidate
                    .matched_fields
                    .push("local-keyword".to_string());
            }
            entry.candidate
        })
        .collect();

    out.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.kb_id.cmp(&right.kb_id))
    });
    out.truncate(max_candidates);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(kb_id: &str, score: f64, fields: &[&str]) -> FingerprintCandidate {
        FingerprintCandidate {
            kb_id: kb_id.to_string(),
            title: format!("title {kb_id}"),
            score,
            source: "https://example.invalid".to_string(),
            excerpt: format!("excerpt {kb_id}"),
            material_version_id: Some("m1".to_string()),
            matched_fields: fields.iter().map(|field| field.to_string()).collect(),
            kb_ref: None,
        }
    }

    #[test]
    fn pool_limit_stays_exact_without_fusion_and_widens_with_fusion() {
        let mut config = FingerprintConfig {
            max_candidates: 3,
            ..FingerprintConfig::default()
        };
        assert_eq!(pool_limit(&config), 3);
        config.fusion = true;
        assert_eq!(pool_limit(&config), 12);
        config.max_candidates = 20;
        assert_eq!(pool_limit(&config), 32);
    }

    #[test]
    fn fuse_rewards_candidates_found_by_both_channels() {
        let fused = fuse_candidates(
            vec![
                candidate("kb-a", 0.9, &["local-model"]),
                candidate("kb-b", 0.8, &["local-model"]),
            ],
            vec![
                candidate("kb-c", 0.9, &["content"]),
                candidate("kb-b", 0.5, &["filename"]),
            ],
            3,
        );
        assert_eq!(
            fused.iter().map(|c| c.kb_id.as_str()).collect::<Vec<_>>(),
            vec!["kb-b", "kb-a", "kb-c"]
        );
        let both = &fused[0];
        assert!(both.matched_fields.contains(&"hybrid:both".to_string()));
        assert!(both.matched_fields.contains(&"filename".to_string()));
        assert!(both.matched_fields.contains(&"local-model".to_string()));
        assert!(both.score > 0.95, "both-channel candidate should lead");
        let only_sem = &fused[1];
        assert!(only_sem.score < 1.0 && only_sem.score > 0.4);
    }

    #[test]
    fn fuse_handles_single_channel_and_truncates() {
        let fused = fuse_candidates(
            Vec::new(),
            vec![
                candidate("kb-1", 0.6, &["content"]),
                candidate("kb-2", 0.5, &["kind"]),
            ],
            1,
        );
        assert_eq!(fused.len(), 1);
        assert_eq!(fused[0].kb_id, "kb-1");
        assert!(fused[0]
            .matched_fields
            .contains(&"local-keyword".to_string()));
        assert!((fused[0].score - 0.5).abs() < 1e-9);
    }
}
