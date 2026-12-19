//! Outbound sharing and redaction.
//!
//! External content is untrusted, and secrets or private markers must never be
//! sent to external services or written to application logs. Every module that
//! leaves the machine runs its outbound text through these helpers.

use crate::types::SharePolicy;
use regex::Regex;
use std::sync::OnceLock;

const CANDIDATE_TOKEN: &str = "[REDACTED_CANDIDATE]";
const SECRET_TOKEN: &str = "[REDACTED_SECRET]";
const PRIVATE_TOKEN: &str = "[REDACTED_PRIVATE]";

fn flag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Catch flag-like tokens (`flag{...}`, `DASCTF{...}`, `ctf{...}`) as
        // well as placeholder candidates that must still be judged by a human.
        Regex::new(r"[A-Za-z][A-Za-z0-9_]{1,31}\{[^{}\r\n]{1,240}\}").expect("flag regex")
    })
}

fn secret_res() -> &'static [Regex] {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    RES.get_or_init(|| {
        vec![
            Regex::new(r"(?i)Bearer\s+[A-Za-z0-9._~+/=-]{8,}").expect("bearer regex"),
            Regex::new(r"sk-[A-Za-z0-9_-]{8,}").expect("sk regex"),
            Regex::new(r"sk-ant-[A-Za-z0-9_-]{8,}").expect("sk-ant regex"),
            Regex::new(r"AKIA[0-9A-Z]{16}").expect("aws regex"),
            Regex::new(r"gh[pousr]_[A-Za-z0-9]{16,}").expect("github regex"),
            Regex::new(r"xox[baprs]-[A-Za-z0-9-]{10,}").expect("slack regex"),
            Regex::new(
                r#"(?i)\b(api[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret|secret[_-]?key|token|secret|password|passwd|pwd)\b\s*[:=]\s*["']?[^\s"',;]{4,}["']?"#,
            )
            .expect("kv secret regex"),
            Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----")
                .expect("pem regex"),
        ]
    })
}

/// Sanitize arbitrary untrusted text before sending it to an external service
/// or writing it to an application log.
pub fn sanitize_text(policy: &SharePolicy, text: &str) -> String {
    let mut out = text.to_string();

    // Problem-specific private markers (longest first to avoid partial masking).
    let mut markers: Vec<&String> = policy
        .private_markers
        .iter()
        .filter(|m| m.trim().len() >= 2)
        .collect();
    markers.sort_by_key(|m| std::cmp::Reverse(m.len()));
    for marker in markers {
        out = out.replace(marker.as_str(), PRIVATE_TOKEN);
        if marker.len() >= 3 {
            let escaped = regex::escape(marker);
            if let Ok(re) = Regex::new(&format!("(?i){escaped}")) {
                out = re.replace_all(&out, PRIVATE_TOKEN).into_owned();
            }
        }
    }

    // Secret-shaped strings.
    for re in secret_res() {
        out = re
            .replace_all(&out, |caps: &regex::Captures<'_>| {
                if let Some(key) = caps.get(1) {
                    // Keep the key name so the redaction remains understandable.
                    format!("{}=[REDACTED_SECRET]", key.as_str())
                } else {
                    SECRET_TOKEN.to_string()
                }
            })
            .into_owned();
    }

    // Candidate-like tokens, including example/placeholder candidates.
    out = flag_re().replace_all(&out, CANDIDATE_TOKEN).into_owned();
    out
}

/// Sanitize a query assembled for a public search engine.
pub fn sanitize_query(policy: &SharePolicy, query: &str) -> String {
    let sanitized = sanitize_text(policy, query);
    let mut cleaned = String::new();
    let mut last_space = false;
    for ch in sanitized.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !last_space {
                cleaned.push(' ');
                last_space = true;
            }
        } else {
            cleaned.push(ch);
            last_space = false;
        }
    }
    let trimmed = cleaned.trim();
    let mut truncated: String = trimmed.chars().take(600).collect();
    if truncated.len() < trimmed.len() {
        truncated.push_str(" …");
    }
    truncated
}

/// Sanitize text intended for application logs (no bodies, no secrets).
pub fn sanitize_for_log(policy: &SharePolicy, text: &str) -> String {
    sanitize_text(policy, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_keys_markers_and_candidates() {
        let policy = SharePolicy::new(vec!["PRIVATE_MARKER_X".into()]);
        let raw = "use sk-test-1234567890abcdef and PRIVATE_MARKER_X; token=supersecret; flag{demo_candidate}";
        let out = sanitize_text(&policy, raw);
        assert!(!out.contains("sk-test-1234567890abcdef"));
        assert!(!out.contains("PRIVATE_MARKER_X"));
        assert!(!out.contains("supersecret"));
        assert!(!out.contains("flag{demo_candidate}"));
        assert!(out.contains("[REDACTED_CANDIDATE]"));
        assert!(out.contains("[REDACTED_PRIVATE]"));
    }

    #[test]
    fn placeholder_candidates_are_still_redacted() {
        let policy = SharePolicy::default();
        let out = sanitize_text(&policy, "sample: flag{this_is_an_example}");
        assert!(!out.contains("this_is_an_example"));
        assert!(out.contains("[REDACTED_CANDIDATE]"));
    }

    #[test]
    fn query_sanitization_collapses_whitespace() {
        let policy = SharePolicy::default();
        let out = sanitize_query(&policy, "  hello\n\n world   token=abcd1234 ");
        assert_eq!(out, "hello world token=[REDACTED_SECRET]");
    }
}
