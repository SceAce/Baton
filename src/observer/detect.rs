//! Pattern and excerpt helpers for the Observer.
//!
//! Report text and attempt logs are untrusted input: they are only parsed as
//! plain text. Matched values are never executed and never written to the
//! application tracing log. Placeholder and example-looking tokens are *not*
//! filtered out — every candidate is shown to a human for confirmation or
//! exclusion.

use regex::Regex;
use std::sync::OnceLock;

/// Maximum number of characters kept in a stored excerpt.
pub const MAX_EXCERPT_CHARS: usize = 300;

/// Maximum number of attempt-log lines scanned for one report.
pub const MAX_LOG_LINES: usize = 20_000;

/// Maximum number of bytes read from one attempt log.
pub const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;

/// A flag-like token: 2..=32 ASCII identifier characters, then `{`, 1..=240
/// characters without braces or line breaks, then `}`.
///
/// Deliberately has no allow/deny list: `flag{example}`, `FLAG{placeholder}`,
/// `CTF{...}` and `DASCTF{...}` all match and must be judged by a human.
const CANDIDATE_PATTERN: &str = r"[A-Za-z][A-Za-z0-9_]{1,31}\{[^{}\r\n]{1,240}\}";

fn candidate_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(CANDIDATE_PATTERN).expect("candidate regex must compile"))
}

/// A candidate-like token found in free text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextCandidate {
    /// Matched token, e.g. `flag{example}` (prefix and braces preserved).
    pub value: String,
    /// Flattened and truncated context line containing the match (<= 300 chars).
    pub excerpt: String,
    /// 1-based line number within the scanned text.
    pub line: u32,
}

/// Map one character to a single-line display character (always 1:1 so match
/// offsets in the original line stay aligned with the flattened line).
fn flatten_char(ch: char) -> char {
    if ch == '\r'
        || ch == '\n'
        || ch == '\t'
        || ch == '\u{0085}'
        || ch == '\u{2028}'
        || ch == '\u{2029}'
        || ch.is_control()
    {
        ' '
    } else {
        ch
    }
}

/// Truncate to at most `max_chars` characters, appending an ellipsis when cut.
fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// Flatten newlines/control characters, collapse whitespace runs, trim and
/// truncate to [`MAX_EXCERPT_CHARS`]. Used for structured findings and explicit
/// candidate events, where no match offsets are available.
pub fn sanitize_excerpt(raw: &str) -> String {
    let flattened: String = raw.chars().map(flatten_char).collect();
    let collapsed = flattened.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, MAX_EXCERPT_CHARS)
}

/// Build a context excerpt around a regex match inside one line.
///
/// Lines that fit within the budget are kept whole (trimmed, newlines already
/// flattened). Longer lines are windowed around the match with leading/trailing
/// `…` markers, and the result never exceeds [`MAX_EXCERPT_CHARS`] characters.
fn excerpt_for_match(line: &str, match_start: usize, match_end: usize) -> String {
    let flat: Vec<char> = line.chars().map(flatten_char).collect();
    let total = flat.len();
    if total <= MAX_EXCERPT_CHARS {
        return flat.into_iter().collect::<String>().trim().to_string();
    }

    let match_start_chars = line[..match_start].chars().count().min(total);
    let match_end_chars = line[..match_end].chars().count().min(total);
    let match_len = match_end_chars.saturating_sub(match_start_chars);
    if match_len >= MAX_EXCERPT_CHARS {
        return flat[match_start_chars..match_start_chars + MAX_EXCERPT_CHARS]
            .iter()
            .collect();
    }

    // Reserve one character on each side when context is cut off, then pick a
    // window that contains the whole match and as much context as fits.
    let reserve_lead = usize::from(match_start_chars > 0);
    let reserve_trail = usize::from(match_end_chars < total);
    let content_len = (MAX_EXCERPT_CHARS - reserve_lead - reserve_trail).max(match_len);
    let mut begin = match_start_chars.saturating_sub((content_len - match_len) / 2);
    if begin + content_len > total {
        begin = total - content_len;
    }
    let finish = begin + content_len;

    let mut out = String::new();
    if begin > 0 {
        out.push('…');
    }
    out.extend(&flat[begin..finish]);
    if finish < total {
        out.push('…');
    }
    let out = out.trim().to_string();
    truncate_chars(&out, MAX_EXCERPT_CHARS)
}

