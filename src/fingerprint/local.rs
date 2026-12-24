//! Local deterministic keyword/phrase matcher over the JSONL knowledge base.
//!
//! Scoring is intentionally simple and explainable:
//!
//! * Each distinct keyword/phrase in a KB entry contributes the weight of the
//!   highest-priority field it appears in: filename `1.0`, probe metadata /
//!   kind `0.8`, content `0.6`.
//! * `score = min(1.0, raw / 2.0)`, so a single content hit scores `0.30`, a
//!   kind/magic hit `0.40`, a filename hit `0.50`, and two or more strong hits
//!   approach `1.0`.
//! * Candidates below `config.min_score` are dropped; the rest are sorted by
//!   score (descending) then `kb_id` for determinism and truncated to
//!   `config.max_candidates`.
//!
//! ASCII keywords only match at alphabetic word boundaries (so `elf` does not
//! match `self` and `rsa` does not match `versatile`), while CJK keywords match
//! as substrings. Generic words such as `txt`/`text` are deliberately not used
//! as KB keywords so a plain text file like `alpha\nbeta\nalpha\n` produces no
//! match.

use crate::config::FingerprintConfig;
use crate::types::{
    FingerprintCandidate, FingerprintInput, FingerprintResult, MaterialKind, ModuleStatus,
};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Default KB location relative to the runtime working directory. When this
/// exact path is missing, the compiled-in copy is used instead.
pub(super) const DEFAULT_KB_PATH: &str = "data/knowledge.jsonl";

/// Embedded copy of the shipped knowledge base, used when the default relative
/// path does not exist in the runtime working directory.
pub(super) const EMBEDDED_KB: &str = include_str!("../../data/knowledge.jsonl");

const WEIGHT_FILENAME: f64 = 1.0;
const WEIGHT_KIND: f64 = 0.8;
const WEIGHT_CONTENT: f64 = 0.6;
const SCORE_DENOMINATOR: f64 = 2.0;
const FLOAT_EPSILON: f64 = 1e-12;

/// One parsed knowledge-base entry.
#[derive(Clone, Debug)]
pub(super) struct KbEntry {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub source: String,
    pub keywords: Vec<String>,
    pub excerpt: String,
    /// Lowercased, underscore/whitespace-normalized keywords used for matching.
    pub(super) normalized_keywords: Vec<String>,
    /// Fixed release identity from `kb_meta` (validated by the loader).
    pub identity: Option<crate::types::KbReferenceIdentity>,
}

#[derive(serde::Deserialize)]
struct RawKbMeta {
    catalog_id: String,
    release_id: String,
    revision: i64,
    content_sha256: String,
}

#[derive(serde::Deserialize)]
struct RawKbEntry {
    id: String,
    title: String,
    #[serde(default)]
    summary: String,
    source: String,
    keywords: Vec<String>,
    #[serde(default)]
    excerpt: String,
    #[serde(default)]
    kb_meta: Option<RawKbMeta>,
}

/// Load the KB configured in `config`.
///
/// * Existing file: read and strictly validate every non-empty line.
/// * Missing *default* path (`data/knowledge.jsonl`): parse the embedded copy.
/// * Missing custom path: `Err`, reported as `Error` by the service — never
///   silently treated as "no match".
/// * Malformed JSONL (bad JSON, missing/empty required fields, duplicate ids):
///   `Err` naming the line; no silent skipping.
pub(super) fn load_kb(config: &FingerprintConfig) -> Result<Vec<KbEntry>, String> {
    let (raw, meta) = super::release::read_kb_text(config)?;
    let mut entries = parse_kb_str(&raw)?;
    if let Some(expected) = meta.expected_entries {
        if entries.len() != expected {
            return Err(format!(
                "发布包条目数量不一致：清单 {expected}，实际 {}",
                entries.len()
            ));
        }
    }
    if !meta.revoked_ids.is_empty() {
        entries.retain(|entry| {
            if meta.revoked_ids.contains(&entry.id) {
                return false;
            }
            if let Some(identity) = &entry.identity {
                if meta
                    .revoked_ids
                    .contains(&format!("{}@{}", identity.kb_id, identity.revision))
                    || meta
                        .revoked_ids
                        .contains(&format!("{}@r{}", identity.kb_id, identity.revision))
                {
                    return false;
                }
            }
            true
        });
    }
    // Only an approved release source may carry fixed KB identities; legacy
    // JSONL rows with a forged kb_meta are stripped to unpinned candidates.
    let release_pair = meta.catalog_id.as_deref().zip(meta.release_id.as_deref());
    for entry in &mut entries {
        let valid = match (&entry.identity, release_pair) {
            (Some(identity), Some((catalog, release))) => {
                identity.catalog_id == catalog
                    && identity.release_id == release
                    && identity.kb_id == entry.id
            }
            _ => false,
        };
        if !valid {
            entry.identity = None;
        }
    }
    Ok(entries)
}

