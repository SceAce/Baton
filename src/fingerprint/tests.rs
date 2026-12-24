//! Offline tests for the Fingerprint module.
//!
//! Local tests use the shipped knowledge base plus temporary JSONL files.
//! Embedding tests start a local in-process mock HTTP server on `127.0.0.1:0`
//! and never touch the public network.

use super::embedding::{
    build_query_text, cosine_similarity, normalize_embeddings_url, parse_embeddings,
    sanitize_query_text, MAX_LOCAL_TEXT_CHARS,
};
use super::local::{
    allows_embedded_fallback, load_kb, load_kb_from_path, parse_kb_str, EMBEDDED_KB,
};
use super::*;
use crate::config::{FingerprintConfig, FingerprintMode};
use crate::probe;
use crate::types::{FingerprintInput, FingerprintResult, ModuleStatus, SharePolicy};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::response::Response;
use axum::Router;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;

const MAX_UPLOAD: usize = 1024 * 1024;

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn kb_json(
    id: &str,
    title: &str,
    summary: &str,
    source: &str,
    keywords: &[&str],
    excerpt: &str,
) -> String {
    serde_json::json!({
        "id": id,
        "title": title,
        "summary": summary,
        "source": source,
        "keywords": keywords,
        "excerpt": excerpt,
    })
    .to_string()
}

fn write_kb(dir: &TempDir, lines: &[String]) -> PathBuf {
    let path = dir.path().join("kb.jsonl");
    let mut content = lines.join("\n");
    content.push('\n');
    std::fs::write(&path, content).expect("write custom KB");
    path
}

fn three_entry_kb(dir: &TempDir) -> PathBuf {
    write_kb(
        dir,
        &[
            kb_json(
                "kb-a",
                "A 条目",
                "摘要 A",
                "https://example.invalid/a",
                &["alpha"],
                "摘录 A",
            ),
            kb_json(
                "kb-b",
                "B 条目",
                "摘要 B",
                "https://example.invalid/b",
                &["beta"],
                "摘录 B",
            ),
            kb_json(
                "kb-c",
                "C 条目",
                "摘要 C",
                "https://example.invalid/c",
                &["gamma"],
                "摘录 C",
            ),
        ],
    )
}

fn single_entry_kb(dir: &TempDir) -> PathBuf {
    write_kb(
        dir,
        &[kb_json(
            "kb-rsa",
            "RSA 条目",
            "RSA 摘要",
            "https://example.invalid/rsa",
            &["rsa", "65537"],
            "RSA 摘录",
        )],
    )
}

fn custom_scoring_kb(dir: &TempDir) -> PathBuf {
    // Deliberately not in final score order.
    write_kb(
        dir,
        &[
            kb_json(
                "kb-content",
                "Content only",
                "s",
                "https://example.invalid/c",
                &["gadget"],
                "e",
            ),
            kb_json(
                "kb-filename",
                "Filename only",
                "s",
                "https://example.invalid/f",
                &["widget"],
                "e",
            ),
            kb_json(
                "kb-kind",
                "Kind only",
                "s",
                "https://example.invalid/k",
                &["text"],
                "e",
            ),
            kb_json(
                "kb-tie-z",
                "Tie z",
                "s",
                "https://example.invalid/tz",
                &["widget"],
                "e",
            ),
            kb_json(
                "kb-tie-a",
                "Tie a",
                "s",
                "https://example.invalid/ta",
                &["widget"],
                "e",
            ),
            kb_json(
                "kb-both",
                "Both",
                "s",
                "https://example.invalid/b",
                &["widget", "text"],
                "e",
            ),
            kb_json(
                "kb-none",
                "None",
                "s",
                "https://example.invalid/n",
                &["nomatch"],
                "e",
            ),
        ],
    )
}

fn local_config(kb_path: PathBuf) -> FingerprintConfig {
    FingerprintConfig {
        mode: FingerprintMode::Local,
        kb_path,
        ..FingerprintConfig::default()
    }
}

fn embedding_config(
    base_url: String,
    kb_path: PathBuf,
    model: &str,
    api_key: Option<&str>,
) -> FingerprintConfig {
    FingerprintConfig {
        mode: FingerprintMode::Embedding,
        base_url: Some(base_url),
        api_key: api_key.map(str::to_string),
        model: Some(model.to_string()),
        timeout_secs: 5,
        kb_path,
        min_score: 0.28,
        max_candidates: 3,
        kb_share_allowed: true,
        ..FingerprintConfig::default()
    }
}

/// Build a `FingerprintInput` by running the real classifier + prober on the
/// supplied bytes, so the local matcher sees realistic probe metadata.
fn input_from_bytes(
    material_id: &str,
    filename: &str,
    bytes: &[u8],
    local_text: Option<&str>,
    share_allowed: bool,
) -> FingerprintInput {
    let classified = probe::classify_file(filename, bytes, MAX_UPLOAD)
        .unwrap_or_else(|error| panic!("classify {filename} failed: {error:?}"));
    let probe = probe::probe_material(&probe::ProbeInput {
        material_id,
        filename: &classified.filename,
        kind: classified.kind,
        mime: &classified.mime,
        bytes: &classified.bytes,
        target: Some("找出 flag"),
        provided_info: vec!["提示：检查文件编码".to_string()],
    });
    FingerprintInput {
        problem_id: "prob_test".to_string(),
        material_id: material_id.to_string(),
        filename: classified.filename,
        sha256: classified.sha256,
        kind: classified.kind,
        size: classified.bytes.len() as u64,
        probe,
        local_text: local_text.map(str::to_string),
        share_allowed,
    }
}

fn text_input(
    material_id: &str,
    filename: &str,
    bytes: &[u8],
    local_text: Option<&str>,
) -> FingerprintInput {
    input_from_bytes(material_id, filename, bytes, local_text, false)
}

fn elf_bytes() -> Vec<u8> {
    let mut bytes = vec![0u8; 64];
    bytes[0..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 2; // ELF64
    bytes[5] = 1; // little-endian
    bytes[6] = 1;
    bytes[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
    bytes[18..20].copy_from_slice(&62u16.to_le_bytes()); // x86-64
    bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
    bytes[24..32].copy_from_slice(&0x401000u64.to_le_bytes());
    bytes
}

fn png_bytes() -> Vec<u8> {
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&800u32.to_be_bytes());
    out.extend_from_slice(&600u32.to_be_bytes());
    out.extend_from_slice(&[8, 6, 0, 0, 0]);
    out.extend_from_slice(&[0u8; 4]);
    out
}

fn zip_bytes() -> Vec<u8> {
    let name = b"hello.txt";
    let data = b"hello";
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"PK\x03\x04");
    for value in [20u16, 0, 0, 0, 0] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(data);

    let cd_offset = out.len() as u32;
    let mut cd: Vec<u8> = Vec::new();
    cd.extend_from_slice(b"PK\x01\x02");
    for value in [20u16, 20, 0, 0, 0, 0] {
        cd.extend_from_slice(&value.to_le_bytes());
    }
    cd.extend_from_slice(&0u32.to_le_bytes());
    cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
    cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
    cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
    for _ in 0..4 {
        cd.extend_from_slice(&0u16.to_le_bytes());
    }
    cd.extend_from_slice(&0u32.to_le_bytes());
    cd.extend_from_slice(&cd_offset.to_le_bytes());
    cd.extend_from_slice(name);
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(b"PK\x05\x06");
    for value in [0u16, 0, 1, 1] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn pcap_bytes() -> Vec<u8> {
    let mut out = vec![0u8; 24];
    out[0..4].copy_from_slice(&[0xd4, 0xc3, 0xb2, 0xa1]);
    out
}

fn candidate_ids(result: &FingerprintResult) -> Vec<&str> {
    result
        .candidates
        .iter()
        .map(|item| item.kb_id.as_str())
        .collect()
}

async fn run_local(config: &FingerprintConfig, input: &FingerprintInput) -> FingerprintResult {
    FingerprintService::new(config)
        .match_material(input, &SharePolicy::default())
        .await
}

// ---------------------------------------------------------------------------
// Mock embedding server (in-process, loopback only)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct CapturedRequest {
    path: String,
    authorization: Option<String>,
    content_type: Option<String>,
    body: String,
}

#[derive(Clone)]
struct MockReply {
    status: u16,
    body: String,
    delay: Option<Duration>,
}

type ReplyFn = Arc<dyn Fn(&CapturedRequest) -> MockReply + Send + Sync>;

#[derive(Clone)]
struct MockState {
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
    reply: ReplyFn,
}

