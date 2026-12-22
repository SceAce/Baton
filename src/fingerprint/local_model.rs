//! Local-model fingerprint backend.
//!
//! Precomputed KB embeddings are loaded from a JSONL index (one
//! `{"kb_id","model","vector"}` object per line, cached in memory). Only the
//! query is embedded through the local OpenAI-compatible embedding endpoint;
//! cosine similarity against the index is computed locally.
//!
//! The local model may read `local_text` even when the material is not marked
//! share-allowed because the text never leaves the machine; the query is still
//! sanitized with the problem's [`SharePolicy`] before being sent to the local
//! endpoint. There is no fallback to keyword matching.

use super::embedding::cosine_similarity;
use super::fusion::pool_limit;
use super::local::KbEntry;
use crate::config::FingerprintConfig;
use crate::llm::{router_from_fingerprint_config, ModelRouter, Role};
use crate::types::{
    FingerprintCandidate, FingerprintInput, FingerprintResult, ModuleStatus, SharePolicy,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub(super) struct IndexEntry {
    pub kb_id: String,
    pub model: String,
    pub vector: Vec<f32>,
}

#[derive(Clone, Debug)]
pub(super) struct CachedIndex {
    pub path: PathBuf,
    pub entries: Vec<IndexEntry>,
    pub dimension: usize,
}

#[derive(serde::Deserialize)]
struct RawIndexEntry {
    kb_id: String,
    model: String,
    vector: Vec<f64>,
}

/// Load and validate one JSONL index file.
pub(super) fn parse_index_str(raw: &str, path: &Path) -> Result<Vec<IndexEntry>, String> {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut entries: Vec<IndexEntry> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut dimension: Option<usize> = None;

    for (index, line) in content.lines().enumerate() {
        let line_no = index + 1;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parsed: RawIndexEntry = serde_json::from_str(line).map_err(|_| {
            format!(
                "索引第 {line_no} 行不是合法 JSONL（索引文件：{}）",
                path.display()
            )
        })?;
        let kb_id = parsed.kb_id.trim().to_string();
        if kb_id.is_empty() {
            return Err(format!("索引第 {line_no} 行字段 \"kb_id\" 为空"));
        }
        if let Some(first) = seen.insert(kb_id.clone(), line_no) {
            return Err(format!(
                "索引第 {line_no} 行 kb_id \"{kb_id}\" 重复（首次出现于第 {first} 行）"
            ));
        }
        let model = parsed.model.trim().to_string();
        if model.is_empty() {
            return Err(format!("索引第 {line_no} 行缺少 model 字段"));
        }
        if parsed.vector.is_empty() {
            return Err(format!("索引第 {line_no} 行 vector 为空"));
        }
        let mut vector: Vec<f32> = Vec::with_capacity(parsed.vector.len());
        for value in parsed.vector {
            if !value.is_finite() {
                return Err(format!("索引第 {line_no} 行 vector 包含非有限数值"));
            }
            let float = value as f32;
            if !float.is_finite() {
                return Err(format!("索引第 {line_no} 行 vector 包含非有限数值"));
            }
            vector.push(float);
        }
        match dimension {
            None => dimension = Some(vector.len()),
            Some(expected) if expected != vector.len() => {
                return Err(format!(
                    "索引向量维度不一致（第 1 条为 {expected} 维，第 {line_no} 行为 {} 维）",
                    vector.len()
                ));
            }
            Some(_) => {}
        }
        entries.push(IndexEntry {
            kb_id,
            model,
            vector,
        });
    }
    Ok(entries)
}

fn load_index_from_file(path: &Path) -> Result<Vec<IndexEntry>, String> {
    let bytes = std::fs::read(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            format!(
                "索引文件不存在：{}（local_model 指纹需要预计算索引）",
                path.display()
            )
        } else {
            format!("无法读取索引文件 {}：{error}", path.display(), error = err)
        }
    })?;
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("索引文件不是有效的 UTF-8 文本：{}", path.display()))?;
    parse_index_str(&text, path)
}