/// True for C/C++ brace-initialization of a type-suffixed identifier with a
/// numeric literal, e.g. `uintptr_t{0}`, `int64_t{0x10}` or `size_t{12}`.
/// Those are code constructs, not flag candidates.
fn is_code_type_numeric_constructor(value: &str) -> bool {
    let Some(open) = value.find('{') else {
        return false;
    };
    if !value.ends_with('}') || open == 0 {
        return false;
    }
    let prefix = &value[..open];
    let inner = &value[open + 1..value.len() - 1];
    if !prefix.ends_with("_t")
        || !prefix
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        || !prefix
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic())
    {
        return false;
    }
    let body = inner
        .strip_prefix('+')
        .or_else(|| inner.strip_prefix('-'))
        .unwrap_or(inner);
    if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        !hex.is_empty() && hex.chars().all(|ch| ch.is_ascii_hexdigit())
    } else {
        !body.is_empty() && body.chars().all(|ch| ch.is_ascii_digit())
    }
}

/// True for common source-code constructs that happen to look like
/// `identifier{...}` (for example JavaScript `try{...}` or C++ `struct{...}`).
/// These are not flag candidates and would otherwise flood the candidate list.
fn is_code_construct(value: &str) -> bool {
    let Some(open) = value.find('{') else {
        return false;
    };
    if !value.ends_with('}') || open == 0 {
        return false;
    }
    let prefix = value[..open].to_ascii_lowercase();
    const CODE_KEYWORDS: &[&str] = &[
        "try",
        "catch",
        "if",
        "else",
        "for",
        "while",
        "switch",
        "function",
        "var",
        "let",
        "const",
        "return",
        "class",
        "new",
        "typeof",
        "throw",
        "do",
        "with",
        "case",
        "default",
        "import",
        "export",
        "async",
        "await",
        "yield",
        "struct",
        "enum",
        "union",
        "namespace",
        "using",
        "std",
        "auto",
        "void",
        "int",
        "char",
        "bool",
        "float",
        "double",
        "long",
        "short",
        "unsigned",
        "signed",
        "static",
        "constexpr",
        "template",
        "typename",
        "operator",
        "sizeof",
        "alignof",
        "decltype",
        "noexcept",
        "override",
        "final",
        "public",
        "private",
        "protected",
        "virtual",
        "inline",
        "extern",
        "volatile",
        "mutable",
        "friend",
        "explicit",
        "register",
        "thread_local",
        "goto",
        "break",
        "continue",
    ];
    if CODE_KEYWORDS.contains(&prefix.as_str()) {
        return true;
    }
    let inner = &value[open + 1..value.len() - 1];
    // Quotes, parentheses, semicolons and backslashes inside braces are strong
    // indicators of source code rather than a flag body.
    inner
        .chars()
        .any(|ch| matches!(ch, '"' | '\'' | '(' | ')' | ';' | '\\'))
}

fn scan_text_limited(text: &str, max_lines: Option<usize>) -> Vec<TextCandidate> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if max_lines.is_some_and(|limit| idx >= limit) {
            break;
        }
        let line_no = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        for found in candidate_regex().find_iter(line) {
            let value = found.as_str().trim().to_string();
            if value.is_empty() {
                continue;
            }
            if is_code_type_numeric_constructor(&value) || is_code_construct(&value) {
                continue;
            }
            let excerpt = excerpt_for_match(line, found.start(), found.end());
            out.push(TextCandidate {
                value,
                excerpt,
                line: line_no,
            });
        }
    }
    out
}

/// Find all flag-like candidates in free text (report fields, log content).
///
/// Matches are returned in text order with 1-based line numbers. The same value
/// occurring multiple times is reported each time; callers decide whether a
/// location-based dedupe is appropriate.
pub fn detect_candidates_in_text(text: &str) -> Vec<TextCandidate> {
    scan_text_limited(text, None)
}

/// Convenience wrapper returning only the matched candidate values.
pub fn detect_candidate_values(text: &str) -> Vec<String> {
    detect_candidates_in_text(text)
        .into_iter()
        .map(|candidate| candidate.value)
        .collect()
}