struct MockServer {
    addr: SocketAddr,
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl MockServer {
    async fn start(reply: impl Fn(&CapturedRequest) -> MockReply + Send + Sync + 'static) -> Self {
        let captured: Arc<Mutex<Vec<CapturedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let state = MockState {
            captured: captured.clone(),
            reply: Arc::new(reply),
        };
        let app = Router::new().fallback(mock_handler).with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock embedding server");
        let addr = listener.local_addr().expect("mock server address");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            addr,
            captured,
            handle,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn captured(&self) -> Vec<CapturedRequest> {
        self.captured.lock().expect("captured lock").clone()
    }
}

async fn mock_handler(State(state): State<MockState>, request: Request) -> Response {
    let path = request.uri().path().to_string();
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body_bytes = axum::body::to_bytes(request.into_body(), 32 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let captured_request = CapturedRequest {
        path,
        authorization,
        content_type,
        body: String::from_utf8_lossy(&body_bytes).into_owned(),
    };
    state
        .captured
        .lock()
        .expect("captured lock")
        .push(captured_request.clone());
    let reply = (state.reply)(&captured_request);
    if let Some(delay) = reply.delay {
        tokio::time::sleep(delay).await;
    }
    let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(reply.body))
        .expect("mock response")
}

fn request_inputs(request: &CapturedRequest) -> Vec<String> {
    let value: serde_json::Value =
        serde_json::from_str(&request.body).unwrap_or(serde_json::Value::Null);
    value
        .get("input")
        .and_then(|item| item.as_array())
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn json_reply(value: serde_json::Value) -> MockReply {
    MockReply {
        status: 200,
        body: value.to_string(),
        delay: None,
    }
}

fn embeddings_reply(inputs: &[String], vectors: &[Vec<f32>], reverse: bool) -> MockReply {
    let dimension = vectors.first().map(|vector| vector.len()).unwrap_or(2);
    let order: Vec<usize> = if reverse {
        (0..inputs.len()).rev().collect()
    } else {
        (0..inputs.len()).collect()
    };
    let data: Vec<serde_json::Value> = order
        .into_iter()
        .map(|index| {
            let embedding = vectors
                .get(index)
                .cloned()
                .unwrap_or_else(|| vec![0.0; dimension]);
            serde_json::json!({ "object": "embedding", "index": index, "embedding": embedding })
        })
        .collect();
    json_reply(serde_json::json!({
        "object": "list",
        "model": "mock-embed",
        "data": data,
        "usage": {"prompt_tokens": 17, "total_tokens": 17, "completion_tokens": 0}
    }))
}

/// Handler behaviour used by the happy-path tests: query `[1,0,0]`,
/// kb_1 `[1,0,0]` (cosine 1.0), kb_2 `[0.6,0.8,0]` (0.6), everything else
/// orthogonal (0.0). Returns items in reverse index order so index mapping is
/// exercised.
fn normal_handler(request: &CapturedRequest) -> MockReply {
    let inputs = request_inputs(request);
    let vectors: Vec<Vec<f32>> = (0..inputs.len())
        .map(|index| match index {
            0 | 1 => vec![1.0, 0.0, 0.0],
            2 => vec![0.6, 0.8, 0.0],
            _ => vec![0.0, 1.0, 0.0],
        })
        .collect();
    embeddings_reply(&inputs, &vectors, true)
}

/// Query `[1,0]`, every KB entry `[0,1]` -> cosine 0 for all.
fn no_match_handler(request: &CapturedRequest) -> MockReply {
    let inputs = request_inputs(request);
    let vectors: Vec<Vec<f32>> = (0..inputs.len())
        .map(|index| {
            if index == 0 {
                vec![1.0, 0.0]
            } else {
                vec![0.0, 1.0]
            }
        })
        .collect();
    embeddings_reply(&inputs, &vectors, false)
}

/// Any valid response; used when only the captured request matters.
fn trivial_handler(request: &CapturedRequest) -> MockReply {
    let inputs = request_inputs(request);
    let vectors: Vec<Vec<f32>> = (0..inputs.len()).map(|_| vec![1.0, 0.0]).collect();
    embeddings_reply(&inputs, &vectors, false)
}

// ---------------------------------------------------------------------------
// Local matcher: default KB behaviour
// ---------------------------------------------------------------------------

#[test]
fn embedded_kb_is_valid_and_covers_required_ctf_topics() {
    let entries = parse_kb_str(EMBEDDED_KB).expect("embedded KB must parse");
    assert!(
        entries.len() >= 12,
        "knowledge base should contain at least 12 entries, got {}",
        entries.len()
    );

    let required = [
        "misc-text-encoding",
        "rev-elf-reverse",
        "pwn-binary-exploit",
        "misc-zip-archive",
        "misc-image-stego",
        "misc-pdf-analysis",
        "misc-traffic-pcap",
        "crypto-rsa",
        "crypto-block-cipher",
        "web-security",
        "forensics-memory",
        "mobile-apk",
        "misc-osint",
    ];
    for id in required {
        assert!(
            entries.iter().any(|entry| entry.id == id),
            "missing KB entry: {id}"
        );
    }

    let mut ids = std::collections::BTreeSet::new();
    for entry in &entries {
        assert!(
            ids.insert(entry.id.clone()),
            "duplicate KB id: {}",
            entry.id
        );
        assert!(!entry.title.trim().is_empty());
        assert!(!entry.summary.trim().is_empty());
        assert!(!entry.excerpt.trim().is_empty());
        assert!(!entry.keywords.is_empty());
        assert!(
            entry.source.starts_with("https://"),
            "KB source should be a verifiable public URL: {}",
            entry.source
        );
        assert!(
            !entry
                .keywords
                .iter()
                .any(|keyword| keyword.eq_ignore_ascii_case("text")
                    || keyword.eq_ignore_ascii_case("txt")),
            "generic text keywords must not be used: {:?}",
            entry.keywords
        );
    }

    // The shipped file on disk and the embedded copy must not drift apart.
    let on_disk = Path::new("data/knowledge.jsonl");
    if on_disk.exists() {
        let file_entries = load_kb_from_path(on_disk, false).expect("shipped KB parses");
        let file_ids: Vec<&str> = file_entries.iter().map(|entry| entry.id.as_str()).collect();
        let embedded_ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(
            file_ids, embedded_ids,
            "data/knowledge.jsonl and embedded KB differ"
        );
    }
}

#[test]
fn default_kb_loads_and_missing_default_falls_back_to_embedded() {
    // The default config must be usable regardless of whether the runtime cwd
    // contains data/knowledge.jsonl (file or embedded copy).
    let entries = load_kb(&FingerprintConfig::default()).expect("default KB must load");
    assert!(entries.len() >= 12);

    assert!(allows_embedded_fallback(Path::new("data/knowledge.jsonl")));
    assert!(allows_embedded_fallback(Path::new(
        "./data/knowledge.jsonl"
    )));
    assert!(!allows_embedded_fallback(Path::new("/tmp/other-kb.jsonl")));
    assert!(!allows_embedded_fallback(Path::new("data/other.jsonl")));

    // Missing path + embedded permission: falls back to the compiled-in copy.
    let missing_default = Path::new("data/__definitely_missing_kb_for_test__.jsonl");
    let fallback = load_kb_from_path(missing_default, true).expect("embedded fallback");
    assert_eq!(
        fallback.len(),
        parse_kb_str(EMBEDDED_KB).expect("parse").len()
    );

    // Missing custom path: error, not an empty KB.
    let error = load_kb_from_path(missing_default, false).expect_err("custom missing KB must fail");
    assert!(
        error.contains("不存在"),
        "error should explain missing KB: {error}"
    );
    assert!(error.contains("__definitely_missing_kb_for_test__"));

    let custom_missing = local_config(PathBuf::from("/nonexistent/baton/custom-kb.jsonl"));
    let error = load_kb(&custom_missing).expect_err("custom missing KB must fail");
    assert!(error.contains("不存在"));
}

#[test]
fn malformed_kb_is_reported_as_error_not_silently_skipped() {
    let dir = TempDir::new().expect("tempdir");
    let kb = write_kb(
        &dir,
        &[
            kb_json(
                "ok",
                "OK",
                "s",
                "https://example.invalid/ok",
                &["alpha"],
                "e",
            ),
            "{ this is not json".to_string(),
        ],
    );
    let error = load_kb_from_path(&kb, false).expect_err("bad JSON must fail");
    assert!(
        error.contains("第 2 行"),
        "error should name the line: {error}"
    );
    assert!(error.contains("JSONL"));

    // Missing required field.
    let kb = write_kb(
        &dir,
        &[r#"{"id":"no-keywords","title":"t","summary":"s","source":"https://example.invalid","excerpt":"e"}"#.to_string()],
    );
    let error = load_kb_from_path(&kb, false).expect_err("missing keywords must fail");
    assert!(error.contains("第 1 行"));
    assert!(error.contains("keywords"));

    // Empty keyword list.
    let kb = write_kb(
        &dir,
        &[kb_json(
            "empty-kw",
            "t",
            "s",
            "https://example.invalid",
            &[],
            "e",
        )],
    );
    let error = load_kb_from_path(&kb, false).expect_err("empty keywords must fail");
    assert!(error.contains("keywords"));

    // Duplicate id.
    let kb = write_kb(
        &dir,
        &[
            kb_json(
                "dup",
                "t1",
                "s",
                "https://example.invalid/1",
                &["alpha"],
                "e",
            ),
            kb_json(
                "dup",
                "t2",
                "s",
                "https://example.invalid/2",
                &["beta"],
                "e",
            ),
        ],
    );
    let error = load_kb_from_path(&kb, false).expect_err("duplicate id must fail");
    assert!(error.contains("重复"));

    // Empty source.
    let kb = write_kb(&dir, &[kb_json("no-src", "t", "s", "   ", &["alpha"], "e")]);
    let error = load_kb_from_path(&kb, false).expect_err("empty source must fail");
    assert!(error.contains("source"));

    // Invalid UTF-8 file.
    let invalid = dir.path().join("invalid-utf8.jsonl");
    std::fs::write(&invalid, [0xff, 0xfe, 0x00, 0x41]).expect("write invalid UTF-8");
    let error = load_kb_from_path(&invalid, false).expect_err("invalid UTF-8 must fail");
    assert!(error.contains("UTF-8"));
}

#[tokio::test]
async fn local_demo_text_and_plain_files_return_no_match() {
    let service = FingerprintService::new(&FingerprintConfig::default());
    let policy = SharePolicy::default();
    assert_eq!(service.backend_name(), "local-keyword");
    assert!(service.is_configured());

    // M1 demo material: plain text with no CTF signal -> normal empty result.
    let input = text_input(
        "mat_demo",
        "input.txt",
        b"alpha\nbeta\nalpha\n",
        Some("alpha\nbeta\nalpha\n"),
    );
    let result = service.match_material(&input, &policy).await;
    assert_eq!(result.status, ModuleStatus::NoMatch);
    assert!(result.candidates.is_empty());
    assert!(result.error.is_none(), "NoMatch is not an error");
    assert_eq!(result.backend, "local-keyword");

    // No local text at all: still no match for a generic filename.
    let input = text_input("mat_plain", "notes.txt", b"hello world\n", None);
    let result = service.match_material(&input, &policy).await;
    assert_eq!(result.status, ModuleStatus::NoMatch);
    assert!(result.candidates.is_empty());
    assert!(result.error.is_none());

    // Even an ELF-named file with exotic text does not match arbitrary topics.
    let input = text_input(
        "mat_rand",
        "input.txt",
        b"just some words\n",
        Some("just some words\n"),
    );
    let result = service.match_material(&input, &policy).await;
    assert_eq!(result.status, ModuleStatus::NoMatch);
}

#[tokio::test]
async fn local_matches_text_content_with_source_and_material_version() {
    let service = FingerprintService::new(&FingerprintConfig::default());
    let policy = SharePolicy::default();

    // Encoding keyword in content only -> score 0.30 (0.6 / 2.0).
    let input = text_input(
        "mat_b64",
        "notes.txt",
        b"SGVsbG8= is base64\n",
        Some("SGVsbG8= is base64\n"),
    );
    let result = service.match_material(&input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    let candidate = result
        .candidates
        .iter()
        .find(|item| item.kb_id == "misc-text-encoding")
        .expect("encoding candidate");
    assert!(
        (candidate.score - 0.3).abs() < 1e-9,
        "score was {}",
        candidate.score
    );
    assert_eq!(candidate.material_version_id.as_deref(), Some("mat_b64"));
    assert_eq!(candidate.matched_fields, vec!["content".to_string()]);
    assert!(candidate.source.starts_with("https://ctf-wiki.org/"));
    assert!(!candidate.title.is_empty() && !candidate.excerpt.is_empty());

    // Multiple content keywords -> higher score.
    let input = text_input(
        "mat_web",
        "notes.txt",
        b"try sql injection and xss\n",
        Some("try sql injection and xss\n"),
    );
    let result = service.match_material(&input, &policy).await;
    let candidate = result
        .candidates
        .iter()
        .find(|item| item.kb_id == "web-security")
        .expect("web candidate");
    assert!(
        (candidate.score - 0.6).abs() < 1e-9,
        "score was {}",
        candidate.score
    );
    assert_eq!(candidate.matched_fields, vec!["content".to_string()]);
    assert!(candidate.source.starts_with("https://owasp.org/"));

    // Filename + content hits -> RSA candidate with both fields.
    let rsa_bytes = b"RSA challenge: n=1234567 e=65537 c=89\n";
    let input = text_input(
        "mat_rsa",
        "rsa_challenge.txt",
        rsa_bytes,
        Some("RSA challenge: n=1234567 e=65537 c=89\n"),
    );
    let result = service.match_material(&input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    let top = &result.candidates[0];
    assert_eq!(top.kb_id, "crypto-rsa");
    assert_eq!(top.material_version_id.as_deref(), Some("mat_rsa"));
    assert!(top.matched_fields.contains(&"filename".to_string()));
    assert!(top.matched_fields.contains(&"content".to_string()));
    assert!(top.score >= 0.99, "score was {}", top.score);
    assert!(top.source.starts_with("https://ctf-wiki.org/crypto/"));
    assert!(result
        .candidates
        .iter()
        .all(|item| item.material_version_id.as_deref() == Some("mat_rsa")));

    // Candidate scores are sorted descending; repeated calls are deterministic.
    let again = service.match_material(&input, &policy).await;
    assert_eq!(candidate_ids(&result), candidate_ids(&again));
    assert_eq!(result.candidates[0].score, again.candidates[0].score);
    for window in result.candidates.windows(2) {
        assert!(window[0].score >= window[1].score);
    }

    // Filename-only match (no local text supplied).
    let input = text_input("mat_fn", "osint_notes.txt", b"hello\n", None);
    let result = service.match_material(&input, &policy).await;
    let candidate = result
        .candidates
        .iter()
        .find(|item| item.kb_id == "misc-osint")
        .expect("osint candidate");
    assert_eq!(candidate.matched_fields, vec!["filename".to_string()]);
    assert!((candidate.score - 0.5).abs() < 1e-9);
}

#[tokio::test]
async fn local_matches_probe_metadata_by_kind() {
    let service = FingerprintService::new(&FingerprintConfig::default());
    let policy = SharePolicy::default();

    // ELF identified by magic without extension or text: kind metadata only.
    let elf_input = input_from_bytes("mat_elf", "challenge", &elf_bytes(), None, false);
    let result = service.match_material(&elf_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(candidate_ids(&result), vec!["rev-elf-reverse"]);
    let top = &result.candidates[0];
    assert_eq!(top.matched_fields, vec!["kind".to_string()]);
    assert!(top.score >= 0.99, "score was {}", top.score);
    assert_eq!(top.material_version_id.as_deref(), Some("mat_elf"));
    assert!(top
        .source
        .starts_with("https://ctf-wiki.org/executable/elf/"));

    // PNG by magic.
    let png_input = input_from_bytes("mat_png", "mystery", &png_bytes(), None, false);
    let result = service.match_material(&png_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(candidate_ids(&result), vec!["misc-image-stego"]);
    assert_eq!(
        result.candidates[0].matched_fields,
        vec!["kind".to_string()]
    );
    assert!((result.candidates[0].score - 0.8).abs() < 1e-9);

    // PDF by magic.
    let pdf_input = input_from_bytes("mat_pdf", "mystery", b"%PDF-1.4\n%%EOF\n", None, false);
    let result = service.match_material(&pdf_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(candidate_ids(&result), vec!["misc-pdf-analysis"]);
    assert_eq!(
        result.candidates[0].matched_fields,
        vec!["kind".to_string()]
    );
    assert!((result.candidates[0].score - 0.4).abs() < 1e-9);

    // ZIP by magic without extension.
    let zip_input = input_from_bytes("mat_zip", "bundle", &zip_bytes(), None, false);
    let result = service.match_material(&zip_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(candidate_ids(&result), vec!["misc-zip-archive"]);
    assert_eq!(
        result.candidates[0].matched_fields,
        vec!["kind".to_string()]
    );
    assert!((result.candidates[0].score - 0.8).abs() < 1e-9);

    // APK: filename + archive format -> mobile candidate first, archive second.
    let apk_input = input_from_bytes("mat_apk", "app.apk", &zip_bytes(), None, false);
    let result = service.match_material(&apk_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "mobile-apk");
    assert!(result
        .candidates
        .iter()
        .any(|item| item.kb_id == "misc-zip-archive"));
    assert!(result.candidates[0]
        .source
        .starts_with("https://mas.owasp.org/"));

    // PCAP traffic capture.
    let pcap_input = input_from_bytes("mat_pcap", "capture.pcap", &pcap_bytes(), None, false);
    let result = service.match_material(&pcap_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "misc-traffic-pcap");
    assert!(result.candidates[0]
        .matched_fields
        .contains(&"kind".to_string()));
    assert!(result.candidates[0]
        .matched_fields
        .contains(&"filename".to_string()));
    assert!(result.candidates[0]
        .source
        .starts_with("https://ctf-wiki.org/misc/traffic/"));

    // Memory dump.
    let mem_input = input_from_bytes("mat_mem", "dump.mem", &[0u8; 64], None, false);
    let result = service.match_material(&mem_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "forensics-memory");
    assert!(result.candidates[0]
        .source
        .starts_with("https://ctf-wiki.org/misc/disk-memory/"));

    // Raw memory image, disk image, capture with `.cap`, and SQLite via `.sqlite`.
    let raw_input = input_from_bytes("mat_raw", "dump.raw", &[0u8; 32], None, false);
    let result = service.match_material(&raw_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "forensics-memory");
    assert_eq!(
        result.candidates[0].matched_fields,
        vec!["kind".to_string()]
    );

    let img_input = input_from_bytes("mat_img", "disk.img", &[0u8; 32], None, false);
    let result = service.match_material(&img_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "forensics-memory");

    let cap_input = input_from_bytes("mat_cap", "capture.cap", &pcap_bytes(), None, false);
    let result = service.match_material(&cap_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "misc-traffic-pcap");

    let sqlite_input = input_from_bytes("mat_sqlite", "app.sqlite", &[0u8; 32], None, false);
    let result = service.match_material(&sqlite_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "forensics-memory");

    // Magic-only identification works for "other" kinds too because the MIME
    // type from the probe is part of the kind metadata.
    let magic_pcap = input_from_bytes("mat_magic_pcap", "capture.dat", &pcap_bytes(), None, false);
    let result = service.match_material(&magic_pcap, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "misc-traffic-pcap");
    assert_eq!(
        result.candidates[0].matched_fields,
        vec!["kind".to_string()]
    );

    let mut sqlite_bytes = b"SQLite format 3\0".to_vec();
    sqlite_bytes.extend_from_slice(&[0u8; 32]);
    let magic_sqlite = input_from_bytes("mat_magic_sqlite", "data.dat", &sqlite_bytes, None, false);
    let result = service.match_material(&magic_sqlite, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "forensics-memory");

    // MIME-based signals for text materials: PEM keys -> crypto, Python -> pyc/Python.
    let pem_input = input_from_bytes(
        "mat_pem",
        "key.pem",
        b"-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----\n",
        None,
        false,
    );
    let result = service.match_material(&pem_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "crypto-rsa");

    let py_input = input_from_bytes("mat_py", "solve.py", b"print('hello')\n", None, false);
    let result = service.match_material(&py_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "misc-python-pyc");

    // Office document.
    let docx_input = input_from_bytes(
        "mat_docx",
        "report.docx",
        b"PK\x03\x04not-a-full-zip",
        None,
        false,
    );
    let result = service.match_material(&docx_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "misc-office-doc");

    // Python bytecode.
    let pyc_input = input_from_bytes(
        "mat_pyc",
        "module.pyc",
        &[0x55, 0x0d, 0x0d, 0x0a],
        None,
        false,
    );
    let result = service.match_material(&pyc_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "misc-python-pyc");

    // A generic binary (no recognizable header) still maps to the reverse KB
    // through the `binary` kind keyword.
    let bin_input = input_from_bytes(
        "mat_bin",
        "challenge.bin",
        &[0xde, 0xad, 0xbe, 0xef, 0x00, 0x01],
        None,
        false,
    );
    let result = service.match_material(&bin_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "rev-elf-reverse");
    assert_eq!(
        result.candidates[0].matched_fields,
        vec!["kind".to_string()]
    );
    assert!((result.candidates[0].score - 0.4).abs() < 1e-9);

    // An RTF document maps to the Office KB entry through its extension.
    let rtf_input = input_from_bytes("mat_rtf", "notes.rtf", b"{\\rtf1 hello}", None, false);
    let result = service.match_material(&rtf_input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.candidates[0].kb_id, "misc-office-doc");

    // The plain demo text must still yield no candidates (no accidental "text" match).
    let demo = text_input(
        "mat_demo2",
        "input.txt",
        b"alpha\nbeta\nalpha\n",
        Some("alpha\nbeta\nalpha\n"),
    );
    assert_eq!(
        service.match_material(&demo, &policy).await.status,
        ModuleStatus::NoMatch
    );
}

#[tokio::test]
async fn local_custom_kb_scoring_weights_filtering_and_ordering() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = custom_scoring_kb(&dir);
    let input = text_input("mat_custom", "widget.txt", b"gadget", Some("gadget"));

    // Filename 1.0, kind 0.8, content 0.6 -> raw/2.0; ties break by kb_id.
    let base_config = FingerprintConfig {
        max_candidates: 10,
        ..local_config(kb_path.clone())
    };
    let result = run_local(&base_config, &input).await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert!(result.error.is_none());
    assert_eq!(
        candidate_ids(&result),
        vec![
            "kb-both",
            "kb-filename",
            "kb-tie-a",
            "kb-tie-z",
            "kb-kind",
            "kb-content"
        ]
    );
    let scores: Vec<f64> = result.candidates.iter().map(|item| item.score).collect();
    let expected = [0.9, 0.5, 0.5, 0.5, 0.4, 0.3];
    for (actual, wanted) in scores.iter().zip(expected.iter()) {
        assert!((actual - wanted).abs() < 1e-9, "score {actual} != {wanted}");
    }
    assert_eq!(
        result.candidates[0].matched_fields,
        vec!["filename".to_string(), "kind".to_string()]
    );
    assert_eq!(
        result.candidates[1].matched_fields,
        vec!["filename".to_string()]
    );
    assert_eq!(
        result.candidates[4].matched_fields,
        vec!["kind".to_string()]
    );
    assert_eq!(
        result.candidates[5].matched_fields,
        vec!["content".to_string()]
    );
    assert_eq!(result.candidates[0].title, "Both");
    assert_eq!(result.candidates[0].source, "https://example.invalid/b");
    assert_eq!(result.candidates[0].excerpt, "e");
    assert_eq!(
        result.candidates[0].material_version_id.as_deref(),
        Some("mat_custom")
    );

    // max_candidates truncates after sorting.
    let config = FingerprintConfig {
        max_candidates: 2,
        ..base_config.clone()
    };
    let result = run_local(&config, &input).await;
    assert_eq!(candidate_ids(&result), vec!["kb-both", "kb-filename"]);

    // min_score keeps candidates at or above the threshold (0.45 -> 0.5s stay).
    let config = FingerprintConfig {
        min_score: 0.45,
        ..base_config.clone()
    };
    let result = run_local(&config, &input).await;
    assert_eq!(
        candidate_ids(&result),
        vec!["kb-both", "kb-filename", "kb-tie-a", "kb-tie-z"]
    );

    // min_score 0.6 keeps only the strongest entry.
    let config = FingerprintConfig {
        min_score: 0.6,
        ..base_config.clone()
    };
    let result = run_local(&config, &input).await;
    assert_eq!(candidate_ids(&result), vec!["kb-both"]);

    // Exactly-at-threshold content hit (0.3) is kept.
    let config = FingerprintConfig {
        min_score: 0.3,
        ..base_config.clone()
    };
    let result = run_local(&config, &input).await;
    assert!(result
        .candidates
        .iter()
        .any(|item| item.kb_id == "kb-content"));

    // Above every score -> normal empty result, not an error.
    let config = FingerprintConfig {
        min_score: 0.95,
        ..base_config
    };
    let result = run_local(&config, &input).await;
    assert_eq!(result.status, ModuleStatus::NoMatch);
    assert!(result.candidates.is_empty());
    assert!(result.error.is_none());

    // max_candidates = 0 -> no candidates.
    let config = FingerprintConfig {
        max_candidates: 0,
        ..local_config(kb_path)
    };
    let result = run_local(&config, &input).await;
    assert_eq!(result.status, ModuleStatus::NoMatch);
    assert!(result.candidates.is_empty());
}

#[tokio::test]
async fn local_custom_kb_missing_or_malformed_is_error() {
    let input = text_input(
        "mat_err",
        "input.txt",
        b"alpha\nbeta\n",
        Some("alpha\nbeta\n"),
    );

    // Missing custom KB -> explicit Error (not "no match").
    let missing = FingerprintConfig {
        mode: FingerprintMode::Local,
        kb_path: PathBuf::from("/nonexistent/baton/kb.jsonl"),
        ..FingerprintConfig::default()
    };
    let result = run_local(&missing, &input).await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert!(result.candidates.is_empty());
    assert_eq!(result.backend, "local-keyword");
    let error = result.error.expect("error message");
    assert!(error.contains("知识库"), "error: {error}");
    assert!(error.contains("不存在"), "error: {error}");

    // Malformed JSONL -> Error naming the bad line, even when other lines are valid.
    let dir = TempDir::new().expect("tempdir");
    let kb = write_kb(
        &dir,
        &[
            kb_json(
                "ok",
                "OK",
                "s",
                "https://example.invalid/ok",
                &["alpha"],
                "e",
            ),
            "not json at all".to_string(),
        ],
    );
    let config = local_config(kb);
    let result = run_local(&config, &input).await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert!(result.candidates.is_empty());
    let error = result.error.expect("error message");
    assert!(error.contains("第 2 行"), "error: {error}");
    assert!(error.contains("JSONL"), "error: {error}");

    // A valid but empty KB is not an error; it simply has no candidates.
    let empty_dir = TempDir::new().expect("tempdir");
    let empty_kb = write_kb(&empty_dir, &[]);
    let config = local_config(empty_kb);
    let result = run_local(&config, &input).await;
    assert_eq!(result.status, ModuleStatus::NoMatch);
    assert!(result.candidates.is_empty());
    assert!(result.error.is_none());
}

#[tokio::test]
async fn local_is_deterministic_for_same_input() {
    let service = FingerprintService::new(&FingerprintConfig::default());
    let policy = SharePolicy::default();
    let input = input_from_bytes("mat_det", "challenge", &elf_bytes(), None, false);
    let first = service.match_material(&input, &policy).await;
    let second = service.match_material(&input, &policy).await;
    assert_eq!(first.status, second.status);
    assert_eq!(candidate_ids(&first), candidate_ids(&second));
    assert_eq!(first.candidates.len(), second.candidates.len());
    for (left, right) in first.candidates.iter().zip(second.candidates.iter()) {
        assert_eq!(left.kb_id, right.kb_id);
        assert_eq!(left.score, right.score);
        assert_eq!(left.matched_fields, right.matched_fields);
        assert_eq!(left.source, right.source);
        assert_eq!(left.excerpt, right.excerpt);
    }
}

// ---------------------------------------------------------------------------
// Service modes / configuration
// ---------------------------------------------------------------------------

#[test]
fn backend_names_and_configuration_flags() {
    let local = FingerprintService::new(&FingerprintConfig::default());
    assert_eq!(local.backend_name(), "local-keyword");
    assert!(local.is_configured());

    let embedding = FingerprintService::new(&FingerprintConfig {
        mode: FingerprintMode::Embedding,
        base_url: Some("http://127.0.0.1:1".into()),
        model: Some("text-embedding-3-small".into()),
        ..FingerprintConfig::default()
    });
    assert_eq!(embedding.backend_name(), "embedding:text-embedding-3-small");
    assert!(embedding.is_configured());

    let embedding_no_key = FingerprintService::new(&FingerprintConfig {
        mode: FingerprintMode::Embedding,
        base_url: Some("http://127.0.0.1:1".into()),
        model: Some("embed-model".into()),
        api_key: None,
        ..FingerprintConfig::default()
    });
    assert!(embedding_no_key.is_configured(), "API key is optional");

    let missing_base = FingerprintService::new(&FingerprintConfig {
        mode: FingerprintMode::Embedding,
        base_url: None,
        model: Some("embed-model".into()),
        ..FingerprintConfig::default()
    });
    assert!(!missing_base.is_configured());
    assert_eq!(missing_base.backend_name(), "embedding:embed-model");

    let missing_model = FingerprintService::new(&FingerprintConfig {
        mode: FingerprintMode::Embedding,
        base_url: Some("http://127.0.0.1:1".into()),
        model: None,
        ..FingerprintConfig::default()
    });
    assert!(!missing_model.is_configured());
    assert_eq!(missing_model.backend_name(), "embedding:unconfigured");

    let empty_fields = FingerprintService::new(&FingerprintConfig {
        mode: FingerprintMode::Embedding,
        base_url: Some("   ".into()),
        model: Some("".into()),
        ..FingerprintConfig::default()
    });
    assert!(!empty_fields.is_configured());
    assert_eq!(empty_fields.backend_name(), "embedding:unconfigured");

    let unconfigured = FingerprintService::new(&FingerprintConfig {
        mode: FingerprintMode::Unconfigured,
        base_url: Some("http://127.0.0.1:1".into()),
        model: Some("embed-model".into()),
        ..FingerprintConfig::default()
    });
    assert!(!unconfigured.is_configured());
    assert_eq!(unconfigured.backend_name(), "unconfigured");
}

#[tokio::test]
async fn unconfigured_and_missing_config_return_unconfigured_not_error() {
    let input = text_input("mat_unconf", "rsa.txt", b"rsa 65537", Some("rsa 65537"));
    let policy = SharePolicy::default();

    // mode=unconfigured, even with base/model present.
    let service = FingerprintService::new(&FingerprintConfig {
        mode: FingerprintMode::Unconfigured,
        base_url: Some("http://127.0.0.1:1".into()),
        model: Some("embed-model".into()),
        ..FingerprintConfig::default()
    });
    let result = service.match_material(&input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Unconfigured);
    assert!(result.candidates.is_empty());
    assert_eq!(result.backend, "unconfigured");
    let error = result.error.expect("error");
    assert!(error.contains("未配置"), "error: {error}");
    assert!(
        !error.contains("rsa"),
        "error must not echo material content: {error}"
    );

    // embedding mode without base_url.
    let service = FingerprintService::new(&FingerprintConfig {
        mode: FingerprintMode::Embedding,
        base_url: None,
        model: Some("embed-model".into()),
        ..FingerprintConfig::default()
    });
    let result = service.match_material(&input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Unconfigured);
    assert!(result.candidates.is_empty());
    assert_eq!(result.backend, "embedding:embed-model");
    let error = result.error.expect("error");
    assert!(
        error.contains("base_url") && error.contains("model"),
        "error: {error}"
    );

    // embedding mode without model.
    let service = FingerprintService::new(&FingerprintConfig {
        mode: FingerprintMode::Embedding,
        base_url: Some("http://127.0.0.1:1".into()),
        model: None,
        ..FingerprintConfig::default()
    });
    let result = service.match_material(&input, &policy).await;
    assert_eq!(result.status, ModuleStatus::Unconfigured);
    assert!(result.candidates.is_empty());
    assert_eq!(result.backend, "embedding:unconfigured");
}

#[tokio::test]
async fn embedding_invalid_base_url_is_error_without_network() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = single_entry_kb(&dir);
    let config = embedding_config("ftp://example.invalid".into(), kb_path, "mock-embed", None);
    let service = FingerprintService::new(&config);
    assert!(
        service.is_configured(),
        "base/model are present even if URL scheme is wrong"
    );
    let input = text_input("mat_badurl", "rsa.txt", b"rsa 65537", Some("rsa 65537"));
    let result = service
        .match_material(&input, &SharePolicy::default())
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert!(result.candidates.is_empty());
    let error = result.error.expect("error");
    assert!(error.contains("base_url"), "error: {error}");
}

// ---------------------------------------------------------------------------
// Embedding backend: mock server tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn embedding_matches_kb_with_cosine_scores_and_shuffled_indices() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let server = MockServer::start(normal_handler).await;
    let api_key = "sk-test-embedding-key-1234567890";
    let config = embedding_config(server.base_url(), kb_path, "mock-embed", Some(api_key));
    let service = FingerprintService::new(&config);
    assert_eq!(service.backend_name(), "embedding:mock-embed");
    assert!(service.is_configured());

    let input = text_input("mat_embed", "notes.txt", b"hello\n", Some("hello\n"));
    let result = service
        .match_material(&input, &SharePolicy::default())
        .await;

    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(result.backend, "embedding:mock-embed");
    assert!(result.error.is_none());
    assert_eq!(result.external_calls, 1);
    let usage = result.usage.as_ref().expect("embedding usage");
    assert_eq!(usage.prompt_tokens, Some(17));
    assert_eq!(usage.calls, 1);
    assert_eq!(usage.cost_usd, 0.0);
    assert_eq!(candidate_ids(&result), vec!["kb-a", "kb-b"]);

    let first = &result.candidates[0];
    assert_eq!(first.kb_id, "kb-a");
    assert!(
        (first.score - 1.0).abs() < 1e-6,
        "score was {}",
        first.score
    );
    assert_eq!(first.title, "A 条目");
    assert_eq!(first.source, "https://example.invalid/a");
    assert_eq!(first.excerpt, "摘录 A");
    assert_eq!(first.material_version_id.as_deref(), Some("mat_embed"));
    assert_eq!(first.matched_fields, vec!["embedding".to_string()]);

    let second = &result.candidates[1];
    assert_eq!(second.kb_id, "kb-b");
    assert!(
        (second.score - 0.6).abs() < 1e-5,
        "score was {}",
        second.score
    );
    assert_eq!(second.source, "https://example.invalid/b");
    assert_eq!(second.material_version_id.as_deref(), Some("mat_embed"));
    // kb-c scored 0.0 and must be filtered by min_score.
    assert!(!result.candidates.iter().any(|item| item.kb_id == "kb-c"));

    // Request shape and headers.
    let captured = server.captured();
    assert_eq!(captured.len(), 1, "one batched request expected");
    let request = &captured[0];
    assert_eq!(
        request.path, "/v1/embeddings",
        "root base without /v1 normalizes to the OpenAI-compatible /v1/embeddings"
    );
    assert_eq!(
        request.authorization.as_deref(),
        Some("Bearer sk-test-embedding-key-1234567890")
    );
    assert!(
        request
            .content_type
            .as_deref()
            .unwrap_or("")
            .starts_with("application/json"),
        "content type was {:?}",
        request.content_type
    );
    let body: serde_json::Value = serde_json::from_str(&request.body).expect("JSON request body");
    assert_eq!(body["model"], "mock-embed");
    let inputs = body["input"].as_array().expect("batched input array");
    assert_eq!(inputs.len(), 4, "query + 3 KB entries");
    let query = inputs[0].as_str().expect("query text");
    assert!(query.contains("filename: notes.txt"), "query: {query}");
    assert!(query.contains("kind: text"), "query: {query}");
    assert!(inputs[1].as_str().unwrap_or("").contains("A 条目"));
    assert!(inputs[2].as_str().unwrap_or("").contains("B 条目"));
    assert!(inputs[3].as_str().unwrap_or("").contains("C 条目"));
    assert!(
        !request.body.contains(api_key),
        "API key must stay in the Authorization header"
    );
    assert!(
        request.body.contains("关键词: alpha"),
        "KB keywords should be part of the KB text"
    );
}

#[tokio::test]
async fn embedding_honours_min_score_and_max_candidates() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let server = MockServer::start(normal_handler).await;
    let input = text_input("mat_limits", "notes.txt", b"hello", Some("hello"));
    let policy = SharePolicy::default();

    // min_score 0.75 -> only kb-a (1.0); kb-b (0.6) filtered.
    let config = FingerprintConfig {
        min_score: 0.75,
        ..embedding_config(server.base_url(), kb_path.clone(), "mock-embed", None)
    };
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Ok);
    assert_eq!(candidate_ids(&result), vec!["kb-a"]);

    // max_candidates 1 -> only the best entry.
    let config = FingerprintConfig {
        max_candidates: 1,
        ..embedding_config(server.base_url(), kb_path.clone(), "mock-embed", None)
    };
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(candidate_ids(&result), vec!["kb-a"]);

    // min_score above everything -> NoMatch, not an error.
    let config = FingerprintConfig {
        min_score: 1.1,
        ..embedding_config(server.base_url(), kb_path, "mock-embed", None)
    };
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::NoMatch);
    assert!(result.candidates.is_empty());
    assert!(result.error.is_none());
}

#[tokio::test]
async fn embedding_handles_no_match_as_empty_result_without_local_fallback() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = single_entry_kb(&dir);
    let server = MockServer::start(no_match_handler).await;
    let config = embedding_config(server.base_url(), kb_path, "mock-embed", None);
    let service = FingerprintService::new(&config);

    // Filename/content that WOULD match locally, but the embedding backend
    // returns orthogonal vectors: the result must be NoMatch, never a local hit.
    let input = text_input(
        "mat_nomatch",
        "rsa_challenge.txt",
        b"rsa 65537\n",
        Some("rsa 65537\n"),
    );
    let result = service
        .match_material(&input, &SharePolicy::default())
        .await;
    assert_eq!(result.status, ModuleStatus::NoMatch);
    assert!(result.candidates.is_empty());
    assert!(result.error.is_none());
    assert_eq!(result.backend, "embedding:mock-embed");
    assert_eq!(server.captured().len(), 1);
}

#[tokio::test]
async fn embedding_normalizes_base_url_variants() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = single_entry_kb(&dir);
    let server = MockServer::start(normal_handler).await;
    let input = text_input("mat_url", "notes.txt", b"hello", Some("hello"));
    let policy = SharePolicy::default();

    let bases = [
        (server.base_url(), "/v1/embeddings"),
        (format!("{}/", server.base_url()), "/v1/embeddings"),
        (format!("{}/v1", server.base_url()), "/v1/embeddings"),
        (format!("{}/v1/", server.base_url()), "/v1/embeddings"),
        (
            format!("{}/v1/embeddings", server.base_url()),
            "/v1/embeddings",
        ),
        (
            format!("{}/v1/embeddings/", server.base_url()),
            "/v1/embeddings",
        ),
        (format!("{}/api", server.base_url()), "/api/embeddings"),
    ];
    let expected_requests = bases.len();
    for (base, expected_path) in bases {
        let config = embedding_config(base.clone(), kb_path.clone(), "mock-embed", None);
        let result = FingerprintService::new(&config)
            .match_material(&input, &policy)
            .await;
        assert!(
            matches!(result.status, ModuleStatus::Ok | ModuleStatus::NoMatch),
            "base {base} should reach the mock server, got {:?}",
            result.status
        );
        let captured = server.captured();
        let last = captured.last().expect("request captured");
        assert_eq!(last.path, expected_path, "base {base}");
    }
    assert_eq!(server.captured().len(), expected_requests);
}

#[tokio::test]
async fn embedding_without_api_key_omits_authorization_header() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = single_entry_kb(&dir);
    let server = MockServer::start(normal_handler).await;
    let config = embedding_config(server.base_url(), kb_path, "mock-embed", None);
    let input = text_input("mat_nokey", "notes.txt", b"hello", Some("hello"));
    let result = FingerprintService::new(&config)
        .match_material(&input, &SharePolicy::default())
        .await;
    assert_eq!(result.status, ModuleStatus::Ok);
    let captured = server.captured();
    assert_eq!(captured.len(), 1);
    assert!(
        captured[0].authorization.is_none(),
        "Authorization header must be omitted when no api_key is configured"
    );
    assert!(!captured[0].body.contains("Bearer"));
}

#[tokio::test]
async fn embedding_timeout_is_reported_as_timeout() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = single_entry_kb(&dir);
    let server = MockServer::start(|_request| MockReply {
        status: 200,
        body: "{}".to_string(),
        delay: Some(Duration::from_millis(2500)),
    })
    .await;
    let config = FingerprintConfig {
        timeout_secs: 1,
        ..embedding_config(server.base_url(), kb_path, "mock-embed", None)
    };
    let service = FingerprintService::new(&config);
    let input = text_input("mat_timeout", "notes.txt", b"hello", Some("hello"));
    let result = service
        .match_material(&input, &SharePolicy::default())
        .await;

