//! Small pure helpers shared by all modules.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

pub fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}

pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn parse_rfc3339(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

pub fn elapsed_seconds_since(value: &str) -> u64 {
    parse_rfc3339(value)
        .map(|then| {
            let delta = Utc::now().signed_duration_since(then);
            delta.num_seconds().max(0) as u64
        })
        .unwrap_or(0)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_encode(&hasher.finalize())
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Deterministic JSON string with object keys sorted (serde_json maps are
/// already ordered, arrays keep their order).
pub fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (idx, key) in keys.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                out.push_str(&canonical_json(&map[*key]));
            }
            out.push('}');
            out
        }
        Value::Array(items) => {
            let mut out = String::from("[");
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json(item));
            }
            out.push(']');
            out
        }
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    }
}

pub fn hash_json<T: serde::Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(v) => sha256_hex(canonical_json(&v).as_bytes()),
        Err(_) => sha256_hex(b"<unserializable>"),
    }
}

/// Normalize a client-supplied filename into a safe basename.
///
/// Rejects empty names, path separators, `..`, NUL and control characters.
pub fn normalize_filename(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("文件名不能为空".into());
    }
    if raw.contains('\0') || raw.chars().any(|c| c.is_control()) {
        return Err("文件名包含非法控制字符".into());
    }
    // Accept both `/` and `\` as separators from uploads and keep only the
    // basename; any traversal path components make the upload suspicious.
    let replaced = raw.replace('\\', "/");
    let path = Path::new(&replaced);
    let mut components = path.components();
    let base = match components.next_back() {
        Some(Component::Normal(name)) => name.to_string_lossy().to_string(),
        _ => return Err("文件名不合法".into()),
    };
    if base == "." || base == ".." || base.is_empty() {
        return Err("文件名不合法".into());
    }
    if base.chars().count() > 200 {
        return Err("文件名过长（最多 200 个字符）".into());
    }
    Ok(base)
}

/// Join a relative path to a base, rejecting absolute paths and traversal.
pub fn safe_join(base: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err(format!("不允许绝对路径: {rel}"));
    }
    let mut out = PathBuf::from(base);
    for comp in rel_path.components() {
        match comp {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("路径越界: {rel}"));
            }
        }
    }
    Ok(out)
}

/// Count lines while preserving the meaning of a trailing newline.
///
/// `alpha\nbeta\nalpha\n` has 3 lines. An empty file has 0 lines.
pub fn count_lines_preserving_trailing_newline(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let mut lines = text.matches('\n').count() as u64;
    if !text.ends_with('\n') {
        lines += 1;
    }
    lines
}

/// Case-sensitive whitespace token frequencies (ordered by count desc, then
/// token asc for deterministic reports).
pub fn token_frequencies(text: &str) -> Vec<(String, u64)> {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for token in text.split_whitespace() {
        *counts.entry(token.to_string()).or_insert(0) += 1;
    }
    let mut out: Vec<(String, u64)> = counts.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

pub fn distinct_nonempty_lines(text: &str) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    for line in text.lines() {
        let trimmed = line.trim_end_matches('\r');
        if !trimmed.trim().is_empty() {
            seen.insert(trimmed.to_string());
        }
    }
    seen.into_iter().collect()
}

pub fn distinct_tokens(text: &str) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    for token in text.split_whitespace() {
        seen.insert(token.to_string());
    }
    seen.into_iter().collect()
}

pub fn printable_ratio(text: &str) -> f64 {
    if text.is_empty() {
        return 1.0;
    }
    let total = text.chars().count() as f64;
    let printable = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
        .count() as f64;
    printable / total
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

pub fn parse_boolish(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "true" | "1" | "yes" | "on"
    )
}

