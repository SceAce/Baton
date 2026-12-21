//! Low-level OpenAI-compatible HTTP transport shared by the model router and
//! the fingerprint local-model backend.
//!
//! Every request uses a client with redirects disabled, a bounded response body
//! size and a per-attempt timeout. Errors never echo the API key, request body
//! or provider response body.

use super::{EndpointStyle, MAX_RESPONSE_BYTES};
use reqwest::header::{ACCEPT, AUTHORIZATION, USER_AGENT};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::Duration;
use url::Url;

/// Maximum number of unique model IDs returned by `list_models_detailed`.
const MAX_MODEL_LIST_ENTRIES: usize = 1000;

/// Raw token counts extracted from a provider `usage` object. `Some` with both
/// fields `None` means the provider returned a `usage` object whose fields were
/// malformed; callers still record `calls = 1`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RawUsage {
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
}

/// One model entry from an OpenAI-compatible `GET {base}/models` response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ModelListEntry {
    pub id: String,
    pub owned_by: Option<String>,
    pub created: Option<i64>,
}

/// Shape-level response problem. Callers translate these into their own
/// module-specific (safe) error messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResponseIssue {
    NotJson,
    TooLarge,
    MissingContent,
    EmptyContent,
    BadContent(String),
    BadPayload(String),
    /// The provider stopped because it reached the output token limit
    /// (`finish_reason=length` / `max_tokens`). Carries only metadata — never
    /// the response body.
    Truncated {
        /// `max_tokens` sent with the request, when one was sent.
        max_tokens: Option<u64>,
        /// Total completion tokens reported by the provider (includes
        /// reasoning tokens).
        completion_tokens: Option<u64>,
        /// Reasoning tokens reported by the provider, when available.
        reasoning_tokens: Option<u64>,
        /// Whether the truncated response still contained non-empty content.
        has_partial_content: bool,
    },
}

impl ResponseIssue {
    /// Compact diagnostic field list for [`ResponseIssue::Truncated`], e.g.
    /// `finish_reason=length，max_tokens=8192，completion_tokens=8192，reasoning_tokens=8192`.
    ///
    /// Returns `None` for every other variant.
    pub fn truncation_diagnostic(&self) -> Option<String> {
        let ResponseIssue::Truncated {
            max_tokens,
            completion_tokens,
            reasoning_tokens,
            ..
        } = self
        else {
            return None;
        };
        let mut fields = vec!["finish_reason=length".to_string()];
        if let Some(value) = max_tokens {
            fields.push(format!("max_tokens={value}"));
        }
        if let Some(value) = completion_tokens {
            fields.push(format!("completion_tokens={value}"));
        }
        if let Some(value) = reasoning_tokens {
            fields.push(format!("reasoning_tokens={value}"));
        }
        Some(fields.join("，"))
    }
}

#[derive(Clone, Debug)]
pub(crate) enum OpenAiError {
    InvalidUrl,
    Timeout {
        timeout_secs: u64,
    },
    Connect,
    Transport,
    Http(u16),
    InvalidResponse {
        issue: ResponseIssue,
        raw_usage: Option<RawUsage>,
    },
}

pub(crate) struct ChatHttpInput<'a> {
    pub base_url: &'a str,
    pub api_key: Option<&'a str>,
    pub model: &'a str,
    pub system: &'a str,
    pub user: &'a str,
    pub temperature: f64,
    pub max_tokens: Option<u64>,
    /// Optional reasoning effort hint forwarded to OpenAI-compatible
    /// endpoints that support the top-level `reasoning_effort` field.
    pub reasoning_effort: Option<&'a str>,
    pub timeout_secs: u64,
    pub endpoint_style: EndpointStyle,
    pub user_agent: Option<&'a str>,
}

pub(crate) struct ChatHttpSuccess {
    pub content: String,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
}

pub(crate) struct EmbeddingsHttpInput<'a> {
    pub base_url: &'a str,
    pub api_key: Option<&'a str>,
    pub model: &'a str,
    pub inputs: &'a [String],
    pub timeout_secs: u64,
}

pub(crate) struct EmbeddingsHttpSuccess {
    pub vectors: Vec<Vec<f32>>,
    pub usage: Option<RawUsage>,
}

fn timeout_secs(value: u64) -> u64 {
    value.max(1)
}