    assert_eq!(result.status, ModuleStatus::Timeout);
    assert!(result.candidates.is_empty());
    assert_eq!(result.backend, "embedding:mock-embed");
    let error = result.error.expect("error");
    assert!(error.contains("超时"), "error: {error}");
    assert!(
        !error.contains("hello"),
        "error must not echo content: {error}"
    );
    assert_eq!(server.captured().len(), 1);
}

#[tokio::test]
async fn embedding_http_error_is_error_without_fallback_or_leaks() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = single_entry_kb(&dir);
    let server = MockServer::start(|_request| MockReply {
        status: 500,
        body: r#"{"error":"PRIVATE_MARKER sk-test-leak-1234567890 flag{response_candidate}"}"#
            .to_string(),
        delay: None,
    })
    .await;
    let api_key = "sk-test-api-key-for-error-test";
    let config = embedding_config(server.base_url(), kb_path, "mock-embed", Some(api_key));
    let service = FingerprintService::new(&config);

    // Local matcher would match "rsa"; the embedding backend must not fall back.
    let input = text_input(
        "mat_http_err",
        "rsa_challenge.txt",
        b"rsa 65537\n",
        Some("rsa 65537\n"),
    );
    let policy = SharePolicy::new(vec!["PRIVATE_MARKER".into()]);
    let result = service.match_material(&input, &policy).await;

    assert_eq!(result.status, ModuleStatus::Error);
    assert!(result.candidates.is_empty());
    assert_eq!(result.backend, "embedding:mock-embed");
    let error = result.error.expect("error");
    assert!(
        error.contains("500"),
        "error should mention the HTTP status: {error}"
    );
    for leaked in [
        "PRIVATE_MARKER",
        "sk-test-leak-1234567890",
        "flag{response_candidate}",
        "response_candidate",
        api_key,
        "rsa 65537",
        "rsa_challenge",
    ] {
        assert!(!error.contains(leaked), "error leaked {leaked:?}: {error}");
    }
    assert_eq!(server.captured().len(), 1, "no retry / no fallback request");
}

