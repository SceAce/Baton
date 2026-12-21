//! Q — Search module: public web search with provenance and duplicate merging.
//!
//! The module talks to one configured search provider and turns its response
//! into [`SearchResult`] values that keep the original links as provenance.
//! Design rules:
//!
//! * **Nothing raw leaves the machine.** The query is always run through
//!   [`crate::privacy::sanitize_query`] with the request's [`SharePolicy`]. If
//!   the sanitized query no longer contains any usable text, the request is
//!   rejected locally and no HTTP call is made.
//! * **No silent fallback.** A missing configuration is reported as
//!   [`ModuleStatus::Unconfigured`], a timeout as [`ModuleStatus::Timeout`],
//!   HTTP/format/connection problems as [`ModuleStatus::Error`], and an empty
//!   result set as [`ModuleStatus::NoMatch`]. The module never fabricates
//!   results or falls back to canned answers.
//! * **Provider support.** SearXNG (JSON), Tavily, Brave Search, DuckDuckGo
//!   HTML and DeepSeek search (`POST {base}/tools/search`) are implemented.
//!   DuckDuckGo is parsed from the HTML endpoint with a conservative parser:
//!   redirect links are unwrapped, challenge pages and unrecognised pages are
//!   reported as errors, and a genuine "no results" page becomes `NoMatch`.
//! * **Errors never echo secrets.** Error strings contain only a generic
//!   cause and, for HTTP failures, the status code. They never contain the
//!   API key, the request body, the raw query or the provider's response body.
//! * **External content is data.** Titles/summaries are whitespace-normalised
//!   plain text with control characters removed and length caps applied. They
//!   are never executed or interpreted.
//!
//! # URL merging
//!
//! Results are grouped by a canonical URL key: scheme/host are lower-cased,
//! the fragment, common tracking parameters (`utm_*`, `fbclid`, `gclid`, ...)
//! and trailing slashes are removed. Only `http`/`https` links are accepted.
//! The first occurrence supplies the primary `title`/`url`/`summary`; later
//! occurrences add distinct original `sources` (`SearchSource { title, url }`)
//! and distinct summary fragments (joined with newlines and capped at
//! [`SUMMARY_MAX_CHARS`]). The primary link is included in `sources` as well,
//! so `sources` is the full provenance list for the merged result. Results are
//! truncated to `config.max_results` *after* merging.
//!
//! # Configuration
//!
//! * `searxng`: `base_url` required; `GET {base}/search?q=...&format=json`.
//! * `tavily`: `api_key` required; `base_url` defaults to
//!   `https://api.tavily.com`; `POST {base}/search` with a JSON body and an
//!   `Authorization: Bearer` header.
//! * `brave`: `api_key` required; `base_url` defaults to
//!   `https://api.search.brave.com`; `GET {base}/res/v1/web/search` with the
//!   `X-Subscription-Token` header.
//! * `duckduckgo`: no key; `base_url` defaults to `https://html.duckduckgo.com`;
//!   `GET {base}/html/?q=...`.
//! * `deepseek`: `api_key` (or `api_key_env`) required; `base_url` defaults to
//!   `https://api.deepseek.com/v1`; `POST {base}/tools/search` with a JSON body
//!   `{query, count, need_content}` plus optional `ori_question`/`localization`.
//!
//! HTTP redirects are not followed so that API-key headers cannot be forwarded
//! to an unexpected host; a 3xx response is reported as an HTTP error.

use crate::config::{SearchConfig, SearchProvider};
use crate::privacy;
use crate::types::{
    ModelUsage, ModuleStatus, SearchOutcome, SearchRequest, SearchResult, SearchSource, SharePolicy,
};
use regex::Regex;
use reqwest::header::ACCEPT;
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};
use url::Url;

const USER_AGENT: &str = "Baton/0.1";
const DEFAULT_TAVILY_BASE_URL: &str = "https://api.tavily.com";
const DEFAULT_BRAVE_BASE_URL: &str = "https://api.search.brave.com";
const DEFAULT_DUCKDUCKGO_BASE_URL: &str = "https://html.duckduckgo.com";
const DEFAULT_DEEPSEEK_BASE_URL: &str = "https://api.deepseek.com/v1";
/// Estimated DeepSeek search price: $0.75 per 1000 calls.
const DEEPSEEK_COST_PER_CALL_USD: f64 = 0.00075;

/// Hard caps applied to external content before it is stored in a result.
const TITLE_MAX_CHARS: usize = 300;
const SUMMARY_MAX_CHARS: usize = 1200;
/// Maximum number of raw provider items processed per request. This bounds the
/// work done on a hostile or misbehaving provider response.
const MAX_RAW_RESULTS: usize = 200;
/// Maximum response body size read from a provider (bytes).
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum accepted URL length (characters). Longer links are discarded.
const MAX_URL_CHARS: usize = 4096;
/// Upper bound for the provider-side result count parameter.
const PROVIDER_MAX_RESULTS_CAP: usize = 20;

/// Placeholders produced by [`crate::privacy::sanitize_text`].
const REDACTION_TOKENS: [&str; 3] = [
    "[REDACTED_SECRET]",
    "[REDACTED_PRIVATE]",
    "[REDACTED_CANDIDATE]",
];

#[derive(Clone)]
struct SearchRuntime {
    config: SearchConfig,
    http: Result<reqwest::Client, ()>,
}