/// In-memory KB cache shared by one `FingerprintService`: parsed entries are
/// reused across matches until the configured path changes or the service is
/// reconfigured. Avoids re-reading and re-parsing the JSONL KB on every
/// material/report fingerprint call.
pub(super) type KbCache = Mutex<Option<(PathBuf, Arc<Vec<KbEntry>>)>>;

pub(super) fn load_kb_cached(
    config: &FingerprintConfig,
    cache: &KbCache,
) -> Result<Arc<Vec<KbEntry>>, String> {
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((path, entries)) = guard.as_ref() {
            if path == &config.kb_path {
                return Ok(entries.clone());
            }
        }
    }
    let entries = Arc::new(load_kb(config)?);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some((config.kb_path.clone(), entries.clone()));
    Ok(entries)
}

pub(super) fn allows_embedded_fallback(path: &Path) -> bool {
    // Treat `./data/knowledge.jsonl` and `data/knowledge.jsonl` as the same
    // default path; any other explicit file is a custom KB that must exist.
    let normalized: PathBuf = path
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect();
    normalized == Path::new(DEFAULT_KB_PATH)
}

#[allow(dead_code)]
pub(super) fn load_kb_from_path(
    path: &Path,
    embedded_fallback: bool,
) -> Result<Vec<KbEntry>, String> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes)
                .map_err(|_| format!("知识库文件不是有效的 UTF-8 文本：{}", path.display()))?;
            parse_kb_str(&text)
                .map_err(|error| format!("{error}（知识库文件：{}）", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if embedded_fallback {
                parse_kb_str(EMBEDDED_KB).map_err(|error| format!("内嵌知识库解析失败：{error}"))
            } else {
                Err(format!(
                    "知识库文件不存在：{}（自定义知识库路径缺失，无法进行本地指纹匹配）",
                    path.display()
                ))
            }
        }
        Err(error) => Err(format!("无法读取知识库文件 {}：{error}", path.display())),
    }
}