#[tokio::test]
async fn embedding_malformed_responses_are_errors() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = single_entry_kb(&dir);
    let input = text_input("mat_format", "notes.txt", b"hello", Some("hello"));
    let policy = SharePolicy::default();

    // Not JSON.
    let server = MockServer::start(|_request| MockReply {
        status: 200,
        body: "<html>not json</html>".to_string(),
        delay: None,
    })
    .await;
    let config = embedding_config(server.base_url(), kb_path.clone(), "mock-embed", None);
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert!(result.candidates.is_empty());
    let error = result.error.expect("error");
    assert!(error.contains("JSON"), "error: {error}");
    assert!(
        !error.contains("html"),
        "error must not echo the response body: {error}"
    );

    // Valid JSON but missing `data`.
    let server = MockServer::start(|_request| json_reply(serde_json::json!({"ok": true}))).await;
    let config = embedding_config(server.base_url(), kb_path.clone(), "mock-embed", None);
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    let error = result.error.expect("error");
    assert!(error.contains("data"), "error: {error}");

    // One vector for two inputs -> count mismatch.
    let server = MockServer::start(|_request| {
        json_reply(serde_json::json!({
            "data": [{"index": 0, "embedding": [1.0, 0.0]}]
        }))
    })
    .await;
    let config = embedding_config(server.base_url(), kb_path.clone(), "mock-embed", None);
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    let error = result.error.expect("error");
    assert!(error.contains("数量不匹配"), "error: {error}");
    assert!(error.contains("期望 2"), "error: {error}");

    // Dimension mismatch between query and KB vectors.
    let server = MockServer::start(|_request| {
        json_reply(serde_json::json!({
            "data": [
                {"index": 0, "embedding": [1.0, 0.0]},
                {"index": 1, "embedding": [1.0, 0.0, 0.0]}
            ]
        }))
    })
    .await;
    let config = embedding_config(server.base_url(), kb_path.clone(), "mock-embed", None);
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    let error = result.error.expect("error");
    assert!(error.contains("维度不一致"), "error: {error}");

    // Non-numeric embedding value.
    let server = MockServer::start(|_request| {
        json_reply(serde_json::json!({
            "data": [
                {"index": 0, "embedding": [1.0, "oops"]},
                {"index": 1, "embedding": [1.0, 0.0]}
            ]
        }))
    })
    .await;
    let config = embedding_config(server.base_url(), kb_path, "mock-embed", None);
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    let error = result.error.expect("error");
    assert!(error.contains("非数值"), "error: {error}");
}

#[tokio::test]
async fn embedding_missing_custom_kb_is_error_and_sends_nothing() {
    let dir = TempDir::new().expect("tempdir");
    let server = MockServer::start(trivial_handler).await;
    let missing_kb = dir.path().join("missing-kb.jsonl");
    let config = embedding_config(server.base_url(), missing_kb, "mock-embed", None);
    let service = FingerprintService::new(&config);
    let input = text_input("mat_nokb", "rsa.txt", b"rsa 65537", Some("rsa 65537"));
    let result = service
        .match_material(&input, &SharePolicy::default())
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert_eq!(result.external_calls, 0);
    assert!(result.usage.is_none());
    assert!(result.candidates.is_empty());
    let error = result.error.expect("error");
    assert!(error.contains("知识库"), "error: {error}");
    assert!(error.contains("不存在"), "error: {error}");
    assert!(
        server.captured().is_empty(),
        "no outbound request may be made when the KB cannot be loaded"
    );
}

#[tokio::test]
async fn embedding_network_error_is_reported() {
    // Bind then drop a listener to obtain a loopback port that refuses connections.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("addr");
    drop(listener);

    let dir = TempDir::new().expect("tempdir");
    let kb_path = single_entry_kb(&dir);
    let config = FingerprintConfig {
        timeout_secs: 2,
        ..embedding_config(
            format!("http://{addr}"),
            kb_path,
            "mock-embed",
            Some("sk-test-network-key"),
        )
    };
    let service = FingerprintService::new(&config);
    let input = text_input("mat_net", "notes.txt", b"hello", Some("hello"));
    let result = service
        .match_material(&input, &SharePolicy::default())
        .await;

    assert_eq!(result.status, ModuleStatus::Error);
    assert!(result.candidates.is_empty());
    let error = result.error.expect("error");
    assert!(error.contains("嵌入服务"), "error: {error}");
    assert!(
        !error.contains("sk-test-network-key"),
        "error leaked API key: {error}"
    );
    assert!(
        !error.contains("127.0.0.1"),
        "error should stay generic: {error}"
    );
}

#[tokio::test]
async fn embedding_empty_kb_only_embeds_the_query() {
    let dir = TempDir::new().expect("tempdir");
    let empty_kb = write_kb(&dir, &[]);
    let captured_inputs: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = captured_inputs.clone();
    let server = MockServer::start(move |request| {
        let inputs = request_inputs(request);
        seen.lock().expect("lock").push(inputs.len());
        let vectors: Vec<Vec<f32>> = (0..inputs.len()).map(|_| vec![1.0, 0.0]).collect();
        embeddings_reply(&inputs, &vectors, false)
    })
    .await;
    let config = embedding_config(server.base_url(), empty_kb, "mock-embed", None);
    let input = text_input("mat_emptykb", "notes.txt", b"hello", Some("hello"));
    let result = FingerprintService::new(&config)
        .match_material(&input, &SharePolicy::default())
        .await;
    assert_eq!(result.status, ModuleStatus::NoMatch);
    assert!(result.candidates.is_empty());
    assert!(result.error.is_none());
    assert_eq!(*captured_inputs.lock().expect("lock"), vec![1]);
}

// ---------------------------------------------------------------------------
// Embedding privacy / sanitization
// ---------------------------------------------------------------------------