fn build_runtime(config: &SearchConfig) -> SearchRuntime {
    let timeout = Duration::from_secs(timeout_secs(&config.timeout_secs));
    let http = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout)
        .user_agent(USER_AGENT)
        // Never forward credentials (e.g. Brave's subscription token) to a
        // redirect target. A 3xx is reported as an error instead.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| ());
    SearchRuntime {
        config: config.clone(),
        http,
    }
}

/// Search service constructed from [`SearchConfig`].
///
/// The service is cheap to clone, safe to share across tasks and can be
/// reconfigured at runtime by the config API (redirects stay disabled).
#[derive(Clone)]
pub struct SearchService {
    runtime: Arc<RwLock<SearchRuntime>>,
}

impl fmt::Debug for SearchService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let runtime = self.runtime.read().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("SearchService")
            .field("config", &runtime.config)
            .finish()
    }
}

impl SearchService {
    pub fn new(config: &SearchConfig) -> Self {
        Self {
            runtime: Arc::new(RwLock::new(build_runtime(config))),
        }
    }

    /// Hot-reconfigure the provider configuration and rebuild the HTTP client.
    pub fn reconfigure(&self, config: SearchConfig) {
        let runtime = build_runtime(&config);
        let mut guard = self.runtime.write().unwrap_or_else(|e| e.into_inner());
        *guard = runtime;
    }

    fn config_snapshot(&self) -> SearchConfig {
        self.runtime
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .clone()
    }

    /// Provider name, or `"unconfigured"` when no provider is selected.
    pub fn provider_name(&self) -> String {
        self.config_snapshot().mode_label()
    }

    /// Whether the required provider configuration is present and non-empty.
    ///
    /// This matches [`SearchConfig::is_configured`] while also rejecting
    /// whitespace-only values. A malformed URL is still treated as configured
    /// and fails later with a generic configuration error.
    pub fn is_configured(&self) -> bool {
        let config = self.config_snapshot();
        match config.provider {
            None => false,
            Some(SearchProvider::Searxng) => non_empty(config.base_url.as_deref()).is_some(),
            Some(SearchProvider::Tavily)
            | Some(SearchProvider::Brave)
            | Some(SearchProvider::DeepSeek) => config.resolved_api_key().is_some(),
            Some(SearchProvider::DuckDuckGo) => true,
        }
    }

    /// Run one sanitized public search.
    pub async fn search(&self, req: &SearchRequest) -> SearchOutcome {
        let started = Instant::now();
        let config_snapshot = self.config_snapshot();
        let provider = config_snapshot.mode_label();

        if !self.is_configured() {
            let error = format!("搜索服务未配置：{}", self.unconfigured_reason());
            tracing::debug!(provider = %provider, "search service is not configured");
            return SearchOutcome {
                status: ModuleStatus::Unconfigured,
                results: Vec::new(),
                provider,
                error: Some(error),
                duration_ms: elapsed_ms(started),
                usage: None,
                external_calls: 0,
            };
        }

        let Some(provider_kind) = config_snapshot.provider else {
            // Defensive: `is_configured` is false without a provider.
            return SearchOutcome {
                status: ModuleStatus::Unconfigured,
                results: Vec::new(),
                provider,
                error: Some("搜索服务未配置：未指定搜索提供方".to_string()),
                duration_ms: elapsed_ms(started),
                usage: None,
                external_calls: 0,
            };
        };

        // Sanitize before anything is sent. No HTTP request is made when the
        // query is empty or fully redacted by the share policy.
        let query = match prepare_search_query(&req.share, &req.query) {
            Ok(query) => query,
            Err(message) => {
                return SearchOutcome {
                    status: ModuleStatus::Error,
                    results: Vec::new(),
                    provider,
                    error: Some(message.to_string()),
                    duration_ms: elapsed_ms(started),
                    usage: None,
                    external_calls: 0,
                };
            }
        };

        let timeout = timeout_secs(&config_snapshot.timeout_secs);
        let fetched = tokio::time::timeout(
            Duration::from_secs(timeout),
            self.execute(provider_kind, &query, &req.share),
        )
        .await;

        let raw = match fetched {
            Ok(Ok(raw)) => raw,
            Ok(Err(failure)) => return failure.into_outcome(provider, started),
            Err(_) => {
                tracing::warn!(provider = %provider, timeout_secs = timeout, "search request timed out");
                return SearchOutcome {
                    status: ModuleStatus::Timeout,
                    results: Vec::new(),
                    provider,
                    error: Some(format!("搜索服务请求超时（超过 {timeout} 秒）")),
                    duration_ms: elapsed_ms(started),
                    usage: None,
                    external_calls: 1,
                };
            }
        };

        let results = merge_results(raw, config_snapshot.max_results);
        let duration_ms = elapsed_ms(started);
        let usage = if provider_kind == SearchProvider::DeepSeek {
            Some(deepseek_usage(duration_ms))
        } else {
            None
        };
        if results.is_empty() {
            SearchOutcome {
                status: ModuleStatus::NoMatch,
                results: Vec::new(),
                provider,
                error: None,
                duration_ms,
                usage,
                external_calls: 1,
            }
        } else {
            SearchOutcome {
                status: ModuleStatus::Ok,
                results,
                provider,
                error: None,
                duration_ms,
                usage,
                external_calls: 1,
            }
        }
    }

    // -- Configuration helpers ------------------------------------------------