/// Normalize a configured base URL into a chat-completions endpoint.
pub(super) fn normalize_chat_url(base: &str, style: EndpointStyle) -> Result<String, ()> {
    let trimmed = base.trim();
    if trimmed.is_empty() {
        return Err(());
    }
    let mut url = Url::parse(trimmed).map_err(|_| ())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(());
    }
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/').to_string();
    let endpoint_path = match style {
        EndpointStyle::OpenAiCompatible => {
            if path.ends_with("/chat/completions") {
                path
            } else if path.ends_with("/v1") {
                format!("{path}/chat/completions")
            } else if path.is_empty() {
                "/v1/chat/completions".to_string()
            } else {
                format!("{path}/v1/chat/completions")
            }
        }
        EndpointStyle::LegacyDialogue => {
            if path.ends_with("/chat/completions") {
                path
            } else {
                format!("{path}/chat/completions")
            }
        }
    };
    url.set_path(&endpoint_path);
    Ok(url.to_string())
}

/// Normalize an embeddings base URL to the batch endpoint.
///
/// * `http://host` -> `http://host/v1/embeddings`;
/// * `http://host/v1` -> `http://host/v1/embeddings`;
/// * an existing `/embeddings` suffix is kept;
/// * a custom path such as `http://host/api` -> `http://host/api/embeddings`.
pub fn normalize_embeddings_url(base_url: &str) -> Result<String, String> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return Err("嵌入服务 base_url 为空".to_string());
    }
    let mut url =
        Url::parse(trimmed).map_err(|_| "嵌入服务 base_url 不是合法的 URL".to_string())?;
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

fn normalize_models_url(base: &str) -> Result<String, ()> {
    let trimmed = base.trim();
    if trimmed.is_empty() {
        return Err(());
    }
    let mut url = Url::parse(trimmed).map_err(|_| ())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(());
    }
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/').to_string();
    let endpoint_path = if path.ends_with("/models") {
        path
    } else if path.ends_with("/v1") {
        format!("{path}/models")
    } else if path.is_empty() {
        "/v1/models".to_string()
    } else {
        format!("{path}/v1/models")
    };
    url.set_path(&endpoint_path);
    Ok(url.to_string())
}

fn map_reqwest_error(err: &reqwest::Error, timeout: u64) -> OpenAiError {
    if err.is_timeout() {
        return OpenAiError::Timeout {
            timeout_secs: timeout,
        };
    }
    if err.is_connect() {
        return OpenAiError::Connect;
    }
    if err.is_builder() {
        return OpenAiError::InvalidUrl;
    }
    OpenAiError::Transport
}

async fn read_limited_body(
    mut response: reqwest::Response,
    timeout: u64,
) -> Result<Vec<u8>, OpenAiError> {
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| map_reqwest_error(&err, timeout))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(OpenAiError::InvalidResponse {
                issue: ResponseIssue::TooLarge,
                raw_usage: None,
            });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn token_count(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|number| number.is_finite() && *number >= 0.0)
            .map(|number| number.round() as u64)
    })
}

fn parse_usage(root: &Value) -> Option<RawUsage> {
    let usage = root.get("usage")?.as_object()?;
    Some(RawUsage {
        prompt_tokens: usage.get("prompt_tokens").and_then(token_count),
        completion_tokens: usage.get("completion_tokens").and_then(token_count),
    })
}

/// Read `choices[0].finish_reason` as a lower-cased string. Missing or
/// non-string values are treated as absent, never as truncation.
fn parse_finish_reason(root: &Value) -> Option<String> {
    root.get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|first| first.get("finish_reason"))
        .and_then(Value::as_str)
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
}

fn finish_reason_is_length(reason: Option<&str>) -> bool {
    matches!(reason, Some("length") | Some("max_tokens"))
}

/// Read `usage.completion_tokens_details.reasoning_tokens`, falling back to
/// the top-level `usage.reasoning_tokens` used by some compatible providers.
fn parse_reasoning_tokens(root: &Value) -> Option<u64> {
    let usage = root.get("usage")?.as_object()?;
    let from_details = usage
        .get("completion_tokens_details")
        .and_then(Value::as_object)
        .and_then(|details| details.get("reasoning_tokens"))
        .and_then(token_count);
    from_details.or_else(|| usage.get("reasoning_tokens").and_then(token_count))
}