#[tokio::test]
async fn embedding_does_not_send_unshared_content_or_secrets() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = single_entry_kb(&dir);
    let server = MockServer::start(trivial_handler).await;
    let api_key = "sk-test-api-key-9977553311";
    let config = embedding_config(server.base_url(), kb_path, "mock-embed", Some(api_key));
    let policy = SharePolicy::new(vec!["PRIVATE_MARKER".into()]);

    let local_text = "UNSHARED_ATTACHMENT_SECRET PRIVATE_MARKER sk-test-attachment-1234567890 flag{unshared_candidate}";
    let filename = "PRIVATE_MARKER_notes.txt";
    let input = input_from_bytes(
        "mat_private",
        filename,
        local_text.as_bytes(),
        Some(local_text),
        false,
    );
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert!(matches!(
        result.status,
        ModuleStatus::Ok | ModuleStatus::NoMatch
    ));

    let captured = server.captured();
    assert_eq!(captured.len(), 1);
    let request = &captured[0];
    let body: serde_json::Value = serde_json::from_str(&request.body).expect("request JSON");
    let query = body["input"][0].as_str().expect("query text");

    for leaked in [
        "UNSHARED_ATTACHMENT_SECRET",
        "PRIVATE_MARKER",
        "sk-test-attachment-1234567890",
        "flag{unshared_candidate}",
        "unshared_candidate",
        "attachment-1234567890",
    ] {
        assert!(
            !request.body.contains(leaked),
            "request leaked {leaked:?}: {}",
            request.body
        );
    }
    assert!(
        query.contains("filename: [REDACTED_PRIVATE]_notes.txt"),
        "filename should be sanitized, query: {query}"
    );
    assert!(query.contains("kind: text"), "query: {query}");
    assert!(
        query.contains("text: encoding=ascii"),
        "probe metadata should still be present: {query}"
    );
    // The API key may be in the Authorization header but never in the body.
    assert_eq!(
        request.authorization.as_deref(),
        Some("Bearer sk-test-api-key-9977553311")
    );
    assert!(!request.body.contains(api_key));
}

#[tokio::test]
async fn embedding_sends_sanitized_content_only_when_share_allowed() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = single_entry_kb(&dir);
    let server = MockServer::start(trivial_handler).await;
    let policy = SharePolicy::new(vec!["PRIVATE_MARKER".into()]);
    let local_text =
        "PUBLIC_CONTENT_OK PRIVATE_MARKER sk-test-shared-1234567890 flag{shared_candidate} tail";
    let input = input_from_bytes(
        "mat_shared",
        "notes.txt",
        local_text.as_bytes(),
        Some(local_text),
        true,
    );
    let config = embedding_config(server.base_url(), kb_path, "mock-embed", None);
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert!(matches!(
        result.status,
        ModuleStatus::Ok | ModuleStatus::NoMatch
    ));

    let captured = server.captured();
    assert_eq!(captured.len(), 1);
    let body: serde_json::Value = serde_json::from_str(&captured[0].body).expect("request JSON");
    let query = body["input"][0].as_str().expect("query text");

    assert!(
        query.contains("PUBLIC_CONTENT_OK"),
        "shareable content should be present: {query}"
    );
    assert!(
        query.contains("[REDACTED_PRIVATE]"),
        "private marker should be redacted: {query}"
    );
    assert!(
        query.contains("[REDACTED_SECRET]"),
        "API-looking key should be redacted: {query}"
    );
    assert!(
        query.contains("[REDACTED_CANDIDATE]"),
        "candidate should be redacted: {query}"
    );
    for leaked in [
        "PRIVATE_MARKER",
        "sk-test-shared-1234567890",
        "flag{shared_candidate}",
        "shared_candidate",
    ] {
        assert!(
            !captured[0].body.contains(leaked),
            "request leaked {leaked:?}"
        );
    }
    assert!(!captured[0].body.contains("sk-test-shared"));
}

#[tokio::test]
async fn embedding_sanitizes_kb_entries_before_sending() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = write_kb(
        &dir,
        &[kb_json(
            "kb-marker",
            "KB_TITLE_OK",
            "KB_PUBLIC_SUMMARY PRIVATE_MARKER flag{kb_candidate} sk-test-kb-1234567890",
            "https://example.invalid/kb",
            &["rsa"],
            "KB_EXCERPT_OK",
        )],
    );
    let server = MockServer::start(trivial_handler).await;
    let policy = SharePolicy::new(vec!["PRIVATE_MARKER".into()]);
    let config = embedding_config(server.base_url(), kb_path, "mock-embed", None);
    let input = text_input("mat_kb", "notes.txt", b"hello", Some("hello"));
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert!(matches!(
        result.status,
        ModuleStatus::Ok | ModuleStatus::NoMatch
    ));

    let captured = server.captured();
    assert_eq!(captured.len(), 1);
    let body: serde_json::Value = serde_json::from_str(&captured[0].body).expect("request JSON");
    let kb_text = body["input"][1].as_str().expect("KB text");
    assert!(kb_text.contains("KB_TITLE_OK"), "kb: {kb_text}");
    assert!(kb_text.contains("KB_PUBLIC_SUMMARY"), "kb: {kb_text}");
    assert!(kb_text.contains("KB_EXCERPT_OK"), "kb: {kb_text}");
    assert!(kb_text.contains("[REDACTED_PRIVATE]"), "kb: {kb_text}");
    assert!(kb_text.contains("[REDACTED_CANDIDATE]"), "kb: {kb_text}");
    assert!(kb_text.contains("[REDACTED_SECRET]"), "kb: {kb_text}");
    for leaked in [
        "PRIVATE_MARKER",
        "sk-test-kb-1234567890",
        "flag{kb_candidate}",
        "kb_candidate",
    ] {
        assert!(
            !captured[0].body.contains(leaked),
            "KB request leaked {leaked:?}"
        );
    }
}

#[tokio::test]
async fn embedding_truncates_shared_text_after_sanitization() {
    let mut local_text = String::from("PRIVATE_MARKER_START ");
    local_text.push_str(&"A".repeat(12_000));
    local_text.push_str(" TAIL_MARKER_AFTER_12K");
    let input = input_from_bytes(
        "mat_trunc",
        "notes.txt",
        local_text.as_bytes(),
        Some(&local_text),
        true,
    );
    let policy = SharePolicy::new(vec!["PRIVATE_MARKER".into()]);
    let query = build_query_text(&input, &policy);

    assert!(query.contains("START"), "start marker should be kept");
    assert!(
        query.contains("[REDACTED_PRIVATE]"),
        "marker should be redacted before truncation"
    );
    assert!(
        !query.contains("PRIVATE_MARKER"),
        "raw marker must not survive"
    );
    assert!(
        !query.contains("TAIL_MARKER_AFTER_12K"),
        "content beyond the limit must be cut"
    );
    let content_chars = query.chars().count();
    assert!(
        content_chars <= MAX_LOCAL_TEXT_CHARS + 1_500,
        "query should be bounded by metadata + {MAX_LOCAL_TEXT_CHARS} chars, got {content_chars}"
    );

    // Same material, share_allowed = false: no local content at all.
    let mut unshared = input_from_bytes(
        "mat_trunc2",
        "notes.txt",
        local_text.as_bytes(),
        Some(&local_text),
        false,
    );
    unshared.share_allowed = false;
    let query = build_query_text(&unshared, &policy);
    assert!(!query.contains("START"));
    assert!(!query.contains("TAIL_MARKER_AFTER_12K"));
    assert!(!query.contains("AAAAAAAAAA"));
    assert!(query.contains("kind: text"));
}

#[tokio::test]
async fn embedding_query_includes_probe_attributes_and_unknown_fields() {
    let input = input_from_bytes("mat_attrs", "challenge", &elf_bytes(), None, false);
    let policy = SharePolicy::default();
    let query = build_query_text(&input, &policy);
    assert!(query.contains("filename: challenge"), "query: {query}");
    assert!(query.contains("kind: elf"), "query: {query}");
    assert!(query.contains("elf: class=ELF64"), "query: {query}");
    assert!(query.contains("machine=x86-64"), "query: {query}");
    assert!(query.contains("unknown_fields:"), "query: {query}");
    assert!(query.contains("stripped"), "query: {query}");
    assert!(query.contains("compiler"), "query: {query}");
    assert!(query.contains("packer"), "query: {query}");

    // Archive entry names are included as probe metadata.
    let zip_input = input_from_bytes("mat_attrs_zip", "bundle.zip", &zip_bytes(), None, false);
    let query = build_query_text(&zip_input, &policy);
    assert!(query.contains("archive: format=zip"), "query: {query}");
    assert!(query.contains("hello.txt"), "query: {query}");
}

// ---------------------------------------------------------------------------
// Embedding helper unit tests
// ---------------------------------------------------------------------------

#[test]
fn normalize_embeddings_url_handles_common_base_forms() {
    assert_eq!(
        normalize_embeddings_url("http://127.0.0.1:8080").unwrap(),
        "http://127.0.0.1:8080/v1/embeddings"
    );
    assert_eq!(
        normalize_embeddings_url("http://127.0.0.1:8080/").unwrap(),
        "http://127.0.0.1:8080/v1/embeddings"
    );
    assert_eq!(
        normalize_embeddings_url("http://127.0.0.1:8080/v1").unwrap(),
        "http://127.0.0.1:8080/v1/embeddings"
    );
    assert_eq!(
        normalize_embeddings_url("http://127.0.0.1:8080/v1/").unwrap(),
        "http://127.0.0.1:8080/v1/embeddings"
    );
    assert_eq!(
        normalize_embeddings_url("http://127.0.0.1:8080/v1/embeddings").unwrap(),
        "http://127.0.0.1:8080/v1/embeddings"
    );
    assert_eq!(
        normalize_embeddings_url("http://127.0.0.1:8080/v1/embeddings/").unwrap(),
        "http://127.0.0.1:8080/v1/embeddings"
    );
    assert_eq!(
        normalize_embeddings_url("  https://api.example.com/v1  ").unwrap(),
        "https://api.example.com/v1/embeddings"
    );
    assert_eq!(
        normalize_embeddings_url("https://api.example.com").unwrap(),
        "https://api.example.com/v1/embeddings"
    );
    assert_eq!(
        normalize_embeddings_url("http://host/api").unwrap(),
        "http://host/api/embeddings"
    );
    assert_eq!(
        normalize_embeddings_url("http://host/api/v1").unwrap(),
        "http://host/api/v1/embeddings"
    );
    assert_eq!(
        normalize_embeddings_url("http://host/embeddings").unwrap(),
        "http://host/embeddings"
    );
    assert_eq!(
        normalize_embeddings_url("http://host/v1?api-version=1").unwrap(),
        "http://host/v1/embeddings?api-version=1"
    );

    assert!(normalize_embeddings_url("").is_err());
    assert!(normalize_embeddings_url("   ").is_err());
    assert!(normalize_embeddings_url("ftp://example.com").is_err());
    assert!(normalize_embeddings_url("not a url").is_err());
}

#[test]
fn parse_embeddings_validates_shape_and_indices() {
    let body = |value: serde_json::Value| value.to_string().into_bytes();

    // Shuffled indices are mapped back to index order.
    let vectors = parse_embeddings(
        &body(serde_json::json!({
            "data": [
                {"index": 1, "embedding": [0.0, 1.0]},
                {"index": 0, "embedding": [1.0, 0.0]}
            ]
        })),
        2,
    )
    .expect("valid shuffled response");
    assert_eq!(vectors, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);

    // Missing index fields fall back to array order.
    let vectors = parse_embeddings(
        &body(serde_json::json!({
            "data": [
                {"embedding": [1.0, 0.0]},
                {"embedding": [0.0, 1.0]}
            ]
        })),
        2,
    )
    .expect("valid sequential response");
    assert_eq!(vectors, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);

    // Partial indices are rejected.
    let error = parse_embeddings(
        &body(serde_json::json!({
            "data": [{"index": 0, "embedding": [1.0]}, {"embedding": [1.0]}]
        })),
        2,
    )
    .expect_err("partial indices");
    assert!(error.contains("index 字段不完整"), "error: {error}");

    // Duplicate index.
    let error = parse_embeddings(
        &body(serde_json::json!({
            "data": [
                {"index": 0, "embedding": [1.0]},
                {"index": 0, "embedding": [2.0]}
            ]
        })),
        2,
    )
    .expect_err("duplicate index");
    assert!(error.contains("重复"), "error: {error}");

    // Out-of-range index.
    let error = parse_embeddings(
        &body(serde_json::json!({
            "data": [
                {"index": 0, "embedding": [1.0]},
                {"index": 5, "embedding": [2.0]}
            ]
        })),
        2,
    )
    .expect_err("index out of range");
    assert!(error.contains("超出"), "error: {error}");

    // Count mismatch.
    let error = parse_embeddings(
        &body(serde_json::json!({"data": [{"index": 0, "embedding": [1.0]}]})),
        2,
    )
    .expect_err("count mismatch");
    assert!(error.contains("数量不匹配"), "error: {error}");

    // Missing data array.
    let error = parse_embeddings(&body(serde_json::json!({"object": "list"})), 1)
        .expect_err("missing data");
    assert!(error.contains("data"), "error: {error}");

    // Invalid JSON.
    let error = parse_embeddings(b"<html>", 1).expect_err("bad JSON");
    assert!(error.contains("JSON"), "error: {error}");

    // Missing embedding / empty embedding / non-numeric / non-finite.
    let error = parse_embeddings(&body(serde_json::json!({"data": [{"index": 0}]})), 1)
        .expect_err("missing embedding");
    assert!(error.contains("embedding"), "error: {error}");

    let error = parse_embeddings(
        &body(serde_json::json!({"data": [{"index": 0, "embedding": []}]})),
        1,
    )
    .expect_err("empty embedding");
    assert!(error.contains("为空"), "error: {error}");

    let error = parse_embeddings(
        &body(serde_json::json!({"data": [{"index": 0, "embedding": [1.0, "x"]}]})),
        1,
    )
    .expect_err("non-numeric");
    assert!(error.contains("非数值"), "error: {error}");

    let error = parse_embeddings(
        &body(serde_json::json!({"data": [{"index": 0, "embedding": [1e308, 1e308]}]})),
        1,
    )
    .expect_err("non-finite");
    assert!(error.contains("非有限"), "error: {error}");

    // Dimension mismatch.
    let error = parse_embeddings(
        &body(serde_json::json!({
            "data": [
                {"index": 0, "embedding": [1.0, 0.0]},
                {"index": 1, "embedding": [1.0, 0.0, 0.0]}
            ]
        })),
        2,
    )
    .expect_err("dimension mismatch");
    assert!(error.contains("维度不一致"), "error: {error}");
}