    fn api_key(&self) -> Option<String> {
        self.config_snapshot().resolved_api_key()
    }

    fn effective_base_url(&self) -> Option<String> {
        let config = self.config_snapshot();
        if let Some(base) = non_empty(config.base_url.as_deref()) {
            return Some(base.to_string());
        }
        match config.provider {
            Some(SearchProvider::Tavily) => Some(DEFAULT_TAVILY_BASE_URL.to_string()),
            Some(SearchProvider::Brave) => Some(DEFAULT_BRAVE_BASE_URL.to_string()),
            Some(SearchProvider::DuckDuckGo) => Some(DEFAULT_DUCKDUCKGO_BASE_URL.to_string()),
            Some(SearchProvider::DeepSeek) => Some(DEFAULT_DEEPSEEK_BASE_URL.to_string()),
            Some(SearchProvider::Searxng) | None => None,
        }
    }

    fn provider_max_results(&self) -> usize {
        self.config_snapshot()
            .max_results
            .clamp(1, PROVIDER_MAX_RESULTS_CAP)
    }

    fn http_client(&self) -> Result<reqwest::Client, SearchFailure> {
        self.runtime
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .http
            .clone()
            .map_err(|_| SearchFailure::error("无法初始化搜索服务 HTTP 客户端"))
    }

    fn unconfigured_reason(&self) -> String {
        let config = self.config_snapshot();
        match config.provider {
            None => "未指定搜索提供方（请设置 BATON_SEARCH_PROVIDER）".to_string(),
            Some(SearchProvider::Searxng) => {
                "searxng 缺少 base_url（请设置 BATON_SEARCH_BASE_URL）".to_string()
            }
            Some(SearchProvider::Tavily) => {
                "tavily 缺少 API key（请设置 BATON_SEARCH_API_KEY）".to_string()
            }
            Some(SearchProvider::Brave) => {
                "brave 缺少 API key（请设置 BATON_SEARCH_API_KEY）".to_string()
            }
            Some(SearchProvider::DeepSeek) => {
                "deepseek 缺少 API key（请设置 BATON_SEARCH_API_KEY 或 api_key_env）".to_string()
            }
            Some(SearchProvider::DuckDuckGo) => "duckduckgo 搜索服务未就绪".to_string(),
        }
    }

    // -- Provider dispatch ----------------------------------------------------

    async fn execute(
        &self,
        provider: SearchProvider,
        query: &str,
        policy: &SharePolicy,
    ) -> Result<Vec<RawSearchResult>, SearchFailure> {
        let base = self
            .effective_base_url()
            .ok_or_else(|| SearchFailure::error("搜索服务配置无效：缺少 base_url"))?;
        match provider {
            SearchProvider::Searxng => self.search_searxng(&base, query).await,
            SearchProvider::Tavily => self.search_tavily(&base, query).await,
            SearchProvider::Brave => self.search_brave(&base, query).await,
            SearchProvider::DuckDuckGo => self.search_duckduckgo(&base, query).await,
            SearchProvider::DeepSeek => self.search_deepseek(&base, query, policy).await,
        }
    }

    async fn search_searxng(
        &self,
        base: &str,
        query: &str,
    ) -> Result<Vec<RawSearchResult>, SearchFailure> {
        let endpoint = provider_endpoint(base, SearchProvider::Searxng)?;
        let client = self.http_client()?;
        let request = client
            .get(endpoint)
            .query(&[("q", query), ("format", "json")])
            .header(ACCEPT, "application/json");
        let body = self.send(SearchProvider::Searxng.as_str(), request).await?;
        let value = parse_json_body(&body).map_err(|e| e.mark_http())?;
        let items = json_results_array(&value, "results", "results").map_err(|e| e.mark_http())?;
        let mut raw = Vec::new();
        for item in items {
            if !item.is_object() {
                continue;
            }
            let Some(url) = item.get("url").and_then(Value::as_str) else {
                continue;
            };
            let title = item.get("title").and_then(Value::as_str).unwrap_or("");
            let summary = item
                .get("content")
                .and_then(Value::as_str)
                .or_else(|| item.get("snippet").and_then(Value::as_str))
                .unwrap_or("");
            raw.push(RawSearchResult::new(title, url, summary));
        }
        Ok(raw)
    }

    async fn search_tavily(
        &self,
        base: &str,
        query: &str,
    ) -> Result<Vec<RawSearchResult>, SearchFailure> {
        let endpoint = provider_endpoint(base, SearchProvider::Tavily)?;
        let api_key = self
            .api_key()
            .ok_or_else(|| SearchFailure::error("搜索服务未配置：tavily 缺少 API key"))?;
        let client = self.http_client()?;
        let payload = serde_json::json!({
            "api_key": api_key,
            "query": query,
            "max_results": self.provider_max_results(),
            "search_depth": "basic",
        });
        let request = client
            .post(endpoint)
            .bearer_auth(&api_key)
            .header(ACCEPT, "application/json")
            .json(&payload);
        let body = self.send(SearchProvider::Tavily.as_str(), request).await?;
        let value = parse_json_body(&body).map_err(|e| e.mark_http())?;
        let items = json_results_array(&value, "results", "results").map_err(|e| e.mark_http())?;
        let mut raw = Vec::new();
        for item in items {
            if !item.is_object() {
                continue;
            }
            let Some(url) = item.get("url").and_then(Value::as_str) else {
                continue;
            };
            let title = item.get("title").and_then(Value::as_str).unwrap_or("");
            let summary = item.get("content").and_then(Value::as_str).unwrap_or("");
            raw.push(RawSearchResult::new(title, url, summary));
        }
        Ok(raw)
    }