/// Whether `choices[0].message.reasoning_content` contains non-empty text.
fn has_reasoning_content(root: &Value) -> bool {
    root.get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|first| first.get("message"))
        .and_then(|message| message.get("reasoning_content"))
        .and_then(Value::as_str)
        .map(|text| !text.trim().is_empty())
        .unwrap_or(false)
}

/// Extract `choices[0].message.content`, accepting a string or a text-part
/// array (equivalent to the original workflow/dialogue extractors).
///
/// Empty content is returned as an empty string so callers can distinguish
/// truncation (which may legitimately have empty content) from other shape
/// errors before applying the `EmptyContent` rule.
fn extract_content_text(root: &Value) -> Result<String, ResponseIssue> {
    let choices = root
        .get("choices")
        .and_then(Value::as_array)
        .ok_or(ResponseIssue::MissingContent)?;
    let first = choices.first().ok_or(ResponseIssue::MissingContent)?;
    let message = first.get("message").ok_or(ResponseIssue::MissingContent)?;
    let content = message
        .get("content")
        .ok_or(ResponseIssue::MissingContent)?;

    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let mut out = String::new();
            for part in parts {
                let Some(part) = part.as_object() else {
                    return Err(ResponseIssue::BadContent(
                        "content 数组项必须是对象".to_string(),
                    ));
                };
                let part_type = part.get("type").and_then(Value::as_str);
                if matches!(part_type, Some("text") | None) {
                    let Some(fragment) = part.get("text").and_then(Value::as_str) else {
                        return Err(ResponseIssue::BadContent(
                            "text 片段缺少字符串 text".to_string(),
                        ));
                    };
                    out.push_str(fragment);
                }
            }
            out
        }
        _ => return Err(ResponseIssue::BadContent("content 类型不支持".to_string())),
    };
    Ok(text)
}

pub(crate) async fn chat(
    client: &reqwest::Client,
    input: ChatHttpInput<'_>,
) -> Result<ChatHttpSuccess, OpenAiError> {
    let timeout = timeout_secs(input.timeout_secs);
    let endpoint = normalize_chat_url(input.base_url, input.endpoint_style)
        .map_err(|_| OpenAiError::InvalidUrl)?;
    let mut body = json!({
        "model": input.model,
        "messages": [
            {"role": "system", "content": input.system},
            {"role": "user", "content": input.user},
        ],
        "temperature": input.temperature,
        "stream": false,
    });
    if let Some(max_tokens) = input.max_tokens {
        body["max_tokens"] = json!(max_tokens);
    }
    if let Some(reasoning_effort) = input
        .reasoning_effort
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        body["reasoning_effort"] = json!(reasoning_effort);
    }

    let duration = Duration::from_secs(timeout);
    let mut request = client
        .post(&endpoint)
        .header(ACCEPT, "application/json")
        .timeout(duration)
        .json(&body);
    if let Some(user_agent) = input.user_agent {
        request = request.header(USER_AGENT, user_agent);
    }
    if let Some(api_key) = input.api_key {
        request = request.header(AUTHORIZATION, format!("Bearer {api_key}"));
    }

    let call = async {
        let response = request
            .send()
            .await
            .map_err(|err| map_reqwest_error(&err, timeout))?;
        let status = response.status();
        if !status.is_success() {
            return Err(OpenAiError::Http(status.as_u16()));
        }
        read_limited_body(response, timeout).await
    };
    let body_bytes = match tokio::time::timeout(duration, call).await {
        Ok(result) => result?,
        Err(_) => {
            return Err(OpenAiError::Timeout {
                timeout_secs: timeout,
            })
        }
    };

    let root: Value =
        serde_json::from_slice(&body_bytes).map_err(|_| OpenAiError::InvalidResponse {
            issue: ResponseIssue::NotJson,
            raw_usage: None,
        })?;
    let raw_usage = parse_usage(&root);
    let finish_reason = parse_finish_reason(&root);
    let reasoning_tokens = parse_reasoning_tokens(&root);
    let has_reasoning = has_reasoning_content(&root);
    let content_result = extract_content_text(&root);

    // Truncation must be diagnosed before content shape/empty checks: the
    // provider may return empty content (all budget spent on reasoning) or a
    // partial non-JSON fragment, and both are deterministic max_tokens cuts.
    if finish_reason_is_length(finish_reason.as_deref()) {
        let completion_tokens = raw_usage.and_then(|usage| usage.completion_tokens);
        let has_partial_content = match &content_result {
            Ok(text) => !text.trim().is_empty(),
            Err(_) => false,
        };
        tracing::debug!(
            finish_reason = finish_reason.as_deref().unwrap_or("length"),
            max_tokens = ?input.max_tokens,
            completion_tokens = ?completion_tokens,
            reasoning_tokens = ?reasoning_tokens,
            has_partial_content,
            has_reasoning_content = has_reasoning,
            "model response truncated at output token limit"
        );
        return Err(OpenAiError::InvalidResponse {
            issue: ResponseIssue::Truncated {
                max_tokens: input.max_tokens,
                completion_tokens,
                reasoning_tokens,
                has_partial_content,
            },
            raw_usage,
        });
    }

    let content = match content_result {
        Ok(text) if text.trim().is_empty() => {
            if has_reasoning {
                tracing::debug!(
                    reasoning_tokens = ?reasoning_tokens,
                    "model response content is empty while reasoning_content is present"
                );
            }
            return Err(OpenAiError::InvalidResponse {
                issue: ResponseIssue::EmptyContent,
                raw_usage,
            });
        }
        Ok(text) => text,
        Err(issue) => {
            return Err(OpenAiError::InvalidResponse { issue, raw_usage });
        }
    };
    let (prompt_tokens, completion_tokens) = match raw_usage {
        Some(usage) => (usage.prompt_tokens, usage.completion_tokens),
        None => (None, None),
    };
    Ok(ChatHttpSuccess {
        content,
        prompt_tokens,
        completion_tokens,
    })
}