/// When adjacent metadata exists (`<stem>.meta.json`), verify that the actual
/// index bytes, entry count and recorded KB version match before loading.
fn validate_index_meta(
    config: &FingerprintConfig,
    path: &Path,
    entries: &[IndexEntry],
) -> Result<(), String> {
    let meta_path = path.with_extension("meta.json");
    if !meta_path.is_file() {
        return Ok(());
    }
    let raw = std::fs::read_to_string(&meta_path)
        .map_err(|e| format!("无法读取索引元数据 {}：{e}", meta_path.display()))?;
    let meta: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| format!("索引元数据 {} 格式非法：{e}", meta_path.display()))?;
    if let Some(want) = meta.get("index_sha256").and_then(|v| v.as_str()) {
        let bytes =
            std::fs::read(path).map_err(|e| format!("无法读取索引文件 {}：{e}", path.display()))?;
        let actual = crate::util::sha256_hex(&bytes);
        if actual != want {
            return Err(format!(
                "索引文件哈希与元数据不一致（元数据 {want}，实际 {actual}）"
            ));
        }
    }
    if let Some(want) = meta.get("count").and_then(|v| v.as_u64()) {
        if want as usize != entries.len() {
            return Err(format!(
                "索引条目数量与元数据不一致（元数据 {want}，实际 {}）",
                entries.len()
            ));
        }
    }
    if let Some(want) = meta.get("kb_sha256").and_then(|v| v.as_str()) {
        if let Some(actual) = super::release::kb_sha256_for_index_check(config)? {
            if actual != want {
                return Err(format!(
                    "索引与当前知识库版本不一致（索引记录 {want}，当前 {actual}）"
                ));
            }
        }
    }
    Ok(())
}

/// Get the cached index for `config.index_path`, loading and validating it on
/// first use (or when the configured path changes).
pub(super) fn cached_index(
    config: &FingerprintConfig,
    cache: &Mutex<Option<Arc<CachedIndex>>>,
) -> Result<Arc<CachedIndex>, String> {
    let Some(path) = config.index_path.clone() else {
        return Err("本地模型指纹缺少 index_path 配置".to_string());
    };
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.as_ref() {
            if existing.path == path {
                return Ok(existing.clone());
            }
        }
    }
    let entries = load_index_from_file(&path)?;
    validate_index_meta(config, &path, &entries)?;
    let dimension = entries.first().map(|entry| entry.vector.len()).unwrap_or(0);
    let index = Arc::new(CachedIndex {
        path,
        entries,
        dimension,
    });
    {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(index.clone());
    }
    Ok(index)
}

/// Build the query text for local-model embedding.
///
/// Unlike the remote embedding backend, raw attachment text is included even
/// when `share_allowed` is false (it stays local), but everything is sanitized
/// with the problem's [`SharePolicy`] first.
pub(super) fn build_local_model_query_text(
    input: &FingerprintInput,
    policy: &SharePolicy,
) -> String {
    let mut local_input = input.clone();
    local_input.share_allowed = true;
    super::embedding::build_query_text(&local_input, policy)
}

pub(super) fn validate_model_matches(entries: &[IndexEntry], model: &str) -> Result<(), String> {
    for entry in entries {
        if entry.model != model {
            return Err(format!(
                "索引模型不匹配（kb_id={} 的向量模型为 {}，当前模型为 {model}）",
                entry.kb_id, entry.model
            ));
        }
    }
    Ok(())
}

