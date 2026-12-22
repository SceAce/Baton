//! OpenAI-compatible embeddings backend.
//!
//! One batched request embeds `[query, kb_1, kb_2, ...]` and maps cosine
//! similarity back to KB entries. Privacy rules:
//!
//! * All outbound text goes through [`crate::privacy::sanitize_text`].
//! * `input.local_text` is only included when `input.share_allowed` is true,
//!   and is sanitized before being truncated.
//! * API keys, request bodies and attachment content never appear in errors or
//!   logs; errors only carry a status code or a generic reason.
//! * HTTP redirects are disabled by the service's client so outbound content
//!   is never forwarded to a different host.

use super::fusion::pool_limit;
use super::local::KbEntry;
use crate::config::FingerprintConfig;
use crate::privacy::sanitize_text;
use crate::types::{
    FingerprintCandidate, FingerprintInput, FingerprintResult, ModelUsage, ModuleStatus,
    SharePolicy,
};
use crate::util;
use serde_json::{json, Value};
use std::time::Duration;

/// Maximum number of characters of sanitized attachment text included in the
/// embedding query (only when the material is share-allowed).
pub(super) const MAX_LOCAL_TEXT_CHARS: usize = 8000;

/// Normalize an embeddings base URL to the batch endpoint.
///
/// * strips whitespace and trailing `/`;
/// * `http://host` / `http://host/` -> `http://host/v1/embeddings` (the usual
///   OpenAI-compatible layout, matching the other model-facing modules);
/// * `http://host/v1` -> `http://host/v1/embeddings`;
/// * `http://host/v1/embeddings` is used as-is (no duplicated suffix);
/// * a custom non-root path such as `http://host/api` -> `http://host/api/embeddings`.
///
/// Query strings (e.g. `?api-version=...`) are preserved; fragments are dropped.
pub(super) fn normalize_embeddings_url(base_url: &str) -> Result<String, String> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return Err("嵌入服务 base_url 为空".to_string());
    }
    let mut url =
        url::Url::parse(trimmed).map_err(|_| "嵌入服务 base_url 不是合法的 URL".to_string())?;
    match url.scheme() {
        "http" | "https" => {}
        _ => return Err("嵌入服务 base_url 仅支持 http:// 或 https://".to_string()),
    }
    if url.host_str().is_none() {
        return Err("嵌入服务 base_url 缺少主机名".to_string());
    }
    let path = url.path().trim_end_matches('/');
    let endpoint_path = if path.ends_with("/embeddings") {
        path.to_string()
    } else if path.is_empty() {
        "/v1/embeddings".to_string()
    } else {
        format!("{path}/embeddings")
    };
    url.set_path(&endpoint_path);
    url.set_fragment(None);
    Ok(url.to_string())
}