/// Parse and validate JSONL knowledge-base text.
pub(super) fn parse_kb_str(raw: &str) -> Result<Vec<KbEntry>, String> {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut entries: Vec<KbEntry> = Vec::new();
    let mut seen_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    for (index, line) in content.lines().enumerate() {
        let line_no = index + 1;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parsed: RawKbEntry = serde_json::from_str(line)
            .map_err(|error| format!("知识库第 {line_no} 行不是合法 JSONL：{error}"))?;

        let id = parsed.id.trim().to_string();
        if id.is_empty() {
            return Err(format!("知识库第 {line_no} 行字段 \"id\" 为空"));
        }
        if !seen_ids.insert(id.clone()) {
            return Err(format!("知识库第 {line_no} 行 id \"{id}\" 重复"));
        }
        let title = parsed.title.trim().to_string();
        if title.is_empty() {
            return Err(format!("知识库第 {line_no} 行字段 \"title\" 为空"));
        }
        let source = parsed.source.trim().to_string();
        if source.is_empty() {
            return Err(format!("知识库第 {line_no} 行字段 \"source\" 为空"));
        }
        let summary = parsed.summary.trim().to_string();
        let excerpt_raw = parsed.excerpt.trim().to_string();
        let excerpt = if excerpt_raw.is_empty() {
            summary.clone()
        } else {
            excerpt_raw
        };
        if excerpt.is_empty() {
            return Err(format!(
                "知识库第 {line_no} 行缺少摘要/摘录内容（summary 与 excerpt 不能同时为空）"
            ));
        }

        let mut keywords: Vec<String> = Vec::new();
        for keyword in parsed.keywords {
            let keyword = keyword.trim().to_string();
            if keyword.is_empty() {
                return Err(format!("知识库第 {line_no} 行包含空关键词"));
            }
            if !keywords
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&keyword))
            {
                keywords.push(keyword);
            }
        }
        if keywords.is_empty() {
            return Err(format!(
                "知识库第 {line_no} 行 keywords 为空，至少需要一个关键词"
            ));
        }
        let mut normalized_keywords: Vec<String> = Vec::new();
        for keyword in &keywords {
            let normalized = normalize_match_text(keyword);
            if !normalized.is_empty() && !normalized_keywords.contains(&normalized) {
                normalized_keywords.push(normalized);
            }
        }
        if normalized_keywords.is_empty() {
            return Err(format!(
                "知识库第 {line_no} 行 keywords 均为空白或不可匹配字符"
            ));
        }

        let identity = match parsed.kb_meta {
            Some(meta) => {
                let catalog_id = meta.catalog_id.trim().to_string();
                let release_id = meta.release_id.trim().to_string();
                let content_sha256 = meta.content_sha256.trim().to_string();
                if catalog_id.is_empty()
                    || release_id.is_empty()
                    || meta.revision < 1
                    || content_sha256.len() != 64
                    || !content_sha256.chars().all(|c| c.is_ascii_hexdigit())
                {
                    return Err(format!("知识库第 {line_no} 行 kb_meta 字段非法"));
                }
                Some(crate::types::KbReferenceIdentity {
                    catalog_id,
                    kb_id: id.clone(),
                    revision: meta.revision,
                    content_sha256,
                    release_id,
                })
            }
            None => None,
        };
        entries.push(KbEntry {
            id,
            title,
            summary,
            source,
            keywords,
            excerpt,
            normalized_keywords,
            identity,
        });
    }
    Ok(entries)
}

/// Normalize text for keyword matching: lowercase, map underscores/control
/// characters/whitespace to single spaces and trim. Hyphens and dots are
/// preserved (`x86-64`, `.git`, `robots.txt`).
pub(super) fn normalize_match_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_control() || ch == '_' {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        for lower in ch.to_lowercase() {
            out.push(lower);
        }
    }
    out
}

/// Check whether `keyword` occurs in `haystack` at an alphabetic word boundary.
///
/// Boundaries are only required on ends that are ASCII letters, so technical
/// tokens like `elf64`, `x86-64`, `rsa2048` and `7z` still match as expected.
/// CJK keywords (e.g. `隐写`) match as plain substrings.
pub(super) fn contains_keyword(haystack: &str, keyword: &str) -> bool {
    if haystack.is_empty() || keyword.is_empty() {
        return false;
    }
    let first = keyword.chars().next().expect("non-empty keyword");
    let last = keyword.chars().next_back().expect("non-empty keyword");
    let need_left = first.is_ascii_alphabetic();
    let need_right = last.is_ascii_alphabetic();
    for (index, _) in haystack.match_indices(keyword) {
        if need_left {
            if let Some(previous) = haystack[..index].chars().next_back() {
                if previous.is_ascii_alphabetic() {
                    continue;
                }
            }
        }
        if need_right {
            if let Some(next) = haystack[index + keyword.len()..].chars().next() {
                if next.is_ascii_alphabetic() {
                    continue;
                }
            }
        }
        return true;
    }
    false
}

