//! Exact identifier matching (CVE / CWE / GHSA).
//!
//! The semantic embedding model is optimized for CTF material descriptions and
//! does not reliably distinguish identifier tokens such as `CVE-2021-41773`
//! from other CVEs in the same component. When a query contains an exact
//! identifier, we also match it lexically against the knowledge base and put
//! the matched entries first. This is a precision channel: it only activates
//! when a well-formed identifier is present, so generic queries are unchanged.

use super::local::KbEntry;
use crate::types::{FingerprintCandidate, FingerprintResult, ModuleStatus};
use regex::Regex;
use std::collections::HashSet;
use std::sync::OnceLock;

fn identifier_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(CVE-\d{4}-\d{4,}|CWE-\d+|GHSA-[a-z0-9]{4}-[a-z0-9]{4}-[a-z0-9]{4})\b")
            .expect("valid identifier regex")
    })
}

/// Extract unique identifiers in query order, normalized to ASCII uppercase.
pub(super) fn extract_identifiers(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for cap in identifier_regex().captures_iter(text) {
        let id = cap[1].to_ascii_uppercase();
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

fn entry_has_exact_identifier(entry: &KbEntry, id: &str) -> bool {
    entry
        .keywords
        .iter()
        .any(|keyword| keyword.trim().eq_ignore_ascii_case(id))
        || entry.id.eq_ignore_ascii_case(&format!("cve:{id}"))
}

fn entry_mentions_identifier(entry: &KbEntry, id: &str) -> bool {
    entry.title.to_ascii_uppercase().contains(id) || entry.summary.to_ascii_uppercase().contains(id)
}

/// Build candidates for every identifier found in `text`, in query order.
pub(super) fn match_identifiers(
    entries: &[KbEntry],
    text: &str,
    material_version_id: Option<&str>,
) -> Vec<FingerprintCandidate> {
    let identifiers = extract_identifiers(text);
    if identifiers.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<FingerprintCandidate> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for id in identifiers {
        // Prefer exact keyword / id matches; only fall back to title/summary
        // mentions when no entry carries the identifier as a keyword.
        let mut hits: Vec<&KbEntry> = entries
            .iter()
            .filter(|entry| entry_has_exact_identifier(entry, &id))
            .collect();
        if hits.is_empty() {
            hits = entries
                .iter()
                .filter(|entry| entry_mentions_identifier(entry, &id))
                .collect();
        }
        for entry in hits {
            if !seen.insert(entry.id.clone()) {
                continue;
            }
            out.push(FingerprintCandidate {
                kb_id: entry.id.clone(),
                title: entry.title.clone(),
                score: 1.0,
                source: entry.source.clone(),
                excerpt: entry.excerpt.clone(),
                material_version_id: material_version_id.map(str::to_string),
                matched_fields: vec![format!("identifier:{id}")],
                kb_ref: entry.identity.clone(),
            });
        }
    }
    out
}

/// Prepend exact-identifier matches to a non-failure result.
///
/// Existing candidates are kept (deduplicated by `kb_id`) after the identifier
/// hits and the list is truncated to `max_candidates`. A backend `NoMatch`
/// becomes `Ok` when an identifier hit exists; backend failures are left
/// untouched so configuration/service errors are never hidden.
pub(super) fn apply_identifier_match(
    entries: &[KbEntry],
    text: &str,
    result: &mut FingerprintResult,
    max_candidates: usize,
    material_version_id: Option<&str>,
) {
    if result.status.is_failure() || max_candidates == 0 {
        return;
    }
    let hits = match_identifiers(entries, text, material_version_id);
    if hits.is_empty() {
        return;
    }
    let existing = std::mem::take(&mut result.candidates);
    let mut seen: HashSet<String> = HashSet::new();
    let mut merged: Vec<FingerprintCandidate> = Vec::new();
    for hit in hits {
        if seen.insert(hit.kb_id.clone()) {
            merged.push(hit);
        }
    }
    for candidate in existing {
        if seen.insert(candidate.kb_id.clone()) {
            merged.push(candidate);
        }
    }
    merged.truncate(max_candidates);
    result.candidates = merged;
    if result.candidates.is_empty() {
        result.status = ModuleStatus::NoMatch;
    } else {
        result.status = ModuleStatus::Ok;
        if !result.backend.starts_with("identifier+") {
            result.backend = format!("identifier+{}", result.backend);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, title: &str, keywords: &[&str]) -> KbEntry {
        KbEntry {
            id: id.to_string(),
            title: title.to_string(),
            summary: String::new(),
            source: "https://example.invalid".to_string(),
            keywords: keywords.iter().map(|s| s.to_string()).collect(),
            excerpt: "excerpt".to_string(),
            normalized_keywords: keywords
                .iter()
                .map(|s| crate::fingerprint::local::normalize_match_text(s))
                .collect(),
            identity: None,
        }
    }

    #[test]
    fn extracts_identifiers_case_insensitively_and_dedupes() {
        let ids = extract_identifiers(
            "check cve-2021-41773 and CVE-2021-41773, CWE-79, GHSA-abcd-efgh-ijkl",
        );
        assert_eq!(ids, vec!["CVE-2021-41773", "CWE-79", "GHSA-ABCD-EFGH-IJKL"]);
        assert!(extract_identifiers("no identifiers here").is_empty());
    }

    #[test]
    fn matches_keyword_id_title_and_summary() {
        let entries = vec![
            entry(
                "cve:CVE-2021-41773",
                "Apache httpd 路径穿越",
                &["CVE-2021-41773", "path traversal"],
            ),
            entry(
                "cve:CVE-2021-42013",
                "Apache httpd 路径穿越 bypass",
                &["CVE-2021-42013"],
            ),
            entry(
                "cve:CVE-2022-0847",
                "Linux 内核 本地提权：DirtyPipe",
                &["CVE-2022-0847"],
            ),
        ];
        let hits = match_identifiers(&entries, "please check CVE-2021-41773", None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].kb_id, "cve:CVE-2021-41773");
        assert_eq!(hits[0].score, 1.0);
        assert!(hits[0]
            .matched_fields
            .iter()
            .any(|f| f == "identifier:CVE-2021-41773"));
        assert!(match_identifiers(&entries, "no id", None).is_empty());
    }

    #[test]
    fn apply_prepends_keeps_existing_and_respects_limit() {
        let entries = vec![entry(
            "cve:CVE-2021-41773",
            "Apache httpd 路径穿越",
            &["CVE-2021-41773"],
        )];
        let mut result = FingerprintResult {
            status: ModuleStatus::Ok,
            candidates: vec![FingerprintCandidate {
                kb_id: "other".to_string(),
                title: "other".to_string(),
                score: 0.8,
                source: "https://example.invalid".to_string(),
                excerpt: String::new(),
                material_version_id: None,
                matched_fields: vec!["local-model".to_string()],
                kb_ref: None,
            }],
            backend: "local-model:test".to_string(),
            error: None,
            duration_ms: 0,
            usage: None,
            external_calls: 1,
        };
        apply_identifier_match(&entries, "CVE-2021-41773", &mut result, 3, Some("mat_1"));
        assert_eq!(result.candidates.len(), 2);
        assert_eq!(result.candidates[0].kb_id, "cve:CVE-2021-41773");
        assert_eq!(
            result.candidates[0].material_version_id.as_deref(),
            Some("mat_1")
        );
        assert_eq!(result.candidates[1].kb_id, "other");
        assert!(result.backend.starts_with("identifier+"));
    }

    #[test]
    fn apply_turns_no_match_into_ok_but_leaves_failures_alone() {
        let entries = vec![entry(
            "cve:CVE-2021-41773",
            "Apache httpd 路径穿越",
            &["CVE-2021-41773"],
        )];
        let mut result = FingerprintResult {
            status: ModuleStatus::NoMatch,
            candidates: Vec::new(),
            backend: "local-model:test".to_string(),
            error: None,
            duration_ms: 0,
            usage: None,
            external_calls: 1,
        };
        apply_identifier_match(&entries, "CVE-2021-41773", &mut result, 3, None);
        assert_eq!(result.status, ModuleStatus::Ok);
        assert_eq!(result.candidates.len(), 1);

        let mut failure =
            FingerprintResult::failure(ModuleStatus::Error, "local-model:test", "down");
        apply_identifier_match(&entries, "CVE-2021-41773", &mut failure, 3, None);
        assert_eq!(failure.status, ModuleStatus::Error);
        assert!(failure.candidates.is_empty());
    }
}