fn unknown_or<T: ToString>(value: Option<T>) -> String {
    value
        .map(|inner| inner.to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Build the outbound query text for one material.
///
/// The query always includes sanitized filename, kind and structured probe
/// metadata (plus `unknown_fields`/`notes`). Raw attachment text is appended
/// only when `input.share_allowed` is true; it is sanitized *before* truncation
/// so a secret cannot survive by being cut at the truncation boundary.
fn filename_tokens(filename: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    for piece in filename.split(|ch: char| !ch.is_alphanumeric()) {
        let lowered = piece.to_lowercase();
        if lowered.chars().count() >= 2 && !tokens.contains(&lowered) {
            tokens.push(lowered);
        }
    }
    tokens
}

pub(super) fn build_query_text(input: &FingerprintInput, policy: &SharePolicy) -> String {
    let probe = &input.probe;
    let mut parts: Vec<String> = Vec::new();
    parts.push(format!("filename: {}", input.filename));
    let tokens = filename_tokens(&input.filename);
    if !tokens.is_empty() {
        parts.push(format!("filename_tokens: {}", tokens.join(" ")));
    }
    parts.push(format!("kind: {}", input.kind.as_str()));
    if let Some(extension) = &probe.extension {
        parts.push(format!("extension: {extension}"));
    }
    if !probe.mime.trim().is_empty() {
        parts.push(format!("mime: {}", probe.mime.trim()));
    }
    if let Some(elf) = &probe.elf {
        parts.push(format!(
            "elf: class={} endianness={} type={} machine={} entry=0x{:x} stripped={}",
            elf.class,
            elf.endianness,
            elf.elf_type,
            elf.machine,
            elf.entry,
            unknown_or(elf.stripped)
        ));
    }
    if let Some(archive) = &probe.archive {
        let mut line = format!(
            "archive: format={} entry_count={} truncated={} encrypted={}",
            archive.format,
            archive.entry_count,
            archive.truncated,
            unknown_or(archive.encrypted)
        );
        if !archive.entries.is_empty() {
            let names: Vec<&str> = archive
                .entries
                .iter()
                .take(50)
                .map(|entry| entry.name.as_str())
                .collect();
            let joined = util::truncate_chars(&names.join(", "), 2000);
            line.push_str(&format!(" entries=[{joined}]"));
        }
        parts.push(line);
    }
    if let Some(pdf) = &probe.pdf {
        parts.push(format!(
            "pdf: header={} encrypted={} page_count={}",
            pdf.header,
            unknown_or(pdf.encrypted),
            unknown_or(pdf.page_count)
        ));
    }
    if let Some(image) = &probe.image {
        parts.push(format!(
            "image: format={} width={} height={}",
            image.format,
            unknown_or(image.width),
            unknown_or(image.height)
        ));
    }
    if let Some(text) = &probe.text {
        parts.push(format!(
            "text: encoding={} lines={} chars={} words={} utf8={} printable_ratio={:.3}",
            probe.encoding.as_deref().unwrap_or("unknown"),
            text.line_count,
            text.char_count,
            text.word_count,
            text.utf8,
            text.printable_ratio
        ));
    }
    if !probe.unknown_fields.is_empty() {
        parts.push(format!(
            "unknown_fields: {}",
            probe.unknown_fields.join(", ")
        ));
    }
    if !probe.notes.is_empty() {
        parts.push(format!(
            "notes: {}",
            util::truncate_chars(&probe.notes.join("; "), 1000)
        ));
    }
    if input.share_allowed {
        if let Some(local_text) = &input.local_text {
            let sanitized = sanitize_text(policy, local_text);
            let truncated = util::truncate_chars(&sanitized, MAX_LOCAL_TEXT_CHARS);
            if !truncated.trim().is_empty() {
                parts.push(format!("content:\n{truncated}"));
            }
        }
    }
    // Defense in depth: sanitize the assembled string too (e.g. a private marker
    // or secret split across two metadata parts).
    sanitize_text(policy, &parts.join("\n"))
}

/// Build the outbound text for one KB entry (sanitized with the problem policy).
pub(super) fn kb_embedding_text(entry: &KbEntry, policy: &SharePolicy) -> String {
    let mut parts: Vec<String> = vec![entry.title.clone()];
    if !entry.summary.is_empty() {
        parts.push(entry.summary.clone());
    }
    if !entry.keywords.is_empty() {
        parts.push(format!("关键词: {}", entry.keywords.join("、")));
    }
    if !entry.excerpt.is_empty() && entry.excerpt != entry.summary {
        parts.push(entry.excerpt.clone());
    }
    sanitize_text(policy, &parts.join("\n"))
}

enum EmbedFailure {
    Network(reqwest::Error),
    Http(u16),
}

/// Parse an OpenAI-compatible embeddings response into vectors ordered by
/// `index` (or array position when `index` is absent).
///
/// Validates item count, indices, finite numeric values, non-empty vectors and
/// uniform dimensions. Errors describe the shape problem only — never the
/// response body or request content.
pub(super) fn parse_embeddings(body: &[u8], expected: usize) -> Result<Vec<Vec<f32>>, String> {
    let root: Value = serde_json::from_slice(body)
        .map_err(|_| "嵌入服务响应格式错误：不是合法 JSON".to_string())?;
    let data = root
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "嵌入服务响应格式错误：缺少 data 数组".to_string())?;
    if data.len() != expected {
        return Err(format!(
            "嵌入服务返回的向量数量不匹配（期望 {expected}，实际 {}）",
            data.len()
        ));
    }

    let indexed_count = data
        .iter()
        .filter(|item| item.get("index").is_some())
        .count();
    let use_index = indexed_count == data.len();
    if indexed_count != 0 && !use_index {
        return Err("嵌入服务响应格式错误：data 中 index 字段不完整".to_string());
    }

    let mut slots: Vec<Option<Vec<f32>>> = vec![None; expected];
    for (position, item) in data.iter().enumerate() {
        let object = item
            .as_object()
            .ok_or_else(|| "嵌入服务响应格式错误：data 元素不是对象".to_string())?;
        let embedding = object
            .get("embedding")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("嵌入服务响应格式错误：data[{position}] 缺少 embedding 向量"))?;
        if embedding.is_empty() {
            return Err(format!(
                "嵌入服务响应格式错误：data[{position}] 的 embedding 为空"
            ));
        }
        let mut vector: Vec<f32> = Vec::with_capacity(embedding.len());
        for value in embedding {
            let number = value.as_f64().ok_or_else(|| {
                format!("嵌入服务响应格式错误：data[{position}] 的 embedding 包含非数值")
            })?;
            let float = number as f32;
            if !float.is_finite() {
                return Err(format!(
                    "嵌入服务响应格式错误：data[{position}] 的 embedding 包含非有限数值"
                ));
            }
            vector.push(float);
        }
        let slot = if use_index {
            let raw_index = object.get("index").and_then(Value::as_u64).ok_or_else(|| {
                format!("嵌入服务响应格式错误：data[{position}] 的 index 不是非负整数")
            })?;
            let index = usize::try_from(raw_index)
                .map_err(|_| format!("嵌入服务响应格式错误：data[{position}] 的 index 超出范围"))?;
            if index >= expected {
                return Err(format!(
                    "嵌入服务响应格式错误：index {index} 超出期望数量 {expected}"
                ));
            }
            index
        } else {
            position
        };
        if slots[slot].is_some() {
            return Err(format!("嵌入服务响应格式错误：index {slot} 重复"));
        }
        slots[slot] = Some(vector);
    }

    let mut vectors: Vec<Vec<f32>> = Vec::with_capacity(expected);
    for (index, slot) in slots.into_iter().enumerate() {
        let vector = slot.ok_or_else(|| format!("嵌入服务响应格式错误：index {index} 缺失"))?;
        vectors.push(vector);
    }
    let dimension = vectors[0].len();
    for (index, vector) in vectors.iter().enumerate() {
        if vector.len() != dimension {
            return Err(format!(
                "嵌入服务返回的向量维度不一致（第 0 个为 {dimension} 维，第 {index} 个为 {} 维）",
                vector.len()
            ));
        }
    }
    Ok(vectors)
}