/// Parse an OpenAI-compatible embeddings response body into vectors.
///
/// Validates item count, indices, finite numeric values, non-empty vectors and
/// uniform dimensions. Error strings describe the shape problem only — never
/// the response body or request content.
pub fn parse_embeddings(body: &[u8], expected: usize) -> Result<Vec<Vec<f32>>, String> {
    let root: Value = serde_json::from_slice(body)
        .map_err(|_| "嵌入服务响应格式错误：不是合法 JSON".to_string())?;
    parse_embeddings_root(&root, expected)
}

fn parse_embeddings_root(root: &Value, expected: usize) -> Result<Vec<Vec<f32>>, String> {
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

pub(crate) async fn embeddings(
    client: &reqwest::Client,
    input: EmbeddingsHttpInput<'_>,
) -> Result<EmbeddingsHttpSuccess, OpenAiError> {
    let timeout = timeout_secs(input.timeout_secs);
    let endpoint = normalize_embeddings_url(input.base_url).map_err(|_| OpenAiError::InvalidUrl)?;
    let body = serde_json::to_vec(&json!({
        "model": input.model,
        "input": input.inputs,
    }))
    .map_err(|_| OpenAiError::Transport)?;

    let duration = Duration::from_secs(timeout);
    let mut request = client
        .post(&endpoint)
        .header(ACCEPT, "application/json")
        .timeout(duration)
        .body(body);
    if let Some(api_key) = input.api_key {
        request = request.header(AUTHORIZATION, format!("Bearer {api_key}"));
    }

    let call = async {
        let response = request
            .send()
            .await
            .map_err(|err| map_reqwest_error(&err, timeout))?;
        let status = response.status();
        if !status.is_success() {
            return Err(OpenAiError::Http(status.as_u16()));
        }
        read_limited_body(response, timeout).await
    };
    let body_bytes = match tokio::time::timeout(duration, call).await {
        Ok(result) => result?,
        Err(_) => {
            return Err(OpenAiError::Timeout {
                timeout_secs: timeout,
            })
        }
    };

    let root: Value =
        serde_json::from_slice(&body_bytes).map_err(|_| OpenAiError::InvalidResponse {
            issue: ResponseIssue::BadPayload("嵌入服务响应格式错误：不是合法 JSON".to_string()),
            raw_usage: None,
        })?;
    let vectors = parse_embeddings_root(&root, input.inputs.len()).map_err(|message| {
        OpenAiError::InvalidResponse {
            issue: ResponseIssue::BadPayload(message),
            raw_usage: None,
        }
    })?;
    let usage = root
        .get("usage")
        .and_then(Value::as_object)
        .map(|usage| RawUsage {
            prompt_tokens: usage
                .get("prompt_tokens")
                .and_then(token_count)
                .or_else(|| usage.get("total_tokens").and_then(token_count)),
            completion_tokens: usage.get("completion_tokens").and_then(token_count),
        });
    Ok(EmbeddingsHttpSuccess { vectors, usage })
}

/// Minimal connectivity probe for a provider: `GET {base}/v1/models`.
pub(crate) async fn list_models(
    client: &reqwest::Client,
    base_url: &str,
    api_key: Option<&str>,
    timeout_secs_value: u64,
) -> Result<(), OpenAiError> {
    let timeout = timeout_secs(timeout_secs_value);
    let endpoint = normalize_models_url(base_url).map_err(|_| OpenAiError::InvalidUrl)?;
    let duration = Duration::from_secs(timeout);
    let mut request = client
        .get(&endpoint)
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, "Baton/0.1")
        .timeout(duration);
    if let Some(api_key) = api_key {
        request = request.header(AUTHORIZATION, format!("Bearer {api_key}"));
    }
    let call = async {
        let response = request
            .send()
            .await
            .map_err(|err| map_reqwest_error(&err, timeout))?;
        let status = response.status();
        if !status.is_success() {
            return Err(OpenAiError::Http(status.as_u16()));
        }
        // Drain a bounded amount so the connection can be reused; the models
        // list content itself is not used.
        let _ = read_limited_body(response, timeout).await;
        Ok(())
    };
    match tokio::time::timeout(duration, call).await {
        Ok(result) => result,
        Err(_) => Err(OpenAiError::Timeout {
            timeout_secs: timeout,
        }),
    }
}