fn map_embedding_error(
    error: crate::llm::RouterError,
    backend: &str,
    default_timeout: u64,
) -> FingerprintResult {
    use crate::llm::RouterErrorKind;
    let usage = error.usage.clone();
    let http_attempted = !matches!(
        error.kind,
        RouterErrorKind::Unconfigured | RouterErrorKind::InvalidUrl
    );
    let mut result = match &error.kind {
        RouterErrorKind::Unconfigured => FingerprintResult::failure(
            ModuleStatus::Unconfigured,
            backend,
            format!("本地模型指纹未配置嵌入模型：{}", error.message),
        ),
        RouterErrorKind::InvalidUrl => FingerprintResult::failure(
            ModuleStatus::Error,
            backend,
            "嵌入服务配置无效：base_url 无效",
        ),
        RouterErrorKind::Timeout { timeout_secs } => FingerprintResult::failure(
            ModuleStatus::Timeout,
            backend,
            format!("嵌入服务请求超时（{timeout_secs} 秒）"),
        ),
        RouterErrorKind::Connect => {
            FingerprintResult::failure(ModuleStatus::Error, backend, "无法连接嵌入服务（网络错误）")
        }
        RouterErrorKind::Transport => {
            FingerprintResult::failure(ModuleStatus::Error, backend, "嵌入服务请求失败（网络错误）")
        }
        RouterErrorKind::Http { status } => FingerprintResult::failure(
            ModuleStatus::Error,
            backend,
            format!("嵌入服务返回错误状态 HTTP {status}"),
        ),
        RouterErrorKind::InvalidResponse(issue) => {
            use crate::llm::ResponseIssue;
            let message = match issue {
                ResponseIssue::NotJson => "嵌入服务响应格式错误：不是合法 JSON".to_string(),
                ResponseIssue::TooLarge => "嵌入服务响应体过大".to_string(),
                ResponseIssue::BadPayload(detail) => detail.clone(),
                other => format!("嵌入服务响应格式错误：{other:?}"),
            };
            let _ = default_timeout;
            FingerprintResult::failure(ModuleStatus::Error, backend, message)
        }
    };
    result.usage = usage;
    result.external_calls = u64::from(http_attempted);
    result
}

/// Local-model entry point for one material.
pub(super) async fn match_local_model(
    config: &FingerprintConfig,
    router: Option<&ModelRouter>,
    entries: &[KbEntry],
    input: &FingerprintInput,
    policy: &SharePolicy,
    cache: &Mutex<Option<Arc<CachedIndex>>>,
) -> FingerprintResult {
    let query_text = build_local_model_query_text(input, policy);
    match_local_model_query(
        config,
        router,
        entries,
        query_text,
        Some(input.material_id.as_str()),
        cache,
    )
    .await
}

/// Local-model entry point for free text (executor report fingerprint).
///
/// The report text is sanitized with the problem share policy and truncated to
/// the same bound as material text before the local endpoint is called.
pub(super) async fn match_local_model_text(
    config: &FingerprintConfig,
    router: Option<&ModelRouter>,
    entries: &[KbEntry],
    text: &str,
    policy: &SharePolicy,
    cache: &Mutex<Option<Arc<CachedIndex>>>,
) -> FingerprintResult {
    let query_text = super::embedding::sanitize_query_text(policy, text);
    match_local_model_query(config, router, entries, query_text, None, cache).await
}

