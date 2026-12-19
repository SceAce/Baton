//! Offline tests for the search module.
//!
//! Every network test talks to a local axum mock bound to `127.0.0.1:0`; no
//! public network access is performed.

use super::*;
use crate::config::{SearchConfig, SearchProvider};
use crate::types::{ModuleStatus, SearchOutcome, SearchRequest, SharePolicy};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Router;
use serde_json::Value;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

// ---------------------------------------------------------------------------
// Local mock HTTP server
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MockResponse {
    status: u16,
    content_type: &'static str,
    body: String,
    delay: Duration,
}

impl MockResponse {
    fn json(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: body.into(),
            delay: Duration::ZERO,
        }
    }

    fn html(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            content_type: "text/html; charset=utf-8",
            body: body.into(),
            delay: Duration::ZERO,
        }
    }

    fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

struct MockState {
    response: MockResponse,
    captured: Mutex<Vec<CapturedRequest>>,
}

#[derive(Clone, Debug)]
struct CapturedRequest {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    body: String,
}

impl CapturedRequest {
    fn query_pairs(&self) -> Vec<(String, String)> {
        url::form_urlencoded::parse(self.query.as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect()
    }

    fn query_param(&self, name: &str) -> Option<String> {
        self.query_pairs()
            .into_iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    fn body_json(&self) -> Value {
        serde_json::from_str(&self.body).expect("captured request body should be JSON")
    }
}

async fn mock_handler(State(state): State<Arc<MockState>>, request: Request) -> Response {
    let method = request.method().as_str().to_string();
    let path = request.uri().path().to_string();
    let query = request.uri().query().unwrap_or("").to_string();
    let mut headers = HashMap::new();
    for (name, value) in request.headers() {
        headers.insert(
            name.as_str().to_ascii_lowercase(),
            value.to_str().unwrap_or("").to_string(),
        );
    }
    let body = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let body = String::from_utf8_lossy(&body).into_owned();
    state
        .captured
        .lock()
        .expect("capture lock")
        .push(CapturedRequest {
            method,
            path,
            query,
            headers,
            body,
        });
    if !state.response.delay.is_zero() {
        tokio::time::sleep(state.response.delay).await;
    }
    Response::builder()
        .status(
            StatusCode::from_u16(state.response.status)
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        )
        .header("content-type", state.response.content_type)
        .body(Body::from(state.response.body.clone()))
        .expect("mock response")
}

struct MockServer {
    addr: SocketAddr,
    state: Arc<MockState>,
    handle: JoinHandle<()>,
}

impl MockServer {
    async fn start(response: MockResponse) -> Self {
        let state = Arc::new(MockState {
            response,
            captured: Mutex::new(Vec::new()),
        });
        let app = Router::new()
            .fallback(mock_handler)
            .with_state(Arc::clone(&state));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock server");
        let addr = listener.local_addr().expect("mock server address");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            addr,
            state,
            handle,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<CapturedRequest> {
        self.state.captured.lock().expect("capture lock").clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

// ---------------------------------------------------------------------------
// Shared fixtures
// ---------------------------------------------------------------------------

const PRIVATE_MARKER: &str = "PRIVATE_MARKER_9F3A";
const PLACEHOLDER_KEY: &str = "sk-test-1234567890abcdef";
const PLACEHOLDER_FLAG: &str = "flag{demo_candidate}";
const SANITIZED_QUERY: &str =
    "analyze [REDACTED_PRIVATE] binary [REDACTED_SECRET] [REDACTED_CANDIDATE] writeup";

fn share_policy() -> SharePolicy {
    SharePolicy::new(vec![PRIVATE_MARKER.to_string()])
}

fn dirty_query() -> String {
    format!("  analyze  {PRIVATE_MARKER}  binary {PLACEHOLDER_KEY} {PLACEHOLDER_FLAG} writeup\n")
}

fn search_request() -> SearchRequest {
    SearchRequest {
        query: dirty_query(),
        share: share_policy(),
    }
}

fn searxng_config(base_url: Option<String>, max_results: usize, timeout_secs: u64) -> SearchConfig {
    SearchConfig {
        provider: Some(SearchProvider::Searxng),
        base_url,
        api_key: None,
        timeout_secs,
        max_results,
    }
}

fn tavily_config(base_url: String, api_key: Option<&str>, max_results: usize) -> SearchConfig {
    SearchConfig {
        provider: Some(SearchProvider::Tavily),
        base_url: Some(base_url),
        api_key: api_key.map(str::to_string),
        timeout_secs: 5,
        max_results,
    }
}

fn brave_config(base_url: String, api_key: Option<&str>, max_results: usize) -> SearchConfig {
    SearchConfig {
        provider: Some(SearchProvider::Brave),
        base_url: Some(base_url),
        api_key: api_key.map(str::to_string),
        timeout_secs: 5,
        max_results,
    }
}

fn duckduckgo_config(base_url: String) -> SearchConfig {
    SearchConfig {
        provider: Some(SearchProvider::DuckDuckGo),
        base_url: Some(base_url),
        api_key: None,
        timeout_secs: 5,
        max_results: 5,
    }
}

fn assert_error(outcome: &SearchOutcome) {
    assert_eq!(outcome.status, ModuleStatus::Error, "outcome: {outcome:?}");
    assert!(outcome.results.is_empty());
    assert!(outcome.error.is_some());
}

/// Assert that no request contains raw private/placeholder material.
///
/// The configured mock API keys are intentionally absent from these checks:
/// they are expected in the `Authorization` / subscription headers and in the
/// Tavily JSON body, but never the user's placeholder secrets.
fn assert_no_raw_user_secrets(requests: &[CapturedRequest]) {
    for request in requests {
        let blob = format!(
            "{} {} {} {:?} {}",
            request.method, request.path, request.query, request.headers, request.body
        );
        for secret in [
            PRIVATE_MARKER,
            PLACEHOLDER_KEY,
            PLACEHOLDER_FLAG,
            "demo_candidate",
            "1234567890abcdef",
        ] {
            assert!(!blob.contains(secret), "request leaked {secret:?}: {blob}");
        }
    }
}

fn searxng_ok_body() -> String {
    serde_json::json!({
        "query": "analyze",
        "results": [
            {
                "title": "  Example   Article  ",
                "url": "https://Example.COM/article/?utm_source=news&id=42#section",
                "content": "First summary about alpha."
            },
            {
                "title": "Example Article mirror",
                "url": "https://example.com/article?id=42&utm_medium=social",
                "content": "Second summary about beta."
            },
            {
                "title": "Example Article again",
                "url": "https://example.com/article/?id=42&fbclid=xyz",
                "content": "First summary about alpha."
            },
            {
                "title": "Other result",
                "url": "https://other.example/page",
                "content": "Other summary."
            },
            {
                "title": "Script link",
                "url": "javascript:alert(1)",
                "content": "must be dropped"
            },
            {
                "title": "Data link",
                "url": "data:text/html,<script>alert(1)</script>",
                "content": "must be dropped"
            }
        ]
    })
    .to_string()
}

// ---------------------------------------------------------------------------
// SearXNG
// ---------------------------------------------------------------------------

#[tokio::test]
async fn searxng_parses_sanitizes_and_merges_duplicate_urls() {
    let mock = MockServer::start(MockResponse::json(200, searxng_ok_body())).await;
    let config = searxng_config(Some(format!("{}/", mock.base_url())), 6, 5);
    let service = SearchService::new(&config);
    assert!(service.is_configured());
    assert_eq!(service.provider_name(), "searxng");

    let outcome = service.search(&search_request()).await;
    assert_eq!(outcome.status, ModuleStatus::Ok, "outcome: {outcome:?}");
    assert_eq!(outcome.provider, "searxng");
    assert!(outcome.error.is_none());
    assert_eq!(outcome.results.len(), 2);

    let first = &outcome.results[0];
    assert_eq!(first.title, "Example Article");
    assert_eq!(
        first.url,
        "https://Example.COM/article/?utm_source=news&id=42#section"
    );
    assert_eq!(
        first.sources.len(),
        3,
        "all distinct original links must be kept: {:?}",
        first.sources
    );
    assert_eq!(first.sources[0].url, first.url);
    assert_eq!(first.sources[0].title, "Example Article");
    assert_eq!(
        first.sources[1].url,
        "https://example.com/article?id=42&utm_medium=social"
    );
    assert_eq!(first.sources[1].title, "Example Article mirror");
    assert_eq!(
        first.sources[2].url,
        "https://example.com/article/?id=42&fbclid=xyz"
    );
    assert_eq!(first.sources[2].title, "Example Article again");

    // Summaries are merged, deduplicated and newline-separated.
    assert!(first.summary.contains("First summary about alpha."));
    assert!(first.summary.contains("Second summary about beta."));
    assert_eq!(
        first.summary.matches("First summary about alpha.").count(),
        1
    );
    assert_eq!(first.summary.lines().count(), 2);

    let second = &outcome.results[1];
    assert_eq!(second.title, "Other result");
    assert_eq!(second.url, "https://other.example/page");
    assert_eq!(second.summary, "Other summary.");
    assert_eq!(second.sources.len(), 1);
    assert_eq!(second.sources[0].url, "https://other.example/page");

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/search");
    assert_eq!(request.query_param("format").as_deref(), Some("json"));
    assert_eq!(request.query_param("q").as_deref(), Some(SANITIZED_QUERY));
    assert!(request.body.is_empty());
    let user_agent = request.header("user-agent").expect("user-agent header");
    assert!(user_agent.contains("Baton"), "user-agent: {user_agent}");
    assert_no_raw_user_secrets(&requests);
    // The raw query never appears in the request either.
    assert!(!request.query.contains("PRIVATE_MARKER"));
    assert!(!request.query.contains("sk-test-"));
    assert!(!request.query.contains("flag{"));
}

#[tokio::test]
async fn searxng_truncates_to_max_results_after_merging() {
    let body = serde_json::json!({
        "results": [
            {"title": "A first", "url": "https://example.com/a?utm_source=one", "content": "first copy"},
            {"title": "A second", "url": "https://example.com/a/", "content": "second copy"},
            {"title": "B", "url": "https://example.com/b", "content": "b"},
            {"title": "C", "url": "https://example.com/c", "content": "c"}
        ]
    })
    .to_string();
    let mock = MockServer::start(MockResponse::json(200, body)).await;
    // Base already ends with `/search`: it must not become `/search/search`.
    let config = searxng_config(Some(format!("{}/search", mock.base_url())), 2, 5);
    let service = SearchService::new(&config);

    let outcome = service.search(&search_request()).await;
    assert_eq!(outcome.status, ModuleStatus::Ok, "outcome: {outcome:?}");
    assert_eq!(
        outcome.results.len(),
        2,
        "merged results are truncated to max_results"
    );
    assert_eq!(outcome.results[0].title, "A first");
    assert_eq!(outcome.results[0].sources.len(), 2);
    assert_eq!(outcome.results[1].title, "B");

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/search");
}

#[tokio::test]
async fn searxng_empty_results_is_nomatch() {
    let mock = MockServer::start(MockResponse::json(200, r#"{"results":[]}"#)).await;
    let service = SearchService::new(&searxng_config(Some(mock.base_url()), 5, 5));

    let outcome = service.search(&search_request()).await;
    assert_eq!(
        outcome.status,
        ModuleStatus::NoMatch,
        "outcome: {outcome:?}"
    );
    assert!(outcome.results.is_empty());
    assert!(outcome.error.is_none());
    assert_eq!(outcome.provider, "searxng");
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn searxng_supports_snippet_fallback_and_missing_title() {
    let body = serde_json::json!({
        "results": [
            {"url": "https://example.com/no-title", "snippet": "Snippet only"},
            {"title": "Has title", "url": "https://example.com/titled", "content": null, "snippet": "Snippet fallback"},
            {"title": "No url", "content": "dropped"}
        ]
    })
    .to_string();
    let mock = MockServer::start(MockResponse::json(200, body)).await;
    let service = SearchService::new(&searxng_config(Some(mock.base_url()), 5, 5));

    let outcome = service.search(&search_request()).await;
    assert_eq!(outcome.status, ModuleStatus::Ok, "outcome: {outcome:?}");
    assert_eq!(outcome.results.len(), 2);
    assert_eq!(outcome.results[0].title, "https://example.com/no-title");
    assert_eq!(outcome.results[0].url, "https://example.com/no-title");
    assert_eq!(outcome.results[0].summary, "Snippet only");
    assert_eq!(outcome.results[1].title, "Has title");
    assert_eq!(outcome.results[1].summary, "Snippet fallback");
}

#[tokio::test]
async fn searxng_timeout_maps_to_timeout_and_is_measured() {
    let mock = MockServer::start(
        MockResponse::json(200, searxng_ok_body()).delayed(Duration::from_millis(1500)),
    )
    .await;
    let config = searxng_config(Some(mock.base_url()), 5, 1);
    let service = SearchService::new(&config);

    let outcome = service.search(&search_request()).await;
    assert_eq!(
        outcome.status,
        ModuleStatus::Timeout,
        "outcome: {outcome:?}"
    );
    assert!(outcome.results.is_empty());
    let error = outcome.error.expect("timeout error message");
    assert!(error.contains("超时"), "error: {error}");
    assert!(
        outcome.duration_ms >= 800,
        "duration_ms: {}",
        outcome.duration_ms
    );
    assert_no_raw_user_secrets(&mock.requests());
}

#[tokio::test]
async fn http_error_is_error_without_leaking_body_or_secrets() {
    let error_body = serde_json::json!({
        "error": "upstream failed",
        "secret": "sk-test-should-not-leak",
        "marker": PRIVATE_MARKER,
        "flag": PLACEHOLDER_FLAG
    })
    .to_string();
    let mock = MockServer::start(MockResponse::json(500, error_body)).await;
    let service = SearchService::new(&searxng_config(Some(mock.base_url()), 5, 5));

    let outcome = service.search(&search_request()).await;
    assert_error(&outcome);
    assert_eq!(outcome.provider, "searxng");
    let error = outcome.error.expect("error message");
    assert!(error.contains("HTTP 500"), "error: {error}");
    for leaked in [
        "sk-test-should-not-leak",
        PRIVATE_MARKER,
        PLACEHOLDER_KEY,
        PLACEHOLDER_FLAG,
        "upstream failed",
    ] {
        assert!(!error.contains(leaked), "error leaked {leaked:?}: {error}");
    }
    assert_no_raw_user_secrets(&mock.requests());
}

#[tokio::test]
async fn invalid_json_and_malformed_payloads_are_errors() {
    // Truncated JSON that embeds a secret: the secret must not be echoed.
    let invalid = format!(r#"{{"secret":"{PLACEHOLDER_KEY}","results":["#);
    let mock = MockServer::start(MockResponse::json(200, invalid)).await;
    let service = SearchService::new(&searxng_config(Some(mock.base_url()), 5, 5));
    let outcome = service.search(&search_request()).await;
    assert_error(&outcome);
    let error = outcome.error.expect("error message");
    assert!(error.contains("JSON"), "error: {error}");
    assert!(!error.contains(PLACEHOLDER_KEY));
    assert!(!error.contains("1234567890abcdef"));

    // Valid JSON with a missing `results` array.
    let mock = MockServer::start(MockResponse::json(200, r#"{"foo": 1}"#)).await;
    let service = SearchService::new(&searxng_config(Some(mock.base_url()), 5, 5));
    let outcome = service.search(&search_request()).await;
    assert_error(&outcome);
    assert!(outcome.error.expect("error").contains("results"));

    // `results` present but of the wrong type.
    let mock = MockServer::start(MockResponse::json(200, r#"{"results": "nope"}"#)).await;
    let service = SearchService::new(&searxng_config(Some(mock.base_url()), 5, 5));
    let outcome = service.search(&search_request()).await;
    assert_error(&outcome);
    assert!(outcome.error.expect("error").contains("格式"));
}

#[tokio::test]
async fn connection_failure_is_error() {
    // Port 0 is never a listening port, so the connection is refused
    // deterministically without racing other tests for a freed ephemeral port.
    let service = SearchService::new(&searxng_config(
        Some("http://127.0.0.1:0".to_string()),
        5,
        2,
    ));
    let outcome = service.search(&search_request()).await;
    assert_error(&outcome);
    let error = outcome.error.expect("error message");
    assert!(
        error.contains("无法连接") || error.contains("请求失败"),
        "error: {error}"
    );
    assert!(!error.contains(PRIVATE_MARKER));
    assert!(!error.contains(PLACEHOLDER_KEY));
    assert!(!error.contains(PLACEHOLDER_FLAG));
}

// ---------------------------------------------------------------------------
// Unconfigured / query handling
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unconfigured_configs_never_make_requests() {
    let mock = MockServer::start(MockResponse::json(200, r#"{"results":[]}"#)).await;

    // No provider at all.
    let service = SearchService::new(&SearchConfig::default());
    assert!(!service.is_configured());
    assert_eq!(service.provider_name(), "unconfigured");
    let outcome = service.search(&search_request()).await;
    assert_eq!(outcome.status, ModuleStatus::Unconfigured);
    assert_eq!(outcome.provider, "unconfigured");
    assert!(outcome.results.is_empty());
    let error = outcome.error.expect("error");
    assert!(error.contains("搜索服务未配置"), "error: {error}");

    // SearXNG without a base URL.
    let config = searxng_config(None, 5, 5);
    let service = SearchService::new(&config);
    assert!(!service.is_configured());
    assert_eq!(service.provider_name(), "searxng");
    let outcome = service.search(&search_request()).await;
    assert_eq!(outcome.status, ModuleStatus::Unconfigured);
    assert_eq!(outcome.provider, "searxng");
    let error = outcome.error.expect("error");
    assert!(error.contains("搜索服务未配置"), "error: {error}");
    assert!(error.contains("base_url"), "error: {error}");

    // Tavily without an API key.
    let service = SearchService::new(&tavily_config(mock.base_url(), None, 5));
    assert!(!service.is_configured());
    assert_eq!(service.provider_name(), "tavily");
    let outcome = service.search(&search_request()).await;
    assert_eq!(outcome.status, ModuleStatus::Unconfigured);
    let error = outcome.error.expect("error");
    assert!(error.contains("搜索服务未配置"), "error: {error}");
    assert!(error.contains("API key"), "error: {error}");

    // Brave with a whitespace-only API key.
    let service = SearchService::new(&brave_config(mock.base_url(), Some("   "), 5));
    assert!(!service.is_configured());
    let outcome = service.search(&search_request()).await;
    assert_eq!(outcome.status, ModuleStatus::Unconfigured);
    assert_eq!(outcome.provider, "brave");
    assert!(outcome.error.expect("error").contains("搜索服务未配置"));

    // SearXNG with a whitespace-only base URL.
    let service = SearchService::new(&searxng_config(Some("   ".to_string()), 5, 5));
    assert!(!service.is_configured());
    let outcome = service.search(&search_request()).await;
    assert_eq!(outcome.status, ModuleStatus::Unconfigured);

    assert!(
        mock.requests().is_empty(),
        "unconfigured calls must not touch the network"
    );
}

#[tokio::test]
async fn fully_redacted_or_empty_queries_are_rejected_without_http() {
    let mock = MockServer::start(MockResponse::json(200, r#"{"results":[]}"#)).await;
    let service = SearchService::new(&searxng_config(Some(mock.base_url()), 5, 5));
    let policy = share_policy();

    let rejected_queries = [
        String::new(),
        "   \n\t  ".to_string(),
        PRIVATE_MARKER.to_string(),
        PLACEHOLDER_KEY.to_string(),
        PLACEHOLDER_FLAG.to_string(),
        "token=supersecretvalue".to_string(),
        format!("{PRIVATE_MARKER} {PLACEHOLDER_KEY}"),
    ];
    for query in rejected_queries {
        let outcome = service
            .search(&SearchRequest {
                query,
                share: policy.clone(),
            })
            .await;
        assert_error(&outcome);
        assert_eq!(
            outcome.error.as_deref(),
            Some("查询为空或已被安全策略完全脱敏")
        );
    }
    assert!(
        mock.requests().is_empty(),
        "empty/fully redacted queries must not reach the network"
    );

    // A query that still has usable words is sent, sanitized.
    let outcome = service
        .search(&SearchRequest {
            query: format!("{PRIVATE_MARKER} writeup"),
            share: policy,
        })
        .await;
    assert_eq!(outcome.status, ModuleStatus::NoMatch);
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].query_param("q").as_deref(),
        Some("[REDACTED_PRIVATE] writeup")
    );
    assert_no_raw_user_secrets(&requests);
}

// ---------------------------------------------------------------------------
// Tavily
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tavily_posts_sanitized_query_with_key_and_merges_results() {
    let body = serde_json::json!({
        "query": "analyze",
        "results": [
            {
                "title": "Tavily One",
                "url": "https://tavily.example/a?utm_source=t",
                "content": "Tavily summary one."
            },
            {
                "title": "Tavily One Mirror",
                "url": "https://tavily.example/a/",
                "content": "Tavily summary two."
            },
            {
                "title": "Tavily Two",
                "url": "https://tavily.example/b",
                "content": "Second."
            }
        ]
    })
    .to_string();
    let mock = MockServer::start(MockResponse::json(200, body)).await;
    let config = tavily_config(mock.base_url(), Some("tvly-test-key-0001"), 5);
    let service = SearchService::new(&config);
    assert!(service.is_configured());
    assert_eq!(service.provider_name(), "tavily");

    let outcome = service.search(&search_request()).await;
    assert_eq!(outcome.status, ModuleStatus::Ok, "outcome: {outcome:?}");
    assert_eq!(outcome.provider, "tavily");
    assert!(outcome.error.is_none());
    assert_eq!(outcome.results.len(), 2);
    assert_eq!(outcome.results[0].title, "Tavily One");
    assert_eq!(outcome.results[0].sources.len(), 2);
    assert!(outcome.results[0].summary.contains("Tavily summary one."));
    assert!(outcome.results[0].summary.contains("Tavily summary two."));
    assert_eq!(outcome.results[1].title, "Tavily Two");

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/search");
    assert_eq!(
        request.header("authorization"),
        Some("Bearer tvly-test-key-0001")
    );
    assert!(request
        .header("content-type")
        .is_some_and(|value| value.starts_with("application/json")));
    assert!(request
        .header("user-agent")
        .is_some_and(|value| value.contains("Baton")));

    let payload = request.body_json();
    assert_eq!(payload["api_key"], "tvly-test-key-0001");
    assert_eq!(payload["query"], SANITIZED_QUERY);
    assert_eq!(payload["max_results"], 5);
    assert_eq!(payload["search_depth"], "basic");

    assert_no_raw_user_secrets(&requests);
    assert!(!request.body.contains("PRIVATE_MARKER"));
    assert!(!request.body.contains("sk-test-"));
    assert!(!request.body.contains("flag{"));
}

#[tokio::test]
async fn tavily_http_error_does_not_leak_api_key() {
    let key = "tvly-super-secret-key-0001";
    let error_body = serde_json::json!({
        "error": format!("invalid api key {key}"),
        "detail": format!("query: {SANITIZED_QUERY}")
    })
    .to_string();
    let mock = MockServer::start(MockResponse::json(401, error_body)).await;
    let service = SearchService::new(&tavily_config(mock.base_url(), Some(key), 5));

    let outcome = service.search(&search_request()).await;
    assert_error(&outcome);
    let error = outcome.error.expect("error message");
    assert!(error.contains("HTTP 401"), "error: {error}");
    assert!(!error.contains(key), "api key leaked into error: {error}");
    assert!(!error.contains("invalid api key"));
    assert!(!error.contains(PRIVATE_MARKER));
}

// ---------------------------------------------------------------------------
// Brave
// ---------------------------------------------------------------------------

#[tokio::test]
async fn brave_uses_subscription_header_and_parses_web_results() {
    let body = serde_json::json!({
        "type": "search",
        "web": {
            "results": [
                {
                    "title": "Brave One",
                    "url": "https://brave.example/x?utm_campaign=c",
                    "description": "Brave description."
                },
                {
                    "title": "Brave Two",
                    "url": "https://brave.example/y",
                    "description": "Another description."
                }
            ]
        }
    })
    .to_string();
    let mock = MockServer::start(MockResponse::json(200, body)).await;
    // Base already ends with `/res/v1`: must not duplicate the path.
    let config = brave_config(
        format!("{}/res/v1", mock.base_url()),
        Some("brave-test-key-123"),
        3,
    );
    let service = SearchService::new(&config);
    assert!(service.is_configured());
    assert_eq!(service.provider_name(), "brave");

    let outcome = service.search(&search_request()).await;
    assert_eq!(outcome.status, ModuleStatus::Ok, "outcome: {outcome:?}");
    assert_eq!(outcome.provider, "brave");
    assert_eq!(outcome.results.len(), 2);
    assert_eq!(outcome.results[0].title, "Brave One");
    assert_eq!(outcome.results[0].summary, "Brave description.");
    assert_eq!(outcome.results[1].title, "Brave Two");

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/res/v1/web/search");
    assert_eq!(
        request.header("x-subscription-token"),
        Some("brave-test-key-123")
    );
    assert_eq!(request.query_param("q").as_deref(), Some(SANITIZED_QUERY));
    assert_eq!(request.query_param("count").as_deref(), Some("3"));
    assert!(request
        .header("user-agent")
        .is_some_and(|value| value.contains("Baton")));
    assert_no_raw_user_secrets(&requests);
}

#[tokio::test]
async fn brave_http_error_does_not_leak_subscription_token() {
    let key = "brave-secret-subscription-token";
    let mock = MockServer::start(MockResponse::json(
        403,
        format!(r#"{{"error":"forbidden for {key}"}}"#),
    ))
    .await;
    let service = SearchService::new(&brave_config(mock.base_url(), Some(key), 5));

    let outcome = service.search(&search_request()).await;
    assert_error(&outcome);
    let error = outcome.error.expect("error message");
    assert!(error.contains("HTTP 403"), "error: {error}");
    assert!(!error.contains(key), "api key leaked into error: {error}");
}

#[tokio::test]
async fn brave_missing_web_object_is_error() {
    let mock = MockServer::start(MockResponse::json(200, r#"{"type":"search"}"#)).await;
    let service = SearchService::new(&brave_config(mock.base_url(), Some("brave-key"), 5));

    let outcome = service.search(&search_request()).await;
    assert_error(&outcome);
    assert!(outcome.error.expect("error").contains("web"));
}

// ---------------------------------------------------------------------------
// DuckDuckGo
// ---------------------------------------------------------------------------

fn duckduckgo_fixture_html() -> String {
    r#"<!DOCTYPE html>
<html><body>
<div class="results">
  <div class="result results_links result--ad">
    <h2 class="result__title">
      <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.org%2Fguide%3Futm_source%3Dddg%26id%3D7&amp;rut=abc">DDG <b>Guide</b> &amp; Tips</a>
    </h2>
    <a class="result__snippet" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.org%2Fguide">First   snippet &amp; details.</a>
  </div>
  <div class="result results_links">
    <h2 class="result__title">
      <a rel="nofollow" class="result__a" href="https://direct.example/path?x=1&amp;y=2">Direct Result</a>
    </h2>
    <td class='result-snippet'>Snippet for direct.</td>
  </div>
</div>
</body></html>"#
        .to_string()
}

#[tokio::test]
async fn duckduckgo_html_results_are_parsed_and_redirects_unwrapped() {
    let mock = MockServer::start(MockResponse::html(duckduckgo_fixture_html())).await;
    // Base already ends with `/html`: it must be normalized to `/html/`.
    let config = duckduckgo_config(format!("{}/html", mock.base_url()));
    let service = SearchService::new(&config);
    assert!(service.is_configured());
    assert_eq!(service.provider_name(), "duckduckgo");

    let outcome = service.search(&search_request()).await;
    assert_eq!(outcome.status, ModuleStatus::Ok, "outcome: {outcome:?}");
    assert_eq!(outcome.provider, "duckduckgo");
    assert_eq!(outcome.results.len(), 2);

    let first = &outcome.results[0];
    assert_eq!(first.title, "DDG Guide & Tips");
    assert_eq!(first.url, "https://example.org/guide?utm_source=ddg&id=7");
    assert_eq!(first.summary, "First snippet & details.");
    assert_eq!(first.sources.len(), 1);

    let second = &outcome.results[1];
    assert_eq!(second.title, "Direct Result");
    assert_eq!(second.url, "https://direct.example/path?x=1&y=2");
    assert_eq!(second.summary, "Snippet for direct.");

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/html/");
    assert_eq!(request.query_param("q").as_deref(), Some(SANITIZED_QUERY));
    assert!(request
        .header("user-agent")
        .is_some_and(|value| value.contains("Baton")));
    assert_no_raw_user_secrets(&requests);
}

#[tokio::test]
async fn duckduckgo_challenge_empty_and_unrecognized_pages_never_fabricate_results() {
    let challenge = r#"<!DOCTYPE html><html><head><title>DuckDuckGo</title></head><body>
<div class="anomaly-modal__title">Unfortunately, bots use DuckDuckGo too.</div>
<p>Please complete the following challenge to confirm this search was made by a human.</p>
<p>If this error persists, please let us know.</p>
</body></html>"#;
    let empty =
        r#"<!DOCTYPE html><html><body><div class="no-results">No results.</div></body></html>"#;
    let unrecognized =
        r#"<!DOCTYPE html><html><body><div class="something-else">Maintenance</div></body></html>"#;
    let plain = "service temporarily unavailable";

    // Challenge page -> Error, never an empty "NoMatch" or fake results.
    let mock = MockServer::start(MockResponse::html(challenge)).await;
    let service = SearchService::new(&duckduckgo_config(mock.base_url()));
    let outcome = service.search(&search_request()).await;
    assert_error(&outcome);
    let error = outcome.error.expect("error");
    assert!(
        error.contains("挑战") || error.contains("无法"),
        "error: {error}"
    );

    // Genuine "no results" page -> NoMatch.
    let mock = MockServer::start(MockResponse::html(empty)).await;
    let service = SearchService::new(&duckduckgo_config(mock.base_url()));
    let outcome = service.search(&search_request()).await;
    assert_eq!(
        outcome.status,
        ModuleStatus::NoMatch,
        "outcome: {outcome:?}"
    );
    assert!(outcome.results.is_empty());
    assert!(outcome.error.is_none());

    // Unrecognized HTML layout -> Error.
    let mock = MockServer::start(MockResponse::html(unrecognized)).await;
    let service = SearchService::new(&duckduckgo_config(mock.base_url()));
    let outcome = service.search(&search_request()).await;
    assert_error(&outcome);
    assert!(outcome.error.expect("error").contains("无法解析"));

    // Non-HTML body -> Error.
    let mock = MockServer::start(MockResponse::html(plain)).await;
    let service = SearchService::new(&duckduckgo_config(mock.base_url()));
    let outcome = service.search(&search_request()).await;
    assert_error(&outcome);
    assert!(outcome.error.expect("error").contains("无法识别"));
}

#[tokio::test]
async fn duckduckgo_bad_result_links_are_dropped() {
    // Only javascript:/data: links: nothing usable is returned, and nothing is
    // fabricated -> NoMatch after URL validation.
    let html = r#"<html><body>
      <a class="result__a" href="javascript:alert(1)">Bad JS</a>
      <a class="result__a" href="data:text/html,<b>x</b>">Bad data</a>
    </body></html>"#;
    let mock = MockServer::start(MockResponse::html(html)).await;
    let service = SearchService::new(&duckduckgo_config(mock.base_url()));

    let outcome = service.search(&search_request()).await;
    assert_eq!(
        outcome.status,
        ModuleStatus::NoMatch,
        "outcome: {outcome:?}"
    );
    assert!(outcome.results.is_empty());
    assert!(outcome.error.is_none());
}

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

#[test]
fn canonical_url_key_normalizes_tracking_fragment_slash_and_host() {
    let (original, canonical) =
        normalize_result_url("https://Example.COM/a/?utm_source=x&id=3#frag").expect("valid url");
    assert_eq!(original, "https://Example.COM/a/?utm_source=x&id=3#frag");
    assert_eq!(canonical, "https://example.com/a?id=3");

    let (_, same) = normalize_result_url("https://example.com/a?id=3").expect("valid url");
    assert_eq!(canonical, same);

    let (_, cleaned) = normalize_result_url(
        "https://example.com/a/?fbclid=1&gclid=2&utm_medium=m&utm_campaign=c&ref=keep",
    )
    .expect("valid url");
    assert_eq!(cleaned, "https://example.com/a?ref=keep");

    let (_, root) = normalize_result_url("http://example.com").expect("valid url");
    assert_eq!(root, "http://example.com/");
    let (_, root_slash) = normalize_result_url("http://example.com/").expect("valid url");
    assert_eq!(root, root_slash);

    let (_, default_port) = normalize_result_url("https://example.com:443/x/").expect("valid url");
    assert_eq!(default_port, "https://example.com/x");

    let (_, query_order) =
        normalize_result_url("https://example.com/a?b=2&a=1").expect("valid url");
    assert_eq!(query_order, "https://example.com/a?b=2&a=1");

    let (_, uppercase) = normalize_result_url("HTTPS://EXAMPLE.com/Path").expect("valid url");
    assert_eq!(uppercase, "https://example.com/Path");
}

#[test]
fn non_http_and_malformed_urls_are_dropped() {
    for bad in [
        "",
        "   ",
        "not a url",
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "ftp://example.com/file",
        "//example.com/protocol-relative",
        "https://example.com/a b",
        "https://",
        "mailto:a@example.com",
    ] {
        assert!(
            normalize_result_url(bad).is_none(),
            "URL should be rejected: {bad:?}"
        );
    }
    let too_long = format!("https://example.com/{}", "a".repeat(4100));
    assert!(normalize_result_url(&too_long).is_none());
}

#[test]
fn external_text_is_normalized_and_capped() {
    assert_eq!(clean_external_text("  a\t\n b\u{0000} c  ", 100), "a b c");
    assert_eq!(clean_external_text("abc", 3), "abc");
    assert_eq!(clean_external_text("abcdef", 2), "a…");
    assert_eq!(truncate_hard("abcdef", 5), "abcd…");
    assert_eq!(truncate_hard("abc", 5), "abc");
    assert_eq!(truncate_hard("abc", 0), "");
    let long = "x".repeat(500);
    let cleaned = clean_external_text(&long, TITLE_MAX_CHARS);
    assert_eq!(cleaned.chars().count(), TITLE_MAX_CHARS);
}

#[test]
fn merge_results_keeps_sources_and_dedupes_summaries() {
    let raw = vec![
        RawSearchResult::new("One", "https://example.com/x?utm_source=a", "Short"),
        RawSearchResult::new("Two", "https://example.com/x/", "Short and longer"),
        RawSearchResult::new("", "https://example.com/x", ""),
        RawSearchResult::new("Bad", "javascript:alert(1)", "drop"),
    ];
    let merged = merge_results(raw, 10);
    assert_eq!(merged.len(), 1);
    let result = &merged[0];
    assert_eq!(result.title, "One");
    assert_eq!(result.url, "https://example.com/x?utm_source=a");
    assert_eq!(result.summary, "Short and longer");
    assert_eq!(result.sources.len(), 3);
    assert_eq!(result.sources[0].url, "https://example.com/x?utm_source=a");
    assert_eq!(result.sources[1].url, "https://example.com/x/");
    assert_eq!(result.sources[2].url, "https://example.com/x");
    assert_eq!(result.sources[2].title, "https://example.com/x");

    // max_results == 0 truncates everything after merging.
    let raw = vec![RawSearchResult::new("One", "https://example.com/x", "s")];
    assert!(merge_results(raw, 0).is_empty());
}

#[test]
fn provider_endpoint_normalization() {
    let cases: &[(&str, SearchProvider, &str)] = &[
        (
            "http://127.0.0.1:9999",
            SearchProvider::Searxng,
            "http://127.0.0.1:9999/search",
        ),
        (
            "http://127.0.0.1:9999/",
            SearchProvider::Searxng,
            "http://127.0.0.1:9999/search",
        ),
        (
            "http://127.0.0.1:9999/search",
            SearchProvider::Searxng,
            "http://127.0.0.1:9999/search",
        ),
        (
            "http://127.0.0.1:9999/search/",
            SearchProvider::Searxng,
            "http://127.0.0.1:9999/search",
        ),
        (
            "http://127.0.0.1:9999/searx",
            SearchProvider::Searxng,
            "http://127.0.0.1:9999/searx/search",
        ),
        (
            "http://127.0.0.1:9999",
            SearchProvider::Tavily,
            "http://127.0.0.1:9999/search",
        ),
        (
            "http://127.0.0.1:9999/v1/",
            SearchProvider::Tavily,
            "http://127.0.0.1:9999/v1/search",
        ),
        (
            "http://127.0.0.1:9999",
            SearchProvider::Brave,
            "http://127.0.0.1:9999/res/v1/web/search",
        ),
        (
            "http://127.0.0.1:9999/res/v1",
            SearchProvider::Brave,
            "http://127.0.0.1:9999/res/v1/web/search",
        ),
        (
            "http://127.0.0.1:9999/res/v1/web/search",
            SearchProvider::Brave,
            "http://127.0.0.1:9999/res/v1/web/search",
        ),
        (
            "http://127.0.0.1:9999",
            SearchProvider::DuckDuckGo,
            "http://127.0.0.1:9999/html/",
        ),
        (
            "http://127.0.0.1:9999/html",
            SearchProvider::DuckDuckGo,
            "http://127.0.0.1:9999/html/",
        ),
        (
            "http://127.0.0.1:9999/html/",
            SearchProvider::DuckDuckGo,
            "http://127.0.0.1:9999/html/",
        ),
        (
            "https://api.tavily.com/",
            SearchProvider::Tavily,
            "https://api.tavily.com/search",
        ),
        (
            "https://api.search.brave.com",
            SearchProvider::Brave,
            "https://api.search.brave.com/res/v1/web/search",
        ),
        (
            "https://html.duckduckgo.com",
            SearchProvider::DuckDuckGo,
            "https://html.duckduckgo.com/html/",
        ),
    ];
    for (base, provider, expected) in cases {
        let endpoint = provider_endpoint(base, *provider).expect("valid endpoint");
        assert_eq!(&endpoint, expected, "base={base:?} provider={provider:?}");
    }

    for bad in [
        "",
        "   ",
        "not a url",
        "ftp://example.com",
        "javascript:alert(1)",
    ] {
        assert!(provider_endpoint(bad, SearchProvider::Searxng).is_err());
    }
}

#[test]
fn default_base_urls_match_provider_defaults() {
    let tavily = SearchService::new(&tavily_config(String::new(), Some("k"), 5));
    assert_eq!(
        tavily.effective_base_url().as_deref(),
        Some("https://api.tavily.com")
    );
    let brave = SearchService::new(&brave_config(String::new(), Some("k"), 5));
    assert_eq!(
        brave.effective_base_url().as_deref(),
        Some("https://api.search.brave.com")
    );
    let ddg = SearchService::new(&duckduckgo_config(String::new()));
    assert_eq!(
        ddg.effective_base_url().as_deref(),
        Some("https://html.duckduckgo.com")
    );
    let searx = SearchService::new(&searxng_config(None, 5, 5));
    assert_eq!(searx.effective_base_url(), None);
}

#[test]
fn unsafe_or_redacted_queries_are_recognized() {
    assert!(query_is_effectively_empty("[REDACTED_PRIVATE]"));
    assert!(query_is_effectively_empty("[REDACTED_SECRET]"));
    assert!(query_is_effectively_empty("[REDACTED_CANDIDATE]"));
    assert!(query_is_effectively_empty("token=[REDACTED_SECRET]"));
    assert!(query_is_effectively_empty("  ... ???  "));
    assert!(!query_is_effectively_empty("hello"));
    assert!(!query_is_effectively_empty("[REDACTED_PRIVATE] hello"));
    assert!(!query_is_effectively_empty("token=[REDACTED_SECRET] help"));
    assert!(!query_is_effectively_empty("C++ reverse engineering"));

    let policy = share_policy();
    assert_eq!(
        prepare_search_query(&policy, &dirty_query()),
        Ok(SANITIZED_QUERY.to_string())
    );
    assert!(prepare_search_query(&policy, PRIVATE_MARKER).is_err());
    assert!(prepare_search_query(&policy, PLACEHOLDER_FLAG).is_err());
    assert!(prepare_search_query(&policy, "   ").is_err());
}