    async fn search_brave(
        &self,
        base: &str,
        query: &str,
    ) -> Result<Vec<RawSearchResult>, SearchFailure> {
        let endpoint = provider_endpoint(base, SearchProvider::Brave)?;
        let api_key = self
            .api_key()
            .ok_or_else(|| SearchFailure::error("搜索服务未配置：brave 缺少 API key"))?;
        let client = self.http_client()?;
        let count = self.provider_max_results().to_string();
        let request = client
            .get(endpoint)
            .query(&[("q", query), ("count", count.as_str())])
            .header("X-Subscription-Token", api_key.as_str())
            .header(ACCEPT, "application/json");
        let body = self.send(SearchProvider::Brave.as_str(), request).await?;
        let value = parse_json_body(&body).map_err(|e| e.mark_http())?;
        let web = value.get("web").ok_or_else(|| {
            SearchFailure::error("搜索服务响应格式不符合预期：缺少 web 对象").mark_http()
        })?;
        let items = json_results_array(web, "results", "web.results").map_err(|e| e.mark_http())?;
        let mut raw = Vec::new();
        for item in items {
            if !item.is_object() {
                continue;
            }
            let Some(url) = item.get("url").and_then(Value::as_str) else {
                continue;
            };
            let title = item.get("title").and_then(Value::as_str).unwrap_or("");
            let summary = item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            raw.push(RawSearchResult::new(title, url, summary));
        }
        Ok(raw)
    }

    async fn search_deepseek(
        &self,
        base: &str,
        query: &str,
        policy: &SharePolicy,
    ) -> Result<Vec<RawSearchResult>, SearchFailure> {
        let endpoint = provider_endpoint(base, SearchProvider::DeepSeek)?;
        let api_key = self
            .api_key()
            .ok_or_else(|| SearchFailure::error("搜索服务未配置：deepseek 缺少 API key"))?;
        let client = self.http_client()?;
        let config = self.config_snapshot();
        let mut payload = serde_json::json!({
            "query": query,
            "count": config.count.clamp(1, 50),
            "need_content": config.need_content,
        });
        if let Some(ori) = config
            .ori_question
            .as_deref()
            .map(|value| privacy::sanitize_text(policy, value))
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            payload["ori_question"] = serde_json::json!(ori);
        }
        if let Some(localization) = config
            .localization
            .as_deref()
            .map(|value| privacy::sanitize_text(policy, value))
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            payload["localization"] = serde_json::json!(localization);
        }
        let request = client
            .post(endpoint)
            .bearer_auth(&api_key)
            .header(ACCEPT, "application/json")
            .json(&payload);
        let body = self
            .send(SearchProvider::DeepSeek.as_str(), request)
            .await?;
        let value = parse_json_body(&body).map_err(|e| e.mark_http())?;
        let items = json_results_array(&value, "results", "results").map_err(|e| e.mark_http())?;
        let mut raw = Vec::new();
        for item in items {
            if !item.is_object() {
                continue;
            }
            let Some(url) = item.get("url").and_then(Value::as_str) else {
                continue;
            };
            let title = str_field(item, "title").unwrap_or("");
            let summary = first_str_field(item, &["summary", "snippet", "content"]).unwrap_or("");
            let site_name = str_field(item, "site_name")
                .map(|value| clean_external_text(value, 120))
                .filter(|value| !value.is_empty());
            let date = str_field(item, "date")
                .map(|value| clean_external_text(value, 80))
                .filter(|value| !value.is_empty());
            let score = item
                .get("rerank_score")
                .and_then(Value::as_f64)
                .or_else(|| item.get("authority").and_then(Value::as_f64))
                .filter(|value| value.is_finite());
            raw.push(RawSearchResult {
                title: title.to_string(),
                url: url.to_string(),
                summary: summary.to_string(),
                site_name,
                date,
                score,
            });
            if raw.len() >= MAX_RAW_RESULTS {
                break;
            }
        }
        Ok(raw)
    }

    async fn search_duckduckgo(
        &self,
        base: &str,
        query: &str,
    ) -> Result<Vec<RawSearchResult>, SearchFailure> {
        let endpoint = provider_endpoint(base, SearchProvider::DuckDuckGo)?;
        let client = self.http_client()?;
        let request = client
            .get(endpoint)
            .query(&[("q", query)])
            .header(ACCEPT, "text/html,application/xhtml+xml");
        let body = self
            .send(SearchProvider::DuckDuckGo.as_str(), request)
            .await?;
        let html = String::from_utf8_lossy(&body);
        parse_duckduckgo_html(&html).map_err(|e| e.mark_http())
    }

    // -- HTTP plumbing --------------------------------------------------------

    async fn send(
        &self,
        provider: &str,
        request: reqwest::RequestBuilder,
    ) -> Result<Vec<u8>, SearchFailure> {
        let response = request
            .send()
            .await
            .map_err(|error| request_failure(&error).mark_http())?;
        let status = response.status();
        if !status.is_success() {
            tracing::warn!(
                provider = %provider,
                status = status.as_u16(),
                "search provider returned non-success HTTP status"
            );
            return Err(
                SearchFailure::error(http_status_error(provider, status.as_u16())).mark_http(),
            );
        }
        read_response_body(response)
            .await
            .map_err(SearchFailure::mark_http)
    }
}