/// Cosine similarity in `[-1, 1]`; zero-norm vectors score `0.0`.
pub(super) fn cosine_similarity(left: &[f32], right: &[f32]) -> f64 {
    let mut dot = 0.0f64;
    let mut norm_left = 0.0f64;
    let mut norm_right = 0.0f64;
    for (a, b) in left.iter().zip(right.iter()) {
        let a = f64::from(*a);
        let b = f64::from(*b);
        dot += a * b;
        norm_left += a * a;
        norm_right += b * b;
    }
    if norm_left == 0.0 || norm_right == 0.0 {
        return 0.0;
    }
    (dot / (norm_left.sqrt() * norm_right.sqrt())).clamp(-1.0, 1.0)
}

fn sort_and_truncate(
    mut candidates: Vec<FingerprintCandidate>,
    max_candidates: usize,
) -> Vec<FingerprintCandidate> {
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

fn mark_http(mut result: FingerprintResult) -> FingerprintResult {
    result.external_calls = 1;
    result
}

fn usage_from_response(
    bytes: &[u8],
    model: &str,
    input_cost_per_1k: f64,
    output_cost_per_1k: f64,
) -> Option<ModelUsage> {
    let root: Value = serde_json::from_slice(bytes).ok()?;
    let usage = root.get("usage")?.as_object()?;
    let prompt = usage
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .or_else(|| usage.get("total_tokens").and_then(Value::as_u64));
    let completion = usage.get("completion_tokens").and_then(Value::as_u64);
    if prompt.is_none() && completion.is_none() {
        return None;
    }
    let cost = crate::llm::compute_cost(
        prompt.unwrap_or(0),
        completion.unwrap_or(0),
        input_cost_per_1k,
        output_cost_per_1k,
    );
    Some(ModelUsage {
        provider: Some("embedding".to_string()),
        model: Some(model.to_string()),
        role: Some("embedding".to_string()),
        prompt_tokens: prompt,
        completion_tokens: completion,
        cost_usd: cost,
        calls: 1,
        ..ModelUsage::default()
    })
}

/// Sanitize and truncate free text (for example an executor report) before it
/// is used as an embedding query. Sanitization happens *before* truncation so
/// a secret cannot survive by being cut at the boundary.
pub(super) fn sanitize_query_text(policy: &SharePolicy, text: &str) -> String {
    let sanitized = sanitize_text(policy, text);
    if sanitized.chars().count() <= MAX_LOCAL_TEXT_CHARS {
        return sanitized;
    }
    let mut out: String = sanitized
        .chars()
        .take(MAX_LOCAL_TEXT_CHARS.saturating_sub(1))
        .collect();
    out.push('…');
    out
}

/// Embedding backend entry point for one material. The caller has already
/// checked that `base_url` and `model` are present; this function never falls
/// back to the local matcher.
pub(super) async fn match_embedding(
    config: &FingerprintConfig,
    client: &reqwest::Client,
    entries: &[KbEntry],
    input: &FingerprintInput,
    policy: &SharePolicy,
    input_cost_per_1k: f64,
    output_cost_per_1k: f64,
) -> FingerprintResult {
    let query_text = build_query_text(input, policy);
    match_embedding_query(
        config,
        client,
        entries,
        query_text,
        Some(input.material_id.as_str()),
        policy,
        input_cost_per_1k,
        output_cost_per_1k,
    )
    .await
}

/// Embedding backend entry point for free text (executor report fingerprint).
pub(super) async fn match_embedding_text(
    config: &FingerprintConfig,
    client: &reqwest::Client,
    entries: &[KbEntry],
    text: &str,
    policy: &SharePolicy,
    input_cost_per_1k: f64,
    output_cost_per_1k: f64,
) -> FingerprintResult {
    let query_text = sanitize_query_text(policy, text);
    match_embedding_query(
        config,
        client,
        entries,
        query_text,
        None,
        policy,
        input_cost_per_1k,
        output_cost_per_1k,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn match_embedding_query(
    config: &FingerprintConfig,
    client: &reqwest::Client,
    entries: &[KbEntry],
    query_text: String,
    material_version_id: Option<&str>,
    policy: &SharePolicy,
    input_cost_per_1k: f64,
    output_cost_per_1k: f64,
) -> FingerprintResult {
    let model = config.model.as_deref().unwrap_or("").trim();
    let backend = if model.is_empty() {
        "embedding:unconfigured".to_string()
    } else {
        format!("embedding:{model}")
    };
    let base_url = config.base_url.as_deref().unwrap_or("").trim();
    if base_url.is_empty() || model.is_empty() {
        return FingerprintResult::failure(
            ModuleStatus::Unconfigured,
            &backend,
            "指纹嵌入服务未配置：embedding 模式需要同时配置 base_url 与 model",
        );
    }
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

    let endpoint = match normalize_embeddings_url(base_url) {
        Ok(endpoint) => endpoint,
        Err(error) => {
            return FingerprintResult::failure(
                ModuleStatus::Error,
                &backend,
                format!("嵌入服务配置无效：{error}"),
            );
        }
    };
    // Batch: query first, then one text per KB entry in file order.
    let mut inputs: Vec<String> = Vec::with_capacity(entries.len() + 1);
    inputs.push(query_text);
    for entry in entries {
        inputs.push(kb_embedding_text(entry, policy));
    }
    let expected = inputs.len();
    let body = match serde_json::to_vec(&json!({ "model": model, "input": inputs })) {
        Ok(body) => body,
        Err(_) => {
            return FingerprintResult::failure(ModuleStatus::Error, &backend, "无法构造嵌入请求");
        }
    };

    let mut request = client
        .post(&endpoint)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body);
    if let Some(api_key) = config.resolved_api_key() {
        request = request.header(reqwest::header::AUTHORIZATION, format!("Bearer {api_key}"));
    }

    let timeout_secs = config.timeout_secs;
    let send = async {
        let response = request.send().await.map_err(EmbedFailure::Network)?;
        let status = response.status();
        if !status.is_success() {
            return Err(EmbedFailure::Http(status.as_u16()));
        }
        response.bytes().await.map_err(EmbedFailure::Network)
    };

    let response_bytes = match tokio::time::timeout(Duration::from_secs(timeout_secs), send).await {
        Err(_) => {
            return mark_http(FingerprintResult::failure(
                ModuleStatus::Timeout,
                &backend,
                format!("嵌入服务请求超时（{timeout_secs} 秒）"),
            ));
        }
        Ok(Err(EmbedFailure::Http(code))) => {
            return mark_http(FingerprintResult::failure(
                ModuleStatus::Error,
                &backend,
                format!("嵌入服务返回错误状态 HTTP {code}"),
            ));
        }
        Ok(Err(EmbedFailure::Network(error))) => {
            // Never include reqwest's Display output: it may echo the URL or
            // other request details.
            if error.is_timeout() {
                return mark_http(FingerprintResult::failure(
                    ModuleStatus::Timeout,
                    &backend,
                    "嵌入服务请求超时",
                ));
            }
            let message = if error.is_connect() {
                "无法连接嵌入服务（网络错误）"
            } else {
                "嵌入服务请求失败（网络错误）"
            };
            return mark_http(FingerprintResult::failure(
                ModuleStatus::Error,
                &backend,
                message,
            ));
        }
        Ok(Ok(bytes)) => bytes,
    };

    let usage = usage_from_response(
        &response_bytes,
        model,
        input_cost_per_1k,
        output_cost_per_1k,
    );
    let vectors = match parse_embeddings(&response_bytes, expected) {
        Ok(vectors) => vectors,
        Err(message) => {
            let mut result = FingerprintResult::failure(ModuleStatus::Error, &backend, message);
            result.usage = usage;
            return mark_http(result);
        }
    };

    let query_vector = &vectors[0];
    let mut candidates: Vec<FingerprintCandidate> = Vec::new();
    for (offset, entry) in entries.iter().enumerate() {
        let score = cosine_similarity(query_vector, &vectors[offset + 1]);
        if score + 1e-12 < config.min_score {
            continue;
        }
        candidates.push(FingerprintCandidate {
            kb_id: entry.id.clone(),
            title: entry.title.clone(),
            score,
            source: entry.source.clone(),
            excerpt: entry.excerpt.clone(),
            material_version_id: material_version_id.map(str::to_string),
            matched_fields: vec!["embedding".to_string()],
            kb_ref: entry.identity.clone(),
        });
    }
    let candidates = sort_and_truncate(candidates, pool_limit(config));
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