async fn match_local_model_query(
    config: &FingerprintConfig,
    router: Option<&ModelRouter>,
    entries: &[KbEntry],
    query_text: String,
    material_version_id: Option<&str>,
    cache: &Mutex<Option<Arc<CachedIndex>>>,
) -> FingerprintResult {
    let effective_model = config.model.as_deref().unwrap_or("").trim().to_string();
    let backend = if effective_model.is_empty() {
        "local-model:unconfigured".to_string()
    } else {
        format!("local-model:{effective_model}")
    };
    let Some(base_url) = config
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return FingerprintResult::failure(
            ModuleStatus::Unconfigured,
            &backend,
            "本地模型指纹未配置嵌入服务：缺少 base_url",
        );
    };
    if effective_model.is_empty() {
        return FingerprintResult::failure(
            ModuleStatus::Unconfigured,
            &backend,
            "本地模型指纹未配置嵌入服务：缺少 model",
        );
    }
    let _ = base_url;
    if query_text.trim().is_empty() {
        return FingerprintResult {
            status: ModuleStatus::NoMatch,
            candidates: Vec::new(),
            backend,
            error: None,
            duration_ms: 0,
            usage: None,
            external_calls: 0,
        };
    }

    let index = match cached_index(config, cache) {
        Ok(index) => index,
        Err(error) => {
            return FingerprintResult::failure(
                ModuleStatus::Error,
                &backend,
                format!("无法加载本地模型指纹索引：{error}"),
            );
        }
    };
    if let Err(error) = validate_model_matches(&index.entries, &effective_model) {
        return FingerprintResult::failure(ModuleStatus::Error, &backend, error);
    }

    let kb_by_id: HashMap<&str, &KbEntry> = entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect();
    for entry in &index.entries {
        if !kb_by_id.contains_key(entry.kb_id.as_str()) {
            return FingerprintResult::failure(
                ModuleStatus::Error,
                &backend,
                format!(
                    "索引引用了不存在的知识库条目：{}（kb_path：{}）",
                    entry.kb_id,
                    config.kb_path.display()
                ),
            );
        }
    }
    if index.entries.is_empty() {
        return FingerprintResult {
            status: ModuleStatus::NoMatch,
            candidates: Vec::new(),
            backend,
            error: None,
            duration_ms: 0,
            usage: None,
            external_calls: 0,
        };
    }

    // Prefer the runtime router's embedding role when it matches this
    // fingerprint config (so configured pricing is honored); otherwise build a
    // router from the fingerprint config (cost 0 unless configured).
    let router = match router {
        Some(router) if super::router_matches_embedding(router, config) => router.clone(),
        _ => {
            let mut cfg_for_router = config.clone();
            cfg_for_router.base_url = Some(base_url.to_string());
            cfg_for_router.model = Some(effective_model.clone());
            router_from_fingerprint_config(&cfg_for_router)
        }
    };
    let inputs = vec![query_text];
    let response = router.embeddings(Role::Embedding, &inputs).await;
    let (vector, usage) = match response {
        Ok(result) => {
            let usage = Some(result.usage);
            match result.vectors.into_iter().next() {
                Some(vector) => (vector, usage),
                None => {
                    let mut failure = FingerprintResult::failure(
                        ModuleStatus::Error,
                        &backend,
                        "嵌入服务响应格式错误：缺少查询向量",
                    );
                    failure.usage = usage;
                    failure.external_calls = 1;
                    return failure;
                }
            }
        }
        Err(error) => return map_embedding_error(error, &backend, config.timeout_secs),
    };
    if vector.len() != index.dimension {
        let mut failure = FingerprintResult::failure(
            ModuleStatus::Error,
            &backend,
            format!(
                "本地模型指纹查询向量与索引维度不一致（查询 {} 维，索引 {} 维）",
                vector.len(),
                index.dimension
            ),
        );
        failure.usage = usage;
        failure.external_calls = 1;
        return failure;
    }

    let mut candidates: Vec<FingerprintCandidate> = Vec::new();
    for item in &index.entries {
        let Some(kb_entry) = kb_by_id.get(item.kb_id.as_str()) else {
            continue;
        };
        let score = cosine_similarity(&vector, &item.vector);
        if score + 1e-12 < config.min_score {
            continue;
        }
        candidates.push(FingerprintCandidate {
            kb_id: kb_entry.id.clone(),
            title: kb_entry.title.clone(),
            score,
            source: kb_entry.source.clone(),
            excerpt: kb_entry.excerpt.clone(),
            material_version_id: material_version_id.map(str::to_string),
            matched_fields: vec!["local-model".to_string()],
            kb_ref: kb_entry.identity.clone(),
        });
    }
    candidates.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.kb_id.cmp(&right.kb_id))
    });
    candidates.truncate(pool_limit(config));
    let status = if candidates.is_empty() {
        ModuleStatus::NoMatch
    } else {
        ModuleStatus::Ok
    };
    FingerprintResult {
        status,
        candidates,
        backend,
        error: None,
        duration_ms: 0,
        usage,
        external_calls: 1,
    }
}