/// Normalize a follow-up request for "same request, different wording" reuse
/// detection. Semantic phrases are mapped to stable ASCII intent tokens so
/// close paraphrases compare equal while different intents do not.
pub fn semantic_tokens(question: &str) -> std::collections::BTreeSet<String> {
    let mut s = question.to_lowercase();
    let replacements: &[(&str, &str)] = &[
        ("不同内容", " distinct "),
        ("不一样的内容", " distinct "),
        ("不重复的内容", " distinct "),
        ("去重", " distinct "),
        ("unique", " distinct "),
        ("distinct", " distinct "),
        ("多少种", " count "),
        ("多少个", " count "),
        ("多少行", " lines count "),
        ("多少字", " chars count "),
        ("多少次", " count "),
        ("有多少", " count "),
        ("有几个", " count "),
        ("有几行", " lines count "),
        ("数量", " count "),
        ("几个", " count "),
        ("几种", " count "),
        ("行数", " lines "),
        ("词频", " freq "),
        ("频率", " freq "),
        ("出现次数", " freq count "),
        ("出现几次", " freq count "),
        ("出现", " freq "),
        ("lines", " lines "),
        ("line count", " lines count "),
        ("frequency", " freq "),
        ("frequencies", " freq "),
        ("count", " count "),
        ("how many", " count "),
        ("total", " count "),
        ("统计", " stats "),
        ("分析", " analyze "),
    ];
    for (from, to) in replacements {
        s = s.replace(from, to);
    }
    let stop: std::collections::BTreeSet<&str> = [
        "the",
        "a",
        "an",
        "is",
        "are",
        "what",
        "which",
        "of",
        "in",
        "to",
        "for",
        "please",
        "tell",
        "me",
        "can",
        "you",
        "do",
        "does",
        "and",
        "or",
        "it",
        "this",
        "that",
        "how",
        "many",
        "there",
        "text",
        "file",
        "content",
        "contents",
        "number",
        "numbers",
        "count",
        "counts",
        "line",
        "lines",
        "freq",
        "stats",
        "analyze",
        "distinct",
        "total",
        "statistics",
    ]
    .into_iter()
    .collect();
    let mut tokens = std::collections::BTreeSet::new();
    let mut current = String::new();
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            current.push(ch);
        } else if !current.is_empty() {
            let tok = current
                .trim_matches(|c: char| c == '_' || c == '-')
                .to_string();
            if !tok.is_empty() && !stop.contains(tok.as_str()) {
                tokens.insert(tok);
            }
            current.clear();
        }
    }
    if !current.is_empty() {
        let tok = current
            .trim_matches(|c: char| c == '_' || c == '-')
            .to_string();
        if !tok.is_empty() && !stop.contains(tok.as_str()) {
            tokens.insert(tok);
        }
    }
    // Keep semantic intent tokens that were excluded from the generic stop
    // list above (they carry the actual question intent).
    for intent in [
        "distinct", "count", "lines", "freq", "chars", "stats", "analyze",
    ] {
        if s.contains(&format!(" {intent} ")) {
            tokens.insert(intent.to_string());
        }
    }
    tokens
}

fn char_bigrams(text: &str) -> std::collections::BTreeSet<String> {
    let cleaned: String = text
        .chars()
        .filter(|c| {
            !c.is_whitespace()
                && !matches!(
                    c,
                    '？' | '?'
                        | '。'
                        | '.'
                        | '，'
                        | ','
                        | '！'
                        | '!'
                        | '：'
                        | ':'
                        | '；'
                        | ';'
                        | '、'
                )
        })
        .collect();
    let chars: Vec<char> = cleaned.chars().collect();
    let mut out = std::collections::BTreeSet::new();
    if chars.len() == 1 {
        out.insert(chars[0].to_string());
    }
    for pair in chars.windows(2) {
        out.insert(pair.iter().collect());
    }
    out
}

fn dice(a: &std::collections::BTreeSet<String>, b: &std::collections::BTreeSet<String>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    (2.0 * inter) / (a.len() as f64 + b.len() as f64)
}