/// Scan attempt-log content with the [`MAX_LOG_LINES`] line cap.
pub(crate) fn scan_log_candidates(text: &str) -> Vec<TextCandidate> {
    scan_text_limited(text, Some(MAX_LOG_LINES))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_required_forms_including_placeholders_and_chinese_context() {
        let text = "\
example candidate: flag{demo_candidate}
CTF{placeholder}
DASCTF{test_flag_123}
FLAG{placeholder}
中文上下文：发现 flag{中文候选} 需要人工判断，以及 CTF{another_one}。
no match here: flag{} and just words";

        let found = detect_candidates_in_text(text);
        let values: Vec<&str> = found.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(
            values,
            vec![
                "flag{demo_candidate}",
                "CTF{placeholder}",
                "DASCTF{test_flag_123}",
                "FLAG{placeholder}",
                "flag{中文候选}",
                "CTF{another_one}",
            ]
        );
        assert_eq!(
            found.iter().map(|c| c.line).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5, 5]
        );
        for cand in &found {
            assert!(
                cand.excerpt.contains(&cand.value),
                "excerpt must contain match"
            );
            assert!(cand.excerpt.chars().count() <= MAX_EXCERPT_CHARS);
            assert!(!cand.excerpt.contains('\n'));
        }
        assert_eq!(found[0].excerpt, "example candidate: flag{demo_candidate}");
        assert_eq!(
            found[4].excerpt,
            "中文上下文：发现 flag{中文候选} 需要人工判断，以及 CTF{another_one}。"
        );
    }

    #[test]
    fn empty_braces_and_overlong_content_do_not_match() {
        let overlong = format!("flag{{{}}}", "a".repeat(241));
        assert!(detect_candidates_in_text("flag{}").is_empty());
        assert!(detect_candidates_in_text(&overlong).is_empty());
        assert!(detect_candidates_in_text("no braces here").is_empty());
    }

    #[test]
    fn long_lines_are_windowed_around_the_match() {
        let line = format!(
            "{} flag{{long_line_candidate}} {}",
            "x".repeat(400),
            "y".repeat(400)
        );
        let found = detect_candidates_in_text(&line);
        assert_eq!(found.len(), 1);
        let excerpt = &found[0].excerpt;
        assert!(excerpt.chars().count() <= MAX_EXCERPT_CHARS);
        assert!(excerpt.contains("flag{long_line_candidate}"));
        assert!(
            excerpt.starts_with('…'),
            "expected leading ellipsis: {excerpt}"
        );
        assert!(
            excerpt.ends_with('…'),
            "expected trailing ellipsis: {excerpt}"
        );
    }

    #[test]
    fn sanitize_excerpt_flattens_and_truncates() {
        assert_eq!(
            sanitize_excerpt("  line one\r\n\tline two  "),
            "line one line two"
        );
        let long = "a".repeat(500);
        let out = sanitize_excerpt(&long);
        assert_eq!(out.chars().count(), MAX_EXCERPT_CHARS);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn log_scanner_respects_line_cap_and_keeps_line_numbers() {
        let mut log = String::new();
        for i in 1..=MAX_LOG_LINES {
            if i == 10 || i == MAX_LOG_LINES {
                log.push_str(&format!("flag{{log_line_{i}}}\n"));
            } else {
                log.push_str("noise\n");
            }
        }
        log.push_str("flag{after_cap}\n");
        let found = scan_log_candidates(&log);
        let observed: Vec<(String, u32)> =
            found.iter().map(|c| (c.value.clone(), c.line)).collect();
        assert_eq!(
            observed,
            vec![
                ("flag{log_line_10}".to_string(), 10),
                (
                    format!("flag{{log_line_{}}}", MAX_LOG_LINES),
                    MAX_LOG_LINES as u32
                ),
            ]
        );
    }

    #[test]
    fn code_type_numeric_constructs_are_not_candidates() {
        let text = "\
auto p = uintptr_t{0};
int64_t{0x10} and size_t{12} and uintptr_t{-1}
real: flag{123} CTF{0} flag{demo_candidate} flag{local_placeholder_run_it_online}
mixed line: uintptr_t{0} flag{after_construct}";
        let found = detect_candidates_in_text(text);
        let values: Vec<&str> = found.iter().map(|c| c.value.as_str()).collect();
        assert_eq!(
            values,
            vec![
                "flag{123}",
                "CTF{0}",
                "flag{demo_candidate}",
                "flag{local_placeholder_run_it_online}",
                "flag{after_construct}",
            ]
        );
        assert_eq!(
            found.iter().map(|c| c.line).collect::<Vec<_>>(),
            vec![3, 3, 3, 3, 4]
        );
        // Actual type constructors must be skipped even alone.
        for skipped in ["uintptr_t{0}", "int64_t{0x10}", "size_t{12}"] {
            assert!(
                detect_candidates_in_text(skipped).is_empty(),
                "{skipped} should be filtered"
            );
        }
        // Numeric-looking flag prefixes that do not end in `_t` stay visible.
        for kept in ["flag{123}", "CTF{0}", "flag{demo_candidate}"] {
            assert_eq!(
                detect_candidate_values(kept),
                vec![kept.to_string()],
                "{kept} must be kept"
            );
        }
    }

    #[test]
    fn ignores_javascript_and_cpp_code_constructs() {
        let text = r#"
try{print(read("flag"))}
try{var s=read("flag");print("len="+s.length)}
if(x){y()}
struct Foo{int x;}
flag{real_candidate_123}
CTF{another_real}
"#;
        let values: Vec<String> = detect_candidate_values(text);
        assert_eq!(
            values,
            vec!["flag{real_candidate_123}", "CTF{another_real}"]
        );
    }
}