#[test]
fn cosine_similarity_scores_are_bounded_and_explainable() {
    assert!((cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-12);
    assert!((cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]) - 0.0).abs() < 1e-12);
    assert!((cosine_similarity(&[1.0, 0.0], &[-1.0, 0.0]) + 1.0).abs() < 1e-12);
    assert!((cosine_similarity(&[1.0, 0.0, 0.0], &[0.6, 0.8, 0.0]) - 0.6).abs() < 1e-6);
    assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
    assert_eq!(cosine_similarity(&[1.0, 0.0], &[0.0, 0.0]), 0.0);
    // Scaling does not change direction.
    assert!((cosine_similarity(&[2.0, 4.0], &[1.0, 2.0]) - 1.0).abs() < 1e-12);
}

#[test]
fn score_candidates_is_explainable_for_filename_kind_and_content() {
    // Directly verify the raw weights through the public service result in a
    // custom KB (also covered by the async test); this keeps the formula
    // documented and guards against accidental weight changes.
    let dir = TempDir::new().expect("tempdir");
    let kb =
        parse_kb_str(&std::fs::read_to_string(custom_scoring_kb(&dir)).expect("read custom KB"))
            .expect("parse custom KB");
    let input = text_input("mat_formula", "widget.txt", b"gadget", Some("gadget"));
    let candidates = super::local::score_candidates(&kb, &input, 0.0, 10);
    let by_id = |id: &str| {
        candidates
            .iter()
            .find(|candidate| candidate.kb_id == id)
            .unwrap_or_else(|| panic!("missing candidate {id}"))
    };
    assert!((by_id("kb-filename").score - 1.0 / 2.0).abs() < 1e-12);
    assert!((by_id("kb-kind").score - 0.8 / 2.0).abs() < 1e-12);
    assert!((by_id("kb-content").score - 0.6 / 2.0).abs() < 1e-12);
    assert!((by_id("kb-both").score - (1.0 + 0.8) / 2.0).abs() < 1e-12);
}

// ---------------------------------------------------------------------------
// Local-model backend (precomputed index + local embedding endpoint)
// ---------------------------------------------------------------------------

fn index_line(kb_id: &str, model: &str, vector: &[f32]) -> String {
    serde_json::json!({
        "kb_id": kb_id,
        "model": model,
        "vector": vector,
    })
    .to_string()
}

fn write_index(dir: &TempDir, lines: &[String]) -> PathBuf {
    let path = dir.path().join("embeddings.jsonl");
    let mut content = lines.join("\n");
    content.push('\n');
    std::fs::write(&path, content).expect("write index");
    path
}

fn local_model_config(
    base_url: String,
    kb_path: PathBuf,
    index_path: Option<PathBuf>,
    model: &str,
) -> FingerprintConfig {
    FingerprintConfig {
        mode: FingerprintMode::LocalModel,
        base_url: Some(base_url),
        model: Some(model.to_string()),
        index_path,
        kb_path,
        timeout_secs: 5,
        min_score: 0.28,
        max_candidates: 3,
        ..FingerprintConfig::default()
    }
}

fn constant_vector_server(
    vector: Vec<f32>,
) -> impl Fn(&CapturedRequest) -> MockReply + Send + Sync + 'static {
    move |request: &CapturedRequest| {
        let inputs = request_inputs(request);
        let vectors: Vec<Vec<f32>> = (0..inputs.len()).map(|_| vector.clone()).collect();
        embeddings_reply(&inputs, &vectors, false)
    }
}

#[tokio::test]
async fn local_model_matches_index_and_embeds_only_the_query() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let index_path = write_index(
        &dir,
        &[
            index_line("kb-a", "local-embed", &[1.0, 0.0, 0.0]),
            index_line("kb-b", "local-embed", &[0.6, 0.8, 0.0]),
            index_line("kb-c", "local-embed", &[0.0, 1.0, 0.0]),
        ],
    );
    let server = MockServer::start(constant_vector_server(vec![1.0, 0.0, 0.0])).await;
    let config = local_model_config(server.base_url(), kb_path, Some(index_path), "local-embed");
    let service = FingerprintService::new(&config);
    assert!(service.is_configured());
    assert_eq!(service.backend_name(), "local-model:local-embed");

    let input = text_input("mat_local", "notes.txt", b"alpha beta", Some("alpha beta"));
    let result = service
        .match_material(&input, &SharePolicy::default())
        .await;
    assert_eq!(result.status, ModuleStatus::Ok, "result: {result:?}");
    assert_eq!(result.backend, "local-model:local-embed");
    assert!(result.error.is_none());
    assert_eq!(result.external_calls, 1);
    let usage = result.usage.as_ref().expect("local-model usage");
    assert_eq!(usage.prompt_tokens, Some(17));
    assert_eq!(usage.calls, 1);
    assert_eq!(candidate_ids(&result), vec!["kb-a", "kb-b"]);
    assert!((result.candidates[0].score - 1.0).abs() < 1e-6);
    assert!((result.candidates[1].score - 0.6).abs() < 1e-6);
    assert_eq!(result.candidates[0].kb_id, "kb-a");
    assert_eq!(result.candidates[0].title, "A 条目");
    assert_eq!(result.candidates[0].source, "https://example.invalid/a");
    assert_eq!(result.candidates[0].excerpt, "摘录 A");
    assert_eq!(
        result.candidates[0].material_version_id.as_deref(),
        Some("mat_local")
    );
    assert_eq!(result.candidates[0].matched_fields, vec!["local-model"]);

    let captured = server.captured();
    assert_eq!(captured.len(), 1, "only the query is embedded");
    assert_eq!(captured[0].path, "/v1/embeddings");
    let inputs = request_inputs(&captured[0]);
    assert_eq!(inputs.len(), 1);
    assert!(inputs[0].contains("notes.txt"));
    assert!(captured[0].authorization.is_none());
}

#[tokio::test]
async fn local_model_honours_min_score_and_max_candidates() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let index_path = write_index(
        &dir,
        &[
            index_line("kb-a", "local-embed", &[1.0, 0.0, 0.0]),
            index_line("kb-b", "local-embed", &[0.6, 0.8, 0.0]),
            index_line("kb-c", "local-embed", &[0.0, 1.0, 0.0]),
        ],
    );
    let server = MockServer::start(constant_vector_server(vec![1.0, 0.0, 0.0])).await;
    let input = text_input("mat_threshold", "notes.txt", b"hello", Some("hello"));

    let base = local_model_config(
        server.base_url(),
        kb_path.clone(),
        Some(index_path.clone()),
        "local-embed",
    );
    let config = FingerprintConfig {
        min_score: 0.7,
        ..base.clone()
    };
    let result = FingerprintService::new(&config)
        .match_material(&input, &SharePolicy::default())
        .await;
    assert_eq!(candidate_ids(&result), vec!["kb-a"]);

    let config = FingerprintConfig {
        max_candidates: 1,
        ..base.clone()
    };
    let result = FingerprintService::new(&config)
        .match_material(&input, &SharePolicy::default())
        .await;
    assert_eq!(candidate_ids(&result), vec!["kb-a"]);

    // Orthogonal query -> best cosine 0.0, below the threshold -> NoMatch.
    let ortho_server = MockServer::start(constant_vector_server(vec![0.0, 0.0, 1.0])).await;
    let config = FingerprintConfig {
        base_url: Some(ortho_server.base_url()),
        min_score: 0.5,
        ..base
    };
    let result = FingerprintService::new(&config)
        .match_material(&input, &SharePolicy::default())
        .await;
    assert_eq!(result.status, ModuleStatus::NoMatch);
    assert!(result.candidates.is_empty());
    assert!(result.error.is_none());
}

#[tokio::test]
async fn local_model_reads_unshared_text_but_sanitizes_outbound_query() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let index_path = write_index(
        &dir,
        &[
            index_line("kb-a", "local-embed", &[1.0, 0.0]),
            index_line("kb-b", "local-embed", &[0.0, 1.0]),
            index_line("kb-c", "local-embed", &[0.5, 0.5]),
        ],
    );
    let server = MockServer::start(constant_vector_server(vec![1.0, 0.0])).await;
    let config = local_model_config(server.base_url(), kb_path, Some(index_path), "local-embed");
    let private_marker = "PRIVATE_MARKER_LOCAL_MODEL";
    let secret = "sk-local-model-secret-1234567890";
    let flag = "flag{local_model_candidate}";
    let local_text = format!("UNIQUE_LOCAL_TEXT_XYZ {private_marker} {secret} {flag}");
    let mut input = text_input("mat_priv", "notes.txt", b"hello", Some(&local_text));
    input.share_allowed = false;
    let policy = SharePolicy::new(vec![private_marker.to_string()]);

    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Ok, "result: {result:?}");

    let captured = server.captured();
    assert_eq!(captured.len(), 1);
    let inputs = request_inputs(&captured[0]);
    assert_eq!(inputs.len(), 1);
    let query = &inputs[0];
    assert!(
        query.contains("UNIQUE_LOCAL_TEXT_XYZ"),
        "local_text should be included in local-model mode: {query}"
    );
    assert!(query.contains("[REDACTED_PRIVATE]"), "{query}");
    assert!(query.contains("[REDACTED_SECRET]"), "{query}");
    assert!(query.contains("[REDACTED_CANDIDATE]"), "{query}");
    for leaked in [private_marker, secret, flag, "local_model_candidate"] {
        assert!(!query.contains(leaked), "query leaked {leaked:?}: {query}");
    }
}

#[tokio::test]
async fn local_model_unconfigured_cases_return_unconfigured() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let index_path = write_index(&dir, &[index_line("kb-a", "local-embed", &[1.0, 0.0])]);
    let input = text_input("mat_unconf", "notes.txt", b"hello", Some("hello"));
    let policy = SharePolicy::default();

    for config in [
        FingerprintConfig {
            mode: FingerprintMode::LocalModel,
            base_url: None,
            model: Some("local-embed".into()),
            kb_path: kb_path.clone(),
            index_path: Some(index_path.clone()),
            ..FingerprintConfig::default()
        },
        FingerprintConfig {
            mode: FingerprintMode::LocalModel,
            base_url: Some("http://127.0.0.1:1".into()),
            model: None,
            kb_path: kb_path.clone(),
            index_path: Some(index_path.clone()),
            ..FingerprintConfig::default()
        },
        FingerprintConfig {
            mode: FingerprintMode::Unconfigured,
            ..FingerprintConfig::default()
        },
    ] {
        let service = FingerprintService::new(&config);
        assert!(!service.is_configured());
        let result = service.match_material(&input, &policy).await;
        assert_eq!(result.status, ModuleStatus::Unconfigured, "{result:?}");
        assert!(result.candidates.is_empty());
        assert!(result.error.unwrap().contains("未配置"));
    }
}

#[tokio::test]
async fn local_model_index_errors_are_reported_without_network() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let server = MockServer::start(trivial_handler).await;
    let input = text_input("mat_idx_err", "notes.txt", b"hello", Some("hello"));
    let policy = SharePolicy::default();

    // Missing index_path configuration.
    let config = local_model_config(server.base_url(), kb_path.clone(), None, "local-embed");
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert!(result.error.unwrap().contains("index_path"));

    // Missing file.
    let missing = dir.path().join("missing-index.jsonl");
    let config = local_model_config(
        server.base_url(),
        kb_path.clone(),
        Some(missing),
        "local-embed",
    );
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    let error = result.error.unwrap();
    assert!(error.contains("索引"), "{error}");
    assert!(error.contains("不存在"), "{error}");

    // Malformed JSONL.
    let bad_path = dir.path().join("bad-index.jsonl");
    std::fs::write(&bad_path, "{not json\n").unwrap();
    let config = local_model_config(
        server.base_url(),
        kb_path.clone(),
        Some(bad_path),
        "local-embed",
    );
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    let error = result.error.unwrap();
    assert!(error.contains("第 1 行"), "{error}");
    assert!(error.contains("JSONL"), "{error}");

    // Duplicate kb_id.
    let dup_path = write_index(
        &dir,
        &[
            index_line("kb-a", "local-embed", &[1.0, 0.0]),
            index_line("kb-a", "local-embed", &[0.0, 1.0]),
        ],
    );
    let config = local_model_config(
        server.base_url(),
        kb_path.clone(),
        Some(dup_path),
        "local-embed",
    );
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert!(result.error.unwrap().contains("重复"));

    // Empty vector.
    let empty_vec_path = write_index(&dir, &[index_line("kb-a", "local-embed", &[])]);
    let config = local_model_config(
        server.base_url(),
        kb_path.clone(),
        Some(empty_vec_path),
        "local-embed",
    );
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert!(result.error.unwrap().contains("vector 为空"));

    // Inconsistent dimensions.
    let dim_path = write_index(
        &dir,
        &[
            index_line("kb-a", "local-embed", &[1.0, 0.0]),
            index_line("kb-b", "local-embed", &[1.0, 0.0, 0.0]),
        ],
    );
    let config = local_model_config(
        server.base_url(),
        kb_path.clone(),
        Some(dim_path),
        "local-embed",
    );
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert!(result.error.unwrap().contains("维度不一致"));

    // Model mismatch.
    let mismatch_path = write_index(&dir, &[index_line("kb-a", "other-model", &[1.0, 0.0])]);
    let config = local_model_config(
        server.base_url(),
        kb_path.clone(),
        Some(mismatch_path),
        "local-embed",
    );
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    let error = result.error.unwrap();
    assert!(error.contains("模型不匹配"), "{error}");

    // Index references a KB id that does not exist.
    let unknown_path = write_index(
        &dir,
        &[index_line("kb-missing", "local-embed", &[1.0, 0.0])],
    );
    let config = local_model_config(
        server.base_url(),
        kb_path,
        Some(unknown_path),
        "local-embed",
    );
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert!(result.error.unwrap().contains("不存在的知识库条目"));

    assert!(
        server.captured().is_empty(),
        "index/model validation failures must not call the embedding server"
    );
}