/// Similarity in `[0, 1]` used to decide whether a repeated follow-up is only
/// a rewording of the previous question.
pub fn question_similarity(a: &str, b: &str) -> f64 {
    let ta = semantic_tokens(a);
    let tb = semantic_tokens(b);
    let has_semantic = |set: &std::collections::BTreeSet<String>| {
        set.iter().any(|t| {
            matches!(
                t.as_str(),
                "distinct" | "count" | "lines" | "freq" | "chars" | "stats" | "analyze"
            )
        })
    };
    if has_semantic(&ta) || has_semantic(&tb) {
        if ta.is_empty() || tb.is_empty() {
            return 0.0;
        }
        let inter = ta.intersection(&tb).count() as f64;
        let union = ta.union(&tb).count() as f64;
        return if union == 0.0 { 0.0 } else { inter / union };
    }
    // Chinese-only fallback: ignore common polite fillers and compare bigrams.
    let clean = |q: &str| {
        let mut s = q.to_lowercase();
        for filler in [
            "请问",
            "请告诉我",
            "请",
            "麻烦",
            "帮我",
            "一下",
            "告诉我",
            "是多少",
            "是什么",
            "有多少",
            "多少",
            "的",
            "了",
            "吗",
            "呢",
            "啊",
            "？",
            "?",
            "。",
            ".",
            "，",
            ",",
        ] {
            s = s.replace(filler, "");
        }
        s
    };
    dice(&char_bigrams(&clean(a)), &char_bigrams(&clean(b)))
}

/// Whether two follow-up questions are close enough to reuse the previous
/// conclusion.
pub fn is_reworded_request(previous: &str, current: &str) -> bool {
    let p = previous.trim();
    let c = current.trim();
    if p.is_empty() || c.is_empty() {
        return false;
    }
    if p == c {
        return true;
    }
    question_similarity(p, c) >= 0.74
}

/// Format a byte count for human-readable summaries.
pub fn human_bytes(size: u64) -> String {
    if size < 1024 {
        format!("{size} B")
    } else if size < 1024 * 1024 {
        format!("{:.1} KiB", size as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", size as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_newline_line_count() {
        assert_eq!(
            count_lines_preserving_trailing_newline("alpha\nbeta\nalpha\n"),
            3
        );
        assert_eq!(count_lines_preserving_trailing_newline("alpha\nbeta"), 2);
        assert_eq!(count_lines_preserving_trailing_newline("a\n\n"), 2);
        assert_eq!(count_lines_preserving_trailing_newline(""), 0);
    }

    #[test]
    fn frequencies_for_demo() {
        let text = "alpha\nbeta\nalpha\n";
        let freq = token_frequencies(text);
        assert_eq!(freq, vec![("alpha".into(), 2), ("beta".into(), 1)]);
        assert_eq!(distinct_tokens(text).len(), 2);
        assert_eq!(distinct_nonempty_lines(text).len(), 2);
    }

    #[test]
    fn filename_safety() {
        assert_eq!(normalize_filename("input.txt").unwrap(), "input.txt");
        assert_eq!(normalize_filename("dir/input.txt").unwrap(), "input.txt");
        assert_eq!(normalize_filename("..\\input.txt").unwrap(), "input.txt");
        assert!(normalize_filename("../..").is_err());
        assert!(normalize_filename("").is_err());
    }

    #[test]
    fn safe_join_blocks_traversal() {
        let base = Path::new("/tmp/base");
        assert_eq!(
            safe_join(base, "a/b.txt").unwrap(),
            PathBuf::from("/tmp/base/a/b.txt")
        );
        assert!(safe_join(base, "../b.txt").is_err());
        assert!(safe_join(base, "/etc/passwd").is_err());
    }

    #[test]
    fn paraphrase_similarity() {
        assert!(is_reworded_request(
            "不同内容的数量是多少？",
            "请告诉我不同内容一共有多少种？"
        ));
        assert!(is_reworded_request(
            "不同内容的数量是多少？",
            "不同内容的数量是多少"
        ));
        assert!(!is_reworded_request(
            "不同内容的数量是多少？",
            "一共有多少行？"
        ));
        assert!(!is_reworded_request("alpha 出现几次？", "beta 出现几次？"));
    }

    #[test]
    fn canonical_json_sorts_keys() {
        let a: Value = serde_json::from_str(r#"{"b":1,"a":{"d":2,"c":[1,2]}}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"a":{"c":[1,2],"d":2},"b":1}"#).unwrap();
        assert_eq!(canonical_json(&a), canonical_json(&b));
    }
}