/// Compact description of the probe metadata used as the `kind` matching field.
///
/// For `Text` materials only the literal kind is included: extension and
/// encoding are deliberately excluded so a plain text file does not match the
/// encoding KB entry by itself.
pub(super) fn describe_kind(input: &FingerprintInput) -> String {
    let mut parts: Vec<String> = vec![input.kind.as_str().to_string()];
    // The MIME type carries useful, structured signals for probe metadata:
    // e.g. `application/x-pem-file` (crypto), `text/x-python` (pyc/Python),
    // `application/vnd.tcpdump.pcap` (traffic) and
    // `application/vnd.android.package-archive` (mobile).
    if !input.probe.mime.trim().is_empty() {
        parts.push(input.probe.mime.trim().to_string());
    }
    match input.kind {
        MaterialKind::Text => {}
        MaterialKind::Elf => {
            if let Some(elf) = &input.probe.elf {
                parts.push(elf.class.clone());
                parts.push(elf.endianness.clone());
                parts.push(elf.elf_type.clone());
                parts.push(elf.machine.clone());
            }
        }
        MaterialKind::Archive => {
            if let Some(archive) = &input.probe.archive {
                parts.push(archive.format.clone());
                if archive.encrypted == Some(true) {
                    parts.push("encrypted".to_string());
                }
            } else if let Some(extension) = &input.probe.extension {
                parts.push(extension.clone());
            }
        }
        MaterialKind::Image => {
            if let Some(image) = &input.probe.image {
                parts.push(image.format.clone());
            }
        }
        MaterialKind::Pdf => {
            if let Some(pdf) = &input.probe.pdf {
                parts.push(pdf.header.clone());
                if pdf.encrypted == Some(true) {
                    parts.push("encrypted".to_string());
                }
            }
        }
        MaterialKind::Binary | MaterialKind::Document => {
            if let Some(extension) = &input.probe.extension {
                parts.push(extension.clone());
            }
        }
        MaterialKind::Other => match input.probe.extension.as_deref() {
            // Map common "other" extensions to the semantic phrases used by the
            // KB, so e.g. a `.raw` memory dump or `.cap` capture still matches
            // even though those exact extensions are not KB keywords.
            Some("pcap") | Some("pcapng") | Some("cap") => {
                parts.push("pcap traffic".to_string());
            }
            Some("dmp") | Some("mem") | Some("vmem") | Some("raw") => {
                parts.push("memory dump forensics".to_string());
            }
            Some("img") | Some("iso") | Some("rom") => {
                // Use the Chinese KB phrase here: the English "image" keyword
                // belongs to the picture-steganography entry and a literal
                // "disk image" token would cross-match it.
                parts.push("磁盘镜像".to_string());
            }
            Some("pyc") => {
                parts.push("pyc python".to_string());
            }
            Some("sqlite") | Some("sqlite3") => {
                parts.push("sqlite".to_string());
            }
            Some(other) => parts.push(other.to_string()),
            None => {}
        },
    }
    parts.join(" ")
}

/// Score every KB entry against one material and return the filtered,
/// sorted and truncated candidates.
pub(super) fn score_candidates(
    entries: &[KbEntry],
    input: &FingerprintInput,
    min_score: f64,
    max_candidates: usize,
) -> Vec<FingerprintCandidate> {
    if max_candidates == 0 {
        return Vec::new();
    }
    let filename_source = if input.filename.trim().is_empty() {
        input.probe.filename.as_str()
    } else {
        input.filename.as_str()
    };
    let filename_text = normalize_match_text(filename_source);
    let kind_text = normalize_match_text(&describe_kind(input));
    let content_text = normalize_match_text(input.local_text.as_deref().unwrap_or(""));

    let mut candidates: Vec<FingerprintCandidate> = Vec::new();
    for entry in entries {
        let mut filename_hit = false;
        let mut kind_hit = false;
        let mut content_hit = false;
        let mut raw_score = 0.0f64;

        for keyword in &entry.normalized_keywords {
            let in_filename = contains_keyword(&filename_text, keyword);
            let in_kind = contains_keyword(&kind_text, keyword);
            let in_content = !content_text.is_empty() && contains_keyword(&content_text, keyword);
            if !(in_filename || in_kind || in_content) {
                continue;
            }
            // Count each distinct keyword once, using its highest-weight field.
            if in_filename {
                filename_hit = true;
                raw_score += WEIGHT_FILENAME;
            } else if in_kind {
                kind_hit = true;
                raw_score += WEIGHT_KIND;
            } else {
                content_hit = true;
                raw_score += WEIGHT_CONTENT;
            }
            // `matched_fields` still records every field the keyword appeared
            // in, even when a higher-weight field supplied the score.
            if in_kind {
                kind_hit = true;
            }
            if in_content {
                content_hit = true;
            }
        }

        if raw_score <= 0.0 {
            continue;
        }
        let score = (raw_score / SCORE_DENOMINATOR).min(1.0);
        if score + FLOAT_EPSILON < min_score {
            continue;
        }
        let mut matched_fields: Vec<String> = Vec::new();
        if filename_hit {
            matched_fields.push("filename".to_string());
        }
        if kind_hit {
            matched_fields.push("kind".to_string());
        }
        if content_hit {
            matched_fields.push("content".to_string());
        }
        candidates.push(FingerprintCandidate {
            kb_id: entry.id.clone(),
            title: entry.title.clone(),
            score,
            source: entry.source.clone(),
            excerpt: entry.excerpt.clone(),
            material_version_id: Some(input.material_id.clone()),
            matched_fields,
            kb_ref: entry.identity.clone(),
        });
    }

    candidates.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.kb_id.cmp(&right.kb_id))
    });
    candidates.truncate(max_candidates);
    candidates
}