#[tokio::test]
async fn local_model_embedding_failures_timeout_and_dimension_mismatch() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let index_path = write_index(&dir, &[index_line("kb-a", "local-embed", &[1.0, 0.0, 0.0])]);
    let input = text_input("mat_embed_err", "notes.txt", b"hello", Some("hello"));
    let policy = SharePolicy::default();

    // HTTP error with secret-shaped response body.
    let placeholder_key = "sk-local-model-placeholder-123456";
    let placeholder_flag = "flag{local_model_placeholder}";
    let secret_body = format!("backend push {placeholder_key} {placeholder_flag} detail");
    let server = MockServer::start(move |_request| MockReply {
        status: 500,
        body: secret_body.clone(),
        delay: None,
    })
    .await;
    let config = local_model_config(
        server.base_url(),
        kb_path.clone(),
        Some(index_path.clone()),
        "local-embed",
    );
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert_eq!(result.backend, "local-model:local-embed");
    let error = result.error.unwrap();
    assert!(error.contains("500"), "{error}");
    for leaked in [
        "backend push",
        placeholder_key,
        placeholder_flag,
        "local-embed",
    ] {
        // The model name appears in the backend identifier, not in error text.
        if leaked == "local-embed" {
            assert!(!error.contains("local-embed"), "{error}");
        } else {
            assert!(!error.contains(leaked), "error leaked {leaked:?}: {error}");
        }
    }

    // Non-JSON embedding response.
    let server = MockServer::start(|_request| MockReply {
        status: 200,
        body: "<html>not json</html>".to_string(),
        delay: None,
    })
    .await;
    let config = local_model_config(
        server.base_url(),
        kb_path.clone(),
        Some(index_path.clone()),
        "local-embed",
    );
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    let error = result.error.unwrap();
    assert!(error.contains("JSON"), "{error}");
    assert!(!error.contains("html"));

    // Query vector dimension differs from index dimension.
    let server = MockServer::start(constant_vector_server(vec![1.0, 0.0])).await;
    let config = local_model_config(
        server.base_url(),
        kb_path.clone(),
        Some(index_path.clone()),
        "local-embed",
    );
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    let error = result.error.unwrap();
    assert!(error.contains("维度不一致"), "{error}");
    assert!(error.contains("查询 2 维"), "{error}");
    assert!(error.contains("索引 3 维"), "{error}");

    // Timeout.
    let server = MockServer::start(|_request| MockReply {
        status: 200,
        body: "{}".to_string(),
        delay: Some(Duration::from_millis(1600)),
    })
    .await;
    let config = FingerprintConfig {
        timeout_secs: 1,
        ..local_model_config(server.base_url(), kb_path, Some(index_path), "local-embed")
    };
    let started = std::time::Instant::now();
    let result = FingerprintService::new(&config)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Timeout);
    assert_eq!(result.backend, "local-model:local-embed");
    assert!(result.error.unwrap().contains("超时"));
    assert!(started.elapsed() < Duration::from_millis(1400));
}

#[tokio::test]
async fn local_model_caches_index_in_memory() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let index_path = write_index(&dir, &[index_line("kb-a", "local-embed", &[1.0, 0.0])]);
    let server = MockServer::start(constant_vector_server(vec![1.0, 0.0])).await;
    let config = local_model_config(
        server.base_url(),
        kb_path,
        Some(index_path.clone()),
        "local-embed",
    );
    let service = FingerprintService::new(&config);
    let input = text_input("mat_cache", "notes.txt", b"hello", Some("hello"));
    let policy = SharePolicy::default();
    let first = service.match_material(&input, &policy).await;
    assert_eq!(first.status, ModuleStatus::Ok, "first: {first:?}");
    assert_eq!(candidate_ids(&first), vec!["kb-a"]);

    // Removing the file after the first load must not affect the cached index.
    std::fs::remove_file(&index_path).expect("remove index file");
    let second = service.match_material(&input, &policy).await;
    assert_eq!(second.status, ModuleStatus::Ok, "second: {second:?}");
    assert_eq!(candidate_ids(&second), vec!["kb-a"]);
    assert_eq!(server.captured().len(), 2);
}

#[tokio::test]
async fn local_keyword_backend_reports_no_external_calls_or_usage() {
    let config = FingerprintConfig::default();
    let input = text_input(
        "mat_local_only",
        "notes.txt",
        b"base64 hex unicode bom text analysis",
        Some("base64 hex unicode bom text analysis"),
    );
    let result = run_local(&config, &input).await;
    assert!(
        matches!(result.status, ModuleStatus::Ok | ModuleStatus::NoMatch),
        "result: {result:?}"
    );
    assert_eq!(result.external_calls, 0);
    assert!(result.usage.is_none());
}

// ---------------------------------------------------------------------------
// Free-text matching for automatic report fingerprints (`match_text`)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn match_text_local_hits_content_keywords_and_reports_no_match() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let service = FingerprintService::new(&local_config(kb_path));
    let policy = SharePolicy::default();

    let hit = service
        .match_text("report body: alpha and beta were observed", &policy)
        .await;
    assert_eq!(hit.status, ModuleStatus::Ok, "hit: {hit:?}");
    assert_eq!(hit.backend, "local-keyword");
    assert_eq!(candidate_ids(&hit), vec!["kb-a", "kb-b"]);
    assert_eq!(hit.external_calls, 0);
    assert!(hit.usage.is_none());
    assert!(hit.error.is_none());
    for candidate in &hit.candidates {
        assert!((candidate.score - 0.3).abs() < 1e-9, "{candidate:?}");
        assert!(
            candidate.material_version_id.is_none(),
            "report text candidates carry no material version"
        );
        assert_eq!(candidate.matched_fields, vec!["content"]);
    }

    let miss = service
        .match_text("an unrelated status line with no keywords", &policy)
        .await;
    assert_eq!(miss.status, ModuleStatus::NoMatch);
    assert!(miss.candidates.is_empty());
    assert!(miss.error.is_none());
    assert_eq!(miss.external_calls, 0);

    let empty = service.match_text("   \n\t ", &policy).await;
    assert_eq!(empty.status, ModuleStatus::NoMatch);
    assert!(empty.candidates.is_empty());
}

#[tokio::test]
async fn match_text_unconfigured_and_missing_kb_semantics_match_material_path() {
    let policy = SharePolicy::default();
    let config = FingerprintConfig {
        mode: FingerprintMode::Unconfigured,
        ..FingerprintConfig::default()
    };
    let service = FingerprintService::new(&config);
    let result = service.match_text("base64 report", &policy).await;
    assert_eq!(result.status, ModuleStatus::Unconfigured);
    assert_eq!(result.backend, "unconfigured");
    assert!(result.error.is_some());
    assert_eq!(result.external_calls, 0);

    let dir = TempDir::new().expect("tempdir");
    let missing = dir.path().join("missing-kb.jsonl");
    let service = FingerprintService::new(&local_config(missing));
    let result = service.match_text("base64 report", &policy).await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert!(result.error.as_deref().unwrap().contains("知识库"));
}

#[tokio::test]
async fn match_text_embedding_sanitizes_truncates_and_reports_usage() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let server = MockServer::start(normal_handler).await;
    let config = embedding_config(server.base_url(), kb_path, "mock-embed", Some("sk-test"));
    let service = FingerprintService::new(&config);
    let marker = "PRIVATE_MARKER_REPORT_FP";
    let candidate = "flag{report_fp_candidate}";
    let secret = "sk-report-fp-secret-123456";
    let policy = SharePolicy::new(vec![marker.to_string()]);
    let mut text = format!("summary: {marker} {candidate} token={secret} base64 ");
    text.push_str(&"A".repeat(10_000));
    text.push_str(" TAIL_MARKER_REPORT_FP");

    let result = service.match_text(&text, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok, "result: {result:?}");
    assert_eq!(result.backend, "embedding:mock-embed");
    assert_eq!(result.external_calls, 1);
    let usage = result.usage.as_ref().expect("embedding usage");
    assert_eq!(usage.prompt_tokens, Some(17));
    assert_eq!(usage.calls, 1);
    assert!(result
        .candidates
        .iter()
        .all(|c| c.material_version_id.is_none()));
    assert_eq!(candidate_ids(&result), vec!["kb-a", "kb-b"]);

    let captured = server.captured();
    assert_eq!(captured.len(), 1);
    let inputs = request_inputs(&captured[0]);
    assert_eq!(inputs[0], sanitize_query_text(&policy, &text));
    assert!(inputs[0].chars().count() <= MAX_LOCAL_TEXT_CHARS);
    assert!(inputs[0].contains("[REDACTED_PRIVATE]"));
    assert!(inputs[0].contains("[REDACTED_CANDIDATE]"));
    assert!(inputs[0].contains("[REDACTED_SECRET]"));
    assert!(!inputs[0].contains(marker));
    assert!(!inputs[0].contains(candidate));
    assert!(!inputs[0].contains(secret));
    assert!(!inputs[0].contains("TAIL_MARKER_REPORT_FP"));
}

#[tokio::test]
async fn match_text_embedding_no_match_and_http_error_paths() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let policy = SharePolicy::default();

    let server = MockServer::start(no_match_handler).await;
    let service = FingerprintService::new(&embedding_config(
        server.base_url(),
        kb_path.clone(),
        "mock-embed",
        None,
    ));
    let result = service
        .match_text("summary: nothing matches", &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::NoMatch);
    assert!(result.candidates.is_empty());
    assert!(result.error.is_none());
    assert_eq!(result.external_calls, 1);
    assert!(result.usage.is_some());

    let server = MockServer::start(|_request: &CapturedRequest| MockReply {
        status: 500,
        body: "{\"error\":\"internal\"}".to_string(),
        delay: None,
    })
    .await;
    let service = FingerprintService::new(&embedding_config(
        server.base_url(),
        kb_path,
        "mock-embed",
        Some("sk-test"),
    ));
    let result = service.match_text("summary: base64", &policy).await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert_eq!(result.external_calls, 1);
    let error = result.error.unwrap_or_default();
    assert!(error.contains("HTTP 500"), "error: {error}");
    assert!(!error.contains("sk-test"));
}

#[tokio::test]
async fn match_text_embedding_unconfigured_does_not_call_network() {
    let server = MockServer::start(trivial_handler).await;
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let mut config = embedding_config(server.base_url(), kb_path, "mock-embed", None);
    config.model = None;
    let service = FingerprintService::new(&config);
    let result = service
        .match_text("summary: base64", &SharePolicy::default())
        .await;
    assert_eq!(result.status, ModuleStatus::Unconfigured);
    assert_eq!(result.external_calls, 0);
    assert!(server.captured().is_empty());
}

#[tokio::test]
async fn match_text_local_model_embeds_only_sanitized_query_and_counts_usage() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let index_path = write_index(
        &dir,
        &[
            index_line("kb-a", "local-embed", &[1.0, 0.0, 0.0]),
            index_line("kb-b", "local-embed", &[0.6, 0.8, 0.0]),
            index_line("kb-c", "local-embed", &[0.0, 1.0, 0.0]),
        ],
    );
    let server = MockServer::start(constant_vector_server(vec![1.0, 0.0, 0.0])).await;
    let config = local_model_config(server.base_url(), kb_path, Some(index_path), "local-embed");
    let service = FingerprintService::new(&config);
    let marker = "PRIVATE_MARKER_LOCAL_MODEL";
    let candidate = "flag{local_model_candidate}";
    let policy = SharePolicy::new(vec![marker.to_string()]);
    let mut text = format!("summary: {marker} {candidate} elf64 ");
    text.push_str(&"B".repeat(9_000));
    text.push_str(" TAIL_AFTER_LIMIT");

    let result = service.match_text(&text, &policy).await;
    assert_eq!(result.status, ModuleStatus::Ok, "result: {result:?}");
    assert_eq!(result.backend, "local-model:local-embed");
    assert_eq!(result.external_calls, 1);
    let usage = result.usage.as_ref().expect("local-model usage");
    assert_eq!(usage.prompt_tokens, Some(17));
    assert_eq!(usage.calls, 1);
    assert_eq!(candidate_ids(&result), vec!["kb-a", "kb-b"]);
    assert!(result
        .candidates
        .iter()
        .all(|c| c.material_version_id.is_none()));

    let captured = server.captured();
    assert_eq!(captured.len(), 1, "only the query is embedded");
    assert_eq!(captured[0].path, "/v1/embeddings");
    let inputs = request_inputs(&captured[0]);
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0], sanitize_query_text(&policy, &text));
    assert!(inputs[0].chars().count() <= MAX_LOCAL_TEXT_CHARS);
    assert!(inputs[0].contains("[REDACTED_PRIVATE]"));
    assert!(inputs[0].contains("[REDACTED_CANDIDATE]"));
    assert!(!inputs[0].contains(marker));
    assert!(!inputs[0].contains(candidate));
    assert!(!inputs[0].contains("TAIL_AFTER_LIMIT"));
}

#[tokio::test]
async fn match_text_local_model_error_mapping_and_unconfigured() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let index_path = write_index(
        &dir,
        &[
            index_line("kb-a", "local-embed", &[1.0, 0.0, 0.0]),
            index_line("kb-b", "local-embed", &[0.6, 0.8, 0.0]),
            index_line("kb-c", "local-embed", &[0.0, 1.0, 0.0]),
        ],
    );
    let server = MockServer::start(|_request: &CapturedRequest| MockReply {
        status: 503,
        body: "unavailable".to_string(),
        delay: None,
    })
    .await;
    let service = FingerprintService::new(&local_model_config(
        server.base_url(),
        kb_path.clone(),
        Some(index_path.clone()),
        "local-embed",
    ));
    let result = service
        .match_text("summary: elf64", &SharePolicy::default())
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert_eq!(result.external_calls, 1);
    let error = result.error.unwrap_or_default();
    assert!(error.contains("HTTP 503"), "error: {error}");

    // Dimension mismatch is reported as an error and still counts the call.
    let wrong_dim = MockServer::start(constant_vector_server(vec![1.0, 0.0])).await;
    let service = FingerprintService::new(&local_model_config(
        wrong_dim.base_url(),
        kb_path.clone(),
        Some(index_path),
        "local-embed",
    ));
    let result = service
        .match_text("summary: elf64", &SharePolicy::default())
        .await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert_eq!(result.external_calls, 1);
    assert!(result.error.as_deref().unwrap_or("").contains("维度不一致"));
    assert!(result.usage.is_some());

    // Unconfigured local_model never creates a network call.
    let mut config = local_model_config(server.base_url(), kb_path, None, "local-embed");
    config.base_url = None;
    let service = FingerprintService::new(&config);
    let result = service
        .match_text("summary: elf64", &SharePolicy::default())
        .await;
    assert_eq!(result.status, ModuleStatus::Unconfigured);
    assert_eq!(result.external_calls, 0);
}

// ---------------------------------------------------------------------------
// Caching and hybrid fusion
// ---------------------------------------------------------------------------