// ---------------------------------------------------------------------------
// Failure handling
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct SearchFailure {
    status: ModuleStatus,
    message: String,
    http_attempted: bool,
}

impl SearchFailure {
    fn timeout(message: impl Into<String>) -> Self {
        Self {
            status: ModuleStatus::Timeout,
            message: message.into(),
            http_attempted: false,
        }
    }

    fn error(message: impl Into<String>) -> Self {
        Self {
            status: ModuleStatus::Error,
            message: message.into(),
            http_attempted: false,
        }
    }

    fn mark_http(mut self) -> Self {
        self.http_attempted = true;
        self
    }

    fn into_outcome(self, provider: String, started: Instant) -> SearchOutcome {
        SearchOutcome {
            status: self.status,
            results: Vec::new(),
            provider,
            error: Some(self.message),
            duration_ms: elapsed_ms(started),
            usage: None,
            external_calls: u64::from(self.http_attempted),
        }
    }
}

/// Map a transport error to a generic Chinese message. The original reqwest
/// error is intentionally not echoed: it can contain the request URL and
/// transport details that do not belong in user-facing errors or logs.
fn request_failure(error: &reqwest::Error) -> SearchFailure {
    if error.is_timeout() {
        SearchFailure::timeout("搜索服务请求超时")
    } else if error.is_connect() {
        SearchFailure::error("无法连接到搜索服务")
    } else if error.is_body() || error.is_decode() {
        SearchFailure::error("读取搜索服务响应失败")
    } else {
        SearchFailure::error("搜索服务请求失败")
    }
}

async fn read_response_body(mut response: reqwest::Response) -> Result<Vec<u8>, SearchFailure> {
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| request_failure(&error))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(SearchFailure::error("搜索服务响应体过大"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn parse_json_body(body: &[u8]) -> Result<Value, SearchFailure> {
    serde_json::from_slice(body).map_err(|_| SearchFailure::error("搜索服务响应不是有效的 JSON"))
}

/// Fetch `value[section][field]` as an array, or fail with a generic message.
fn json_results_array<'a>(
    value: &'a Value,
    field: &str,
    label: &str,
) -> Result<&'a Vec<Value>, SearchFailure> {
    value.get(field).and_then(Value::as_array).ok_or_else(|| {
        SearchFailure::error(format!("搜索服务响应格式不符合预期：缺少 {label} 数组"))
    })
}

// ---------------------------------------------------------------------------
// Query preparation
// ---------------------------------------------------------------------------

/// Sanitize and validate a search query.
///
/// Returns a user-facing Chinese error when nothing usable remains, so callers
/// can report `Error` without issuing an HTTP request.
fn prepare_search_query(policy: &SharePolicy, raw_query: &str) -> Result<String, &'static str> {
    let sanitized = privacy::sanitize_query(policy, raw_query);
    let trimmed = sanitized.trim();
    if trimmed.is_empty() || query_is_effectively_empty(trimmed) {
        return Err("查询为空或已被安全策略完全脱敏");
    }
    Ok(trimmed.to_string())
}

/// Whether a sanitized query contains anything besides redaction placeholders,
/// punctuation and key names such as `token=` that only introduced a redacted
/// value.
fn query_is_effectively_empty(query: &str) -> bool {
    let mut rest = query.to_string();
    for token in REDACTION_TOKENS {
        rest = rest.replace(token, " ");
    }
    let chars: Vec<char> = rest.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if !chars[index].is_alphanumeric() {
            index += 1;
            continue;
        }
        let mut end = index;
        while end < chars.len() && (chars[end].is_alphanumeric() || matches!(chars[end], '_' | '-'))
        {
            end += 1;
        }
        let mut after = end;
        while after < chars.len() && chars[after].is_whitespace() {
            after += 1;
        }
        if after < chars.len() && chars[after] == '=' {
            // `name=` only introduced a value that was redacted away.
            index = after + 1;
            continue;
        }
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// URL normalization and result merging
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RawSearchResult {
    title: String,
    url: String,
    summary: String,
    site_name: Option<String>,
    date: Option<String>,
    score: Option<f64>,
}

impl RawSearchResult {
    fn new(title: &str, url: &str, summary: &str) -> Self {
        Self {
            title: title.to_string(),
            url: url.to_string(),
            summary: summary.to_string(),
            site_name: None,
            date: None,
            score: None,
        }
    }
}

struct MergedResult {
    title: String,
    url: String,
    sources: Vec<SearchSource>,
    summary_parts: Vec<String>,
    site_name: Option<String>,
    date: Option<String>,
    score: Option<f64>,
}

fn deepseek_usage(duration_ms: u64) -> ModelUsage {
    ModelUsage {
        provider: Some("deepseek".to_string()),
        model: Some("deepseek-search".to_string()),
        cost_usd: DEEPSEEK_COST_PER_CALL_USD,
        calls: 1,
        latency_ms: Some(duration_ms),
        ..ModelUsage::default()
    }
}

fn str_field<'a>(item: &'a Value, name: &str) -> Option<&'a str> {
    item.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn first_str_field<'a>(item: &'a Value, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|name| str_field(item, name))
}