fn invalid_models_response(detail: impl Into<String>) -> OpenAiError {
    OpenAiError::InvalidResponse {
        issue: ResponseIssue::BadPayload(detail.into()),
        raw_usage: None,
    }
}

/// Parse an OpenAI-compatible models response body.
///
/// Filters blank/non-string IDs, de-duplicates by ID, caps the result at
/// `MAX_MODEL_LIST_ENTRIES` and sorts by ID for deterministic ordering.
fn parse_models_root(root: &Value) -> Result<Vec<ModelListEntry>, OpenAiError> {
    let data = root
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid_models_response("响应缺少 data 数组"))?;
    let mut seen: HashSet<String> = HashSet::new();
    let mut entries: Vec<ModelListEntry> = Vec::new();
    for item in data {
        let Some(object) = item.as_object() else {
            continue;
        };
        let Some(id) = object
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        let owned_by = object
            .get("owned_by")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let created = object.get("created").and_then(Value::as_i64);
        entries.push(ModelListEntry {
            id: id.to_string(),
            owned_by,
            created,
        });
    }
    entries.sort_by(|left, right| left.id.cmp(&right.id));
    entries.truncate(MAX_MODEL_LIST_ENTRIES);
    Ok(entries)
}

/// Fetch and parse the model list of an OpenAI-compatible provider
/// (`GET {base}/models`).
///
/// Uses the same URL normalization, redirect-free client expectation, bounded
/// body size and timeout semantics as [`list_models`]. Errors never include the
/// API key or upstream response body.
pub(crate) async fn list_models_detailed(
    client: &reqwest::Client,
    base_url: &str,
    api_key: Option<&str>,
    timeout_secs_value: u64,
) -> Result<Vec<ModelListEntry>, OpenAiError> {
    let timeout = timeout_secs(timeout_secs_value);
    let endpoint = normalize_models_url(base_url).map_err(|_| OpenAiError::InvalidUrl)?;
    let duration = Duration::from_secs(timeout);
    let mut request = client
        .get(&endpoint)
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, "Baton/0.1")
        .timeout(duration);
    if let Some(api_key) = api_key {
        request = request.header(AUTHORIZATION, format!("Bearer {api_key}"));
    }
    let call = async {
        let response = request
            .send()
            .await
            .map_err(|err| map_reqwest_error(&err, timeout))?;
        let status = response.status();
        if !status.is_success() {
            return Err(OpenAiError::Http(status.as_u16()));
        }
        read_limited_body(response, timeout).await
    };
    let body_bytes = match tokio::time::timeout(duration, call).await {
        Ok(result) => result?,
        Err(_) => {
            return Err(OpenAiError::Timeout {
                timeout_secs: timeout,
            })
        }
    };
    let root: Value =
        serde_json::from_slice(&body_bytes).map_err(|_| OpenAiError::InvalidResponse {
            issue: ResponseIssue::NotJson,
            raw_usage: None,
        })?;
    parse_models_root(&root)
}