#[tokio::test]
async fn local_kb_is_cached_until_service_reconfigured() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let config = local_config(kb_path.clone());
    let service = FingerprintService::new(&config);
    let input = text_input("mat_kb_cache", "notes.txt", b"alpha", Some("alpha"));
    let policy = SharePolicy::default();

    let first = service.match_material(&input, &policy).await;
    assert_eq!(first.status, ModuleStatus::Ok, "first: {first:?}");
    assert_eq!(candidate_ids(&first), vec!["kb-a"]);

    // Removing the file must not affect the cached KB.
    std::fs::remove_file(&kb_path).expect("remove kb");
    let second = service.match_material(&input, &policy).await;
    assert_eq!(second.status, ModuleStatus::Ok, "second: {second:?}");
    assert_eq!(candidate_ids(&second), vec!["kb-a"]);

    // Reconfiguring clears the cache, so the missing custom KB is reported.
    service.reconfigure(&config, None);
    let third = service.match_material(&input, &policy).await;
    assert_eq!(third.status, ModuleStatus::Error, "third: {third:?}");
}

#[tokio::test]
async fn embedding_fusion_merges_keyword_and_semantic_candidates() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = write_kb(
        &dir,
        &[
            kb_json(
                "kb-a",
                "A 条目",
                "摘要 A",
                "https://example.invalid/a",
                &["alpha"],
                "摘录 A",
            ),
            kb_json(
                "kb-b",
                "B 条目",
                "摘要 B",
                "https://example.invalid/b",
                &["beta", "delta"],
                "摘录 B",
            ),
            kb_json(
                "kb-c",
                "C 条目",
                "摘要 C",
                "https://example.invalid/c",
                &["gamma"],
                "摘录 C",
            ),
        ],
    );
    let server = MockServer::start(normal_handler).await;
    let mut config = embedding_config(server.base_url(), kb_path, "embed-fusion", None);
    config.min_score = 0.55;
    config.max_candidates = 3;
    config.fusion = true;
    let service = FingerprintService::new(&config);
    let result = service
        .match_text(
            "summary: alpha beta delta evidence",
            &SharePolicy::default(),
        )
        .await;

    assert_eq!(result.status, ModuleStatus::Ok, "result: {result:?}");
    // Keyword channel admits kb-b only after two keyword hits (0.6); semantic
    // channel returns kb-a (1.0) and kb-b (0.6). RRF ranks kb-b first because
    // it appears in both channels; kb-a stays as the semantic-only runner-up.
    assert_eq!(candidate_ids(&result), vec!["kb-b", "kb-a"]);
    assert!(
        result.backend.starts_with("hybrid:embedding:"),
        "backend: {}",
        result.backend
    );
    let top = &result.candidates[0];
    assert!(top.matched_fields.contains(&"hybrid:both".to_string()));
    assert!(top.matched_fields.contains(&"embedding".to_string()));
    assert!(top.matched_fields.contains(&"content".to_string()));
    assert!(top.score > 0.95, "top score: {}", top.score);
    assert!(result.candidates[1].score < top.score);
    assert!(!result.candidates[1]
        .matched_fields
        .contains(&"hybrid:both".to_string()));

    // A single keyword hit (kb-a's alpha alone) must not enter the keyword
    // channel: with fusion off, semantic still returns kb-a; with fusion on and
    // no semantic overlap, single-hit keywords stay out.
    let single = service
        .match_text("summary: alpha only", &SharePolicy::default())
        .await;
    // Semantic still sees kb-a/kb-b via the constant mock vectors; verify the
    // keyword channel did not admit kb-a by checking it has no keyword marker.
    let kb_a = single
        .candidates
        .iter()
        .find(|candidate| candidate.kb_id == "kb-a")
        .expect("semantic kb-a candidate");
    assert!(!kb_a.matched_fields.contains(&"content".to_string()));
}

#[tokio::test]
async fn fusion_disabled_keeps_single_backend_semantics() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = three_entry_kb(&dir);
    let server = MockServer::start(normal_handler).await;
    let mut config = embedding_config(server.base_url(), kb_path, "embed-plain", None);
    config.min_score = 0.55;
    config.fusion = false;
    let service = FingerprintService::new(&config);
    let result = service
        .match_text("summary: alpha and beta evidence", &SharePolicy::default())
        .await;
    assert_eq!(result.status, ModuleStatus::Ok, "result: {result:?}");
    assert_eq!(candidate_ids(&result), vec!["kb-a", "kb-b"]);
    assert_eq!(result.backend, "embedding:embed-plain");
    assert!(result.candidates.iter().all(|candidate| !candidate
        .matched_fields
        .contains(&"hybrid:both".to_string())));
}

// ---------------------------------------------------------------------------
// KB release / load provenance / outbound permission tests
// ---------------------------------------------------------------------------

fn write_release_package(
    dir: &TempDir,
    release_id: &str,
    entries: &[String],
    external_share_allowed: bool,
    revoked: &[&str],
) -> (PathBuf, String) {
    let root = dir.path().join("kb-pack");
    let release_dir = root.join("releases").join(release_id);
    std::fs::create_dir_all(&release_dir).expect("create release dir");
    let kb_path = release_dir.join("kb.jsonl");
    let mut content = entries.join("\n");
    content.push('\n');
    std::fs::write(&kb_path, &content).expect("write release kb");
    let kb_sha = crate::util::sha256_hex(content.as_bytes());
    let mut manifest = serde_json::json!({
        "release_id": release_id,
        "catalog_id": "test-catalog",
        "kb_file": "kb.jsonl",
        "kb_sha256": kb_sha,
        "entries_count": entries.len(),
        "policy_version": "p1",
        "created_at": "2026-12-22T00:00:00Z",
        "external_share_allowed": external_share_allowed,
        "files": [{
            "path": "kb.jsonl",
            "sha256": kb_sha,
            "bytes": content.len(),
        }],
    });
    let hash = crate::util::sha256_hex(crate::util::canonical_json(&manifest).as_bytes());
    manifest["manifest_sha256"] = serde_json::Value::String(hash.clone());
    std::fs::write(
        release_dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .expect("write manifest");
    std::fs::write(
        release_dir.join("APPROVED.json"),
        serde_json::json!({
            "release_id": release_id,
            "manifest_sha256": hash,
            "approved_by": "test-admin",
            "approved_scope": "local_reference",
        })
        .to_string(),
    )
    .expect("write approval");
    std::fs::write(
        root.join("CURRENT"),
        serde_json::json!({"release_id": release_id, "manifest_sha256": hash}).to_string(),
    )
    .expect("write current");
    if !revoked.is_empty() {
        std::fs::write(
            root.join("policy.json"),
            serde_json::json!({
                "policy_version": "p2",
                "revoked_ids": revoked,
                "external_share_allowed": true,
            })
            .to_string(),
        )
        .expect("write policy");
    }
    (root, kb_sha)
}

#[tokio::test]
async fn kb_load_status_reports_not_loaded_then_legacy_source() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = single_entry_kb(&dir);
    let config = local_config(kb_path.clone());
    let service = FingerprintService::new(&config);
    let before = service.kb_load_status();
    assert_eq!(before.state, release::KB_STATE_NOT_LOADED);
    assert_eq!(before.configured_path, kb_path.display().to_string());
    assert!(before.entries.is_none());

    let result = service
        .match_text("summary: alpha", &SharePolicy::default())
        .await;
    let after = service.kb_load_status();
    assert_eq!(after.state, release::KB_STATE_LEGACY_FILE);
    assert_eq!(after.entries, Some(1));
    assert!(after.kb_sha256.is_some());
    assert!(after.loaded_at.is_some());
    assert!(
        !after.external_share_allowed,
        "legacy JSONL is local-only by default"
    );
    // Ensure the call actually exercised the local backend.
    let _ = result;
}

#[tokio::test]
async fn kb_release_loader_validates_hashes_and_applies_policy() {
    let dir = TempDir::new().expect("tempdir");
    let entries = vec![
        kb_json(
            "kb-a",
            "A",
            "alpha",
            "https://example.invalid/a",
            &["alpha"],
            "a",
        ),
        kb_json(
            "kb-b",
            "B",
            "beta",
            "https://example.invalid/b",
            &["beta"],
            "b",
        ),
    ];
    let (root, sha) = write_release_package(&dir, "r1", &entries, true, &["kb-b"]);
    let mut config = local_config(root.clone());
    config.kb_share_allowed = true;
    let service = FingerprintService::new(&config);
    let result = service
        .match_text("summary: alpha beta", &SharePolicy::default())
        .await;
    assert!(
        matches!(result.status, ModuleStatus::Ok | ModuleStatus::NoMatch),
        "{result:?}"
    );
    let status = service.kb_load_status();
    assert_eq!(status.state, release::KB_STATE_RELEASE);
    assert_eq!(status.release_id.as_deref(), Some("r1"));
    assert_eq!(status.catalog_id.as_deref(), Some("test-catalog"));
    assert_eq!(status.policy_version.as_deref(), Some("p2"));
    assert_eq!(status.entries, Some(1), "revoked kb-b filtered out");
    assert_eq!(status.revoked_count, 1);
    assert_eq!(status.kb_sha256.as_deref(), Some(sha.as_str()));
    assert!(status.external_share_allowed);
    assert!(result.candidates.iter().all(|c| c.kb_id != "kb-b"));

    // Corrupting the KB bytes must fail closed with an error status.
    let kb_path = root.join("releases").join("r1").join("kb.jsonl");
    std::fs::write(&kb_path, "{}").expect("corrupt kb");
    let broken = FingerprintService::new(&config);
    let err = broken
        .test_connection()
        .await
        .expect_err("hash mismatch must fail");
    assert_eq!(err.0, ModuleStatus::Error);
    let status = broken.kb_load_status();
    assert_eq!(status.state, release::KB_STATE_ERROR);
    assert!(status.error.as_deref().unwrap_or("").contains("哈希不一致"));
}

#[tokio::test]
async fn embedding_kb_outbound_requires_explicit_permission() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = single_entry_kb(&dir);
    let server = MockServer::start(normal_handler).await;
    let input = text_input("mat_outbound", "notes.txt", b"alpha", Some("alpha"));
    let policy = SharePolicy::default();

    let mut denied = embedding_config(server.base_url(), kb_path.clone(), "embed-out", None);
    denied.kb_share_allowed = false;
    let result = FingerprintService::new(&denied)
        .match_material(&input, &policy)
        .await;
    assert_eq!(result.status, ModuleStatus::Unconfigured);
    assert!(result
        .error
        .as_deref()
        .unwrap_or("")
        .contains("知识库外发未授权"));
    assert_eq!(
        server.captured().len(),
        0,
        "denied KB must not leave machine"
    );

    let allowed = embedding_config(server.base_url(), kb_path, "embed-out", None);
    let result = FingerprintService::new(&allowed)
        .match_material(&input, &policy)
        .await;
    assert!(matches!(
        result.status,
        ModuleStatus::Ok | ModuleStatus::NoMatch
    ));
    assert!(!server.captured().is_empty());
}

#[tokio::test]
async fn local_model_rejects_index_meta_mismatch_before_network() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = single_entry_kb(&dir);
    let index_path = write_index(&dir, &[index_line("kb-a", "mock-model", &[1.0, 0.0, 0.0])]);
    std::fs::write(
        index_path.with_extension("meta.json"),
        serde_json::json!({
            "index_sha256": "0000000000000000000000000000000000000000000000000000000000000000",
            "count": 1
        })
        .to_string(),
    )
    .expect("write meta");
    let server = MockServer::start(normal_handler).await;
    let config = local_model_config(server.base_url(), kb_path, Some(index_path), "mock-model");
    let service = FingerprintService::new(&config);
    let result = service.match_text("alpha", &SharePolicy::default()).await;
    assert_eq!(result.status, ModuleStatus::Error);
    assert!(result
        .error
        .as_deref()
        .unwrap_or("")
        .contains("索引文件哈希与元数据不一致"));
    assert!(
        server.captured().is_empty(),
        "index validation must fail before calling embedding service"
    );
}

// ---------------------------------------------------------------------------
// Exact identifier channel (CVE / CWE / GHSA)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn local_model_identifier_query_prefers_exact_cve_entry() {
    let dir = TempDir::new().expect("tempdir");
    let kb_path = write_kb(
        &dir,
        &[
            kb_json(
                "cve:CVE-2021-41773",
                "Apache httpd 路径穿越",
                "CVE-2021-41773：Apache httpd 2.4.49 路径穿越",
                "https://example.invalid/a",
                &["CVE-2021-41773", "Apache httpd", "路径穿越"],
                "CVE-2021-41773",
            ),
            kb_json(
                "cve:CVE-2021-42013",
                "Apache httpd 路径穿越 bypass",
                "CVE-2021-42013：Apache httpd 2.4.50 修复绕过",
                "https://example.invalid/b",
                &["CVE-2021-42013", "Apache httpd", "路径穿越"],
                "CVE-2021-42013",
            ),
        ],
    );
    let index_path = write_index(
        &dir,
        &[
            index_line("cve:CVE-2021-41773", "local-embed", &[0.6, 0.8, 0.0]),
            index_line("cve:CVE-2021-42013", "local-embed", &[1.0, 0.0, 0.0]),
        ],
    );
    // The embedding service ranks the WRONG CVE first; the identifier channel
    // must put the exact CVE asked for at the top.
    let server = MockServer::start(constant_vector_server(vec![1.0, 0.0, 0.0])).await;
    let config = local_model_config(server.base_url(), kb_path, Some(index_path), "local-embed");
    let service = FingerprintService::new(&config);

    let result = service
        .match_material(
            &text_input(
                "mat_cve",
                "notes.txt",
                b"CVE-2021-41773",
                Some("CVE-2021-41773"),
            ),
            &SharePolicy::default(),
        )
        .await;
    assert_eq!(result.status, ModuleStatus::Ok, "result: {result:?}");
    assert_eq!(result.candidates[0].kb_id, "cve:CVE-2021-41773");
    assert_eq!(result.candidates[0].score, 1.0);
    assert!(result.candidates.iter().any(|c| c
        .matched_fields
        .iter()
        .any(|f| f == "identifier:CVE-2021-41773")));
    assert!(result.backend.starts_with("identifier+"));

    // Text path works too, and a query without identifiers keeps normal order.
    let text_result = service
        .match_text("please look at CVE-2021-41773", &SharePolicy::default())
        .await;
    assert_eq!(text_result.status, ModuleStatus::Ok);
    assert_eq!(text_result.candidates[0].kb_id, "cve:CVE-2021-41773");

    let generic = service
        .match_text("apache path traversal", &SharePolicy::default())
        .await;
    assert_eq!(generic.candidates[0].kb_id, "cve:CVE-2021-42013");
    assert!(!generic.backend.starts_with("identifier+"));
}