fn http_status_error(provider: &str, status: u16) -> String {
    if provider == SearchProvider::DeepSeek.as_str() {
        match status {
            401 => "搜索服务鉴权失败（HTTP 401，请检查 API key）".to_string(),
            402 => "搜索服务额度不足或未开通（HTTP 402）".to_string(),
            429 => "搜索服务请求过于频繁或额度不足（HTTP 429）".to_string(),
            500..=599 => format!("搜索服务暂时不可用（HTTP {status}）"),
            _ => format!("搜索服务返回 HTTP {status}"),
        }
    } else {
        format!("搜索服务返回 HTTP {status}")
    }
}

fn merge_results(raw: Vec<RawSearchResult>, max_results: usize) -> Vec<SearchResult> {
    let mut merged: Vec<MergedResult> = Vec::new();
    let mut index_by_canonical: HashMap<String, usize> = HashMap::new();

    for item in raw.into_iter().take(MAX_RAW_RESULTS) {
        let Some((original_url, canonical)) = normalize_result_url(&item.url) else {
            continue;
        };

        let title = {
            let cleaned = clean_external_text(&item.title, TITLE_MAX_CHARS);
            if cleaned.is_empty() {
                truncate_hard(&original_url, TITLE_MAX_CHARS)
            } else {
                cleaned
            }
        };
        let summary = clean_external_text(&item.summary, SUMMARY_MAX_CHARS);

        if let Some(&index) = index_by_canonical.get(&canonical) {
            let entry = &mut merged[index];
            if !summary.is_empty() {
                push_summary_part(&mut entry.summary_parts, &summary);
            }
            if !entry
                .sources
                .iter()
                .any(|source| source.url == original_url && source.title == title)
            {
                entry.sources.push(SearchSource {
                    title: title.clone(),
                    url: original_url,
                });
            }
        } else {
            let mut summary_parts = Vec::new();
            if !summary.is_empty() {
                summary_parts.push(summary);
            }
            let sources = vec![SearchSource {
                title: title.clone(),
                url: original_url.clone(),
            }];
            index_by_canonical.insert(canonical, merged.len());
            merged.push(MergedResult {
                title,
                url: original_url,
                sources,
                summary_parts,
                site_name: item.site_name.clone(),
                date: item.date.clone(),
                score: item.score,
            });
        }
    }

    merged
        .into_iter()
        .take(max_results)
        .map(|entry| SearchResult {
            title: entry.title,
            url: entry.url,
            summary: finalize_summary(&entry.summary_parts),
            sources: entry.sources,
            site_name: entry.site_name,
            date: entry.date,
            score: entry.score,
        })
        .collect()
}

fn push_summary_part(parts: &mut Vec<String>, candidate: &str) {
    let candidate = candidate.trim();
    if candidate.is_empty() {
        return;
    }
    if parts
        .iter()
        .any(|part| part == candidate || part.contains(candidate))
    {
        return;
    }
    // If the new fragment is a superset of an earlier one, keep the richer
    // fragment instead of duplicating the shorter text.
    parts.retain(|part| !candidate.contains(part.as_str()));
    parts.push(candidate.to_string());
}

fn finalize_summary(parts: &[String]) -> String {
    let joined = parts.join("\n");
    truncate_hard(&joined, SUMMARY_MAX_CHARS)
}

/// Validate an external URL and return `(original, canonical_key)`.
///
/// Only absolute `http`/`https` links with a host are accepted. The original
/// spelling (trimmed) is preserved for display/provenance; the canonical key is
/// used only for grouping.
fn normalize_result_url(raw: &str) -> Option<(String, String)> {
    let original = raw.trim();
    if original.is_empty() || original.chars().count() > MAX_URL_CHARS {
        return None;
    }
    // Reject embedded whitespace/control characters before parsing: the URL
    // parser silently strips some of them, which could hide malformed links.
    if original
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return None;
    }
    let parsed = Url::parse(original).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return None;
    }
    let canonical = canonicalize_url(parsed);
    Some((original.to_string(), canonical))
}

fn canonicalize_url(mut url: Url) -> String {
    url.set_fragment(None);

    // The URL parser already lower-cases domain hosts; make it explicit for
    // any host spelling that slipped through.
    if let Some(host) = url.host_str() {
        let lower = host.to_ascii_lowercase();
        if lower != host {
            let _ = url.set_host(Some(&lower));
        }
    }

    // Drop tracking parameters but preserve the order and encoding of the
    // remaining query values.
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(name, _)| !is_tracking_param(name))
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    if kept.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(
            kept.iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        );
    }

    // Remove trailing slashes from non-root paths.
    let path = url.path().to_string();
    let trimmed = path.trim_end_matches('/');
    let new_path = if trimmed.is_empty() { "/" } else { trimmed };
    if new_path != path {
        url.set_path(new_path);
    }
    url.to_string()
}

fn is_tracking_param(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("utm_") {
        return true;
    }
    matches!(
        lower.as_str(),
        "fbclid"
            | "gclid"
            | "dclid"
            | "gbraid"
            | "wbraid"
            | "msclkid"
            | "yclid"
            | "twclid"
            | "igshid"
            | "mc_cid"
            | "mc_eid"
            | "_hsenc"
            | "_hsmi"
            | "mkt_tok"
            | "ref_src"
            | "ref_url"
            | "spm"
            | "scm"
            | "vero_id"
            | "wickedid"
            | "oly_anon_id"
            | "oly_enc_id"
            | "_ga"
            | "_gl"
            | "srsltid"
    )
}