/// Score every KB entry against free text (for example an executor report)
/// using the content weight only. This is the text-oriented counterpart of
/// [`score_candidates`]: no filename/kind fields exist, so a hit contributes
/// `0.6` and one content hit scores `0.30`.
pub(super) fn score_text_candidates(
    entries: &[KbEntry],
    text: &str,
    min_score: f64,
    max_candidates: usize,
) -> Vec<FingerprintCandidate> {
    if max_candidates == 0 {
        return Vec::new();
    }
    let content_text = normalize_match_text(text);
    if content_text.is_empty() {
        return Vec::new();
    }
    let mut candidates: Vec<FingerprintCandidate> = Vec::new();
    for entry in entries {
        let mut hits = 0usize;
        for keyword in &entry.normalized_keywords {
            if contains_keyword(&content_text, keyword) {
                hits += 1;
            }
        }
        if hits == 0 {
            continue;
        }
        let raw_score = WEIGHT_CONTENT * hits as f64;
        let score = (raw_score / SCORE_DENOMINATOR).min(1.0);
        if score + FLOAT_EPSILON < min_score {
            continue;
        }
        candidates.push(FingerprintCandidate {
            kb_id: entry.id.clone(),
            title: entry.title.clone(),
            score,
            source: entry.source.clone(),
            excerpt: entry.excerpt.clone(),
            material_version_id: None,
            matched_fields: vec!["content".to_string()],
            kb_ref: entry.identity.clone(),
        });
    }
    candidates.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.kb_id.cmp(&right.kb_id))
    });
    candidates.truncate(max_candidates);
    candidates
}

/// Local backend entry point for free text (executor reports).
pub(super) fn match_text_local(
    config: &FingerprintConfig,
    entries: &[KbEntry],
    text: &str,
) -> FingerprintResult {
    let backend = "local-keyword";
    let candidates = score_text_candidates(entries, text, config.min_score, config.max_candidates);
    let status = if candidates.is_empty() {
        ModuleStatus::NoMatch
    } else {
        ModuleStatus::Ok
    };
    FingerprintResult {
        status,
        candidates,
        backend: backend.to_string(),
        error: None,
        duration_ms: 0,
        usage: None,
        external_calls: 0,
    }
}

/// Local backend entry point. Reads `input.local_text` (local-only data),
/// never performs network I/O and never falls back to another backend.
pub(super) fn match_local(
    config: &FingerprintConfig,
    entries: &[KbEntry],
    input: &FingerprintInput,
) -> FingerprintResult {
    let backend = "local-keyword";
    let candidates = score_candidates(entries, input, config.min_score, config.max_candidates);
    let status = if candidates.is_empty() {
        ModuleStatus::NoMatch
    } else {
        ModuleStatus::Ok
    };
    FingerprintResult {
        status,
        candidates,
        backend: backend.to_string(),
        error: None,
        duration_ms: 0,
        usage: None,
        external_calls: 0,
    }
}