/// Normalize untrusted external text into a single-line plain-text fragment.
///
/// Control characters and runs of whitespace become single spaces; leading and
/// trailing whitespace is removed and the result is capped at `max_chars`
/// characters (including the trailing ellipsis when truncation happened).
fn clean_external_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    truncate_hard(&out, max_chars)
}

/// Truncate to at most `max_chars` characters, appending `…` when shortened.
fn truncate_hard(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

// ---------------------------------------------------------------------------
// Provider endpoint normalization
// ---------------------------------------------------------------------------

/// Build the provider endpoint from a user-supplied base URL.
///
/// Normalizes trailing slashes and common base forms (e.g. a SearXNG base that
/// already ends in `/search`, a Brave base that already ends in `/res/v1`, or a
/// DuckDuckGo base that already ends in `/html`) so paths are never duplicated.
fn provider_endpoint(base: &str, provider: SearchProvider) -> Result<String, SearchFailure> {
    let base = base.trim();
    if base.is_empty() {
        return Err(SearchFailure::error("搜索服务配置无效：base_url 为空"));
    }
    let mut url = Url::parse(base).map_err(|_| {
        SearchFailure::error("搜索服务配置无效：base_url 不是有效的 http/https URL")
    })?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(SearchFailure::error(
            "搜索服务配置无效：base_url 不是有效的 http/https URL",
        ));
    }
    url.set_query(None);
    url.set_fragment(None);

    let current = url.path().trim_end_matches('/').to_string();
    let path = match provider {
        SearchProvider::Searxng | SearchProvider::Tavily => {
            if current.ends_with("/search") {
                current
            } else {
                format!("{current}/search")
            }
        }
        SearchProvider::Brave => {
            if current.ends_with("/res/v1/web/search") {
                current
            } else if current.ends_with("/res/v1") {
                format!("{current}/web/search")
            } else {
                format!("{current}/res/v1/web/search")
            }
        }
        SearchProvider::DuckDuckGo => {
            if current.ends_with("/html") {
                format!("{current}/")
            } else {
                format!("{current}/html/")
            }
        }
        SearchProvider::DeepSeek => {
            if current.ends_with("/tools/search") {
                current
            } else if current.is_empty() {
                let host = url.host_str().unwrap_or("");
                if host.eq_ignore_ascii_case("api.deepseek.com") {
                    "/v1/tools/search".to_string()
                } else {
                    "/tools/search".to_string()
                }
            } else {
                format!("{current}/tools/search")
            }
        }
    };
    url.set_path(&path);
    Ok(url.to_string())
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

fn timeout_secs(configured: &u64) -> u64 {
    (*configured).max(1)
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

// ---------------------------------------------------------------------------
// DuckDuckGo HTML parsing
// ---------------------------------------------------------------------------
//
// DuckDuckGo has no stable public JSON API, so the HTML endpoint is parsed with
// conservative regular expressions. The parser only trusts `result__a` anchors
// and their following snippets. Anything that looks like an anti-bot challenge
// page, an unrecognised layout or a non-HTML page becomes an error; a genuine
// "no results" page becomes an empty result list (which the caller maps to
// `NoMatch`). It never invents results.

fn anchor_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<a\b([^>]*)>(.*?)</a>").expect("anchor regex"))
}

fn td_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<td\b([^>]*)>(.*?)</td>").expect("td regex"))
}

fn div_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<div\b([^>]*)>(.*?)</div>").expect("div regex"))
}

fn span_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<span\b([^>]*)>(.*?)</span>").expect("span regex"))
}

fn class_attr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is)(?:^|\s)class\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#)
            .expect("class attribute regex")
    })
}

fn href_attr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is)(?:^|\s)href\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#)
            .expect("href attribute regex")
    })
}

fn tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<[^>]*>").expect("tag regex"))
}

fn entity_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"&(#x?[0-9A-Fa-f]+|[A-Za-z]+);").expect("html entity regex"))
}

fn has_class(attrs: &str, class_name: &str) -> bool {
    class_attr_re().captures_iter(attrs).any(|captures| {
        let value = captures
            .get(1)
            .or_else(|| captures.get(2))
            .or_else(|| captures.get(3))
            .map(|matched| matched.as_str())
            .unwrap_or("");
        value.split_whitespace().any(|token| token == class_name)
    })
}

fn extract_href(attrs: &str) -> Option<&str> {
    let captures = href_attr_re().captures(attrs)?;
    captures
        .get(1)
        .or_else(|| captures.get(2))
        .or_else(|| captures.get(3))
        .map(|matched| matched.as_str())
}

fn strip_html_tags(html: &str) -> String {
    tag_re().replace_all(html, " ").into_owned()
}

fn decode_html_entities(input: &str) -> String {
    entity_re()
        .replace_all(input, |captures: &regex::Captures<'_>| {
            let whole = captures.get(0).map(|m| m.as_str()).unwrap_or("");
            let entity = captures.get(1).map(|m| m.as_str()).unwrap_or("");
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            match decoded {
                Some(ch) => ch.to_string(),
                None => whole.to_string(),
            }
        })
        .into_owned()
}

fn parse_duckduckgo_html(html: &str) -> Result<Vec<RawSearchResult>, SearchFailure> {
    let mut anchors: Vec<(usize, usize, String, String)> = Vec::new();
    for captures in anchor_re().captures_iter(html) {
        let Some(whole) = captures.get(0) else {
            continue;
        };
        let attrs = captures.get(1).map(|m| m.as_str()).unwrap_or("");
        if !has_class(attrs, "result__a") {
            continue;
        }
        let Some(href) = extract_href(attrs) else {
            continue;
        };
        let inner = captures.get(2).map(|m| m.as_str()).unwrap_or("");
        anchors.push((
            whole.start(),
            whole.end(),
            href.to_string(),
            inner.to_string(),
        ));
        if anchors.len() >= MAX_RAW_RESULTS {
            break;
        }
    }

    if anchors.is_empty() {
        return classify_duckduckgo_empty_page(html);
    }

    let mut raw = Vec::new();
    for (index, (_start, end, href, inner)) in anchors.iter().enumerate() {
        let segment_end = anchors
            .get(index + 1)
            .map(|(next_start, _, _, _)| *next_start)
            .unwrap_or(html.len());
        let segment = html.get(*end..segment_end).unwrap_or("");
        let title = decode_html_entities(&strip_html_tags(inner));
        let summary = extract_snippet_html(segment)
            .map(|snippet| decode_html_entities(&strip_html_tags(&snippet)))
            .unwrap_or_default();
        if let Some(url) = decode_duckduckgo_href(href) {
            raw.push(RawSearchResult {
                title,
                url,
                summary,
                site_name: None,
                date: None,
                score: None,
            });
        }
    }
    Ok(raw)
}

/// Handle a DuckDuckGo page that contains no `result__a` anchors.
fn classify_duckduckgo_empty_page(html: &str) -> Result<Vec<RawSearchResult>, SearchFailure> {
    let trimmed = html.trim();
    if trimmed.is_empty() {
        return Err(SearchFailure::error("DuckDuckGo 返回了空响应"));
    }
    let lower = trimmed.to_lowercase();
    // Challenge wording is deliberately specific: generic words such as
    // "captcha" or "anomaly" can legitimately appear in a no-results page that
    // echoes the user's query.
    let challenge_markers = [
        "bots use duckduckgo",
        "challenge to confirm",
        "if this error persists",
        "unusual traffic",
        "anomaly detected",
    ];
    if challenge_markers
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return Err(SearchFailure::error(
            "DuckDuckGo 返回了反爬挑战页，无法解析搜索结果",
        ));
    }
    if lower.contains("no results") {
        return Ok(Vec::new());
    }
    if lower.contains("<html") || lower.contains("<!doctype") {
        return Err(SearchFailure::error(
            "DuckDuckGo 返回了无法解析的页面（可能被反爬拦截或页面结构已变更）",
        ));
    }
    Err(SearchFailure::error("DuckDuckGo 返回了无法识别的内容"))
}

fn extract_snippet_html(segment: &str) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for (regex, class_name) in [
        (anchor_re(), "result__snippet"),
        (td_re(), "result-snippet"),
        (div_re(), "result__snippet"),
        (span_re(), "result__snippet"),
    ] {
        for captures in regex.captures_iter(segment) {
            let Some(whole) = captures.get(0) else {
                continue;
            };
            let attrs = captures.get(1).map(|m| m.as_str()).unwrap_or("");
            if !has_class(attrs, class_name) {
                continue;
            }
            let Some(inner) = captures.get(2) else {
                continue;
            };
            if best
                .as_ref()
                .is_none_or(|(best_start, _)| whole.start() < *best_start)
            {
                best = Some((whole.start(), inner.as_str().to_string()));
            }
        }
    }
    best.map(|(_, snippet)| snippet)
}

/// Decode a DuckDuckGo result `href` into the target URL.
///
/// Handles direct absolute links, protocol-relative links and DuckDuckGo's
/// `/l/?uddg=<encoded target>` redirect wrapper. Non-HTTP(S) targets are
/// rejected.
fn decode_duckduckgo_href(raw_href: &str) -> Option<String> {
    let decoded = decode_html_entities(raw_href);
    let href = decoded.trim();
    if href.is_empty() {
        return None;
    }
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
    {
        return None;
    }

    let absolute = if let Some(rest) = href.strip_prefix("//") {
        format!("https://{rest}")
    } else if href.starts_with('/') {
        format!("https://duckduckgo.com{href}")
    } else {
        href.to_string()
    };
    let parsed = Url::parse(&absolute).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return None;
    }

    let is_duckduckgo_host = parsed.host_str().is_some_and(|host| {
        let host = host.to_ascii_lowercase();
        host == "duckduckgo.com" || host.ends_with(".duckduckgo.com")
    });
    if is_duckduckgo_host && (parsed.path() == "/l" || parsed.path().starts_with("/l/")) {
        for (key, value) in parsed.query_pairs() {
            if key == "uddg" {
                let target = value.trim().to_string();
                if target.is_empty() {
                    return None;
                }
                let target_absolute = if let Some(rest) = target.strip_prefix("//") {
                    format!("https://{rest}")
                } else {
                    target
                };
                let target_url = Url::parse(&target_absolute).ok()?;
                if matches!(target_url.scheme(), "http" | "https")
                    && target_url.host_str().is_some()
                {
                    return Some(target_absolute);
                }
                return None;
            }
        }
        return None;
    }

    Some(absolute)
}

#[cfg(test)]
mod tests;
