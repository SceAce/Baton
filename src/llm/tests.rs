//! Offline tests for the unified model router. Every network test uses a local
//! axum mock on 127.0.0.1:0; no public network access is performed.

use super::*;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Router;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;

#[derive(Clone)]
struct MockReply {
    status: u16,
    body: String,
    delay: Duration,
    location: Option<String>,
}

impl MockReply {
    fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            body: body.to_string(),
            delay: Duration::ZERO,
            location: None,
        }
    }

    fn text(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            delay: Duration::ZERO,
            location: None,
        }
    }

    fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    fn redirect(location: impl Into<String>) -> Self {
        Self {
            status: 302,
            body: String::new(),
            delay: Duration::ZERO,
            location: Some(location.into()),
        }
    }
}

#[derive(Clone, Debug)]
struct Captured {
    method: String,
    path: String,
    authorization: Option<String>,
    body: String,
}

impl Captured {
    fn json_body(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

#[derive(Clone)]
struct MockState {
    replies: Vec<MockReply>,
    captured: Arc<Mutex<Vec<Captured>>>,
}

async fn mock_handler(State(state): State<MockState>, request: axum::extract::Request) -> Response {
    let method = request.method().as_str().to_string();
    let path = request.uri().path().to_string();
    let headers: HeaderMap = request.headers().clone();
    let authorization = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let body = String::from_utf8_lossy(&body).into_owned();
    let request_index = {
        let mut captured = state.captured.lock().expect("captures lock");
        captured.push(Captured {
            method,
            path,
            authorization,
            body,
        });
        captured.len() - 1
    };
    let reply = state
        .replies
        .get(request_index)
        .or_else(|| state.replies.last())
        .expect("mock reply");
    if !reply.delay.is_zero() {
        tokio::time::sleep(reply.delay).await;
    }
    let mut builder = Response::builder()
        .status(StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
    if let Some(location) = &reply.location {
        builder = builder.header("location", location);
    }
    builder
        .header("content-type", "application/json")
        .body(Body::from(reply.body.clone()))
        .expect("mock response")
}

struct MockServer {
    base: String,
    captured: Arc<Mutex<Vec<Captured>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl MockServer {
    async fn start(reply: MockReply) -> Self {
        Self::start_sequence(vec![reply]).await
    }

    /// Serve replies in order; requests past the end reuse the last reply.
    async fn start_sequence(replies: Vec<MockReply>) -> Self {
        assert!(!replies.is_empty(), "mock sequence needs a reply");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let state = MockState {
            replies,
            captured: captured.clone(),
        };
        let app = Router::new().fallback(mock_handler).with_state(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base: format!("http://{addr}"),
            captured,
            handle,
        }
    }

    fn requests(&self) -> Vec<Captured> {
        self.captured.lock().expect("captures lock").clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn chat_ok(content: &str, prompt: u64, completion: u64) -> MockReply {
    MockReply::json(
        200,
        json!({
            "choices": [{"message": {"role": "assistant", "content": content}}],
            "usage": {"prompt_tokens": prompt, "completion_tokens": completion}
        }),
    )
}

fn truncated_reply(
    content: Value,
    completion_tokens: u64,
    reasoning_tokens: Option<u64>,
) -> MockReply {
    let mut usage = json!({
        "prompt_tokens": 100,
        "completion_tokens": completion_tokens,
    });
    if let Some(reasoning) = reasoning_tokens {
        usage["completion_tokens_details"] = json!({"reasoning_tokens": reasoning});
    }
    MockReply::json(
        200,
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": content,
                    "reasoning_content": "thinking..."
                },
                "finish_reason": "length"
            }],
            "usage": usage
        }),
    )
}

async fn raw_chat(
    mock: &MockServer,
    max_tokens: Option<u64>,
) -> Result<openai::ChatHttpSuccess, OpenAiError> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    openai::chat(
        &client,
        openai::ChatHttpInput {
            base_url: &mock.base,
            api_key: Some("sk-raw-chat-secret"),
            model: "deepseek-flash",
            system: "s",
            user: "u",
            temperature: 0.1,
            max_tokens,
            reasoning_effort: None,
            timeout_secs: 5,
            endpoint_style: EndpointStyle::OpenAiCompatible,
            user_agent: Some("Baton/0.1"),
        },
    )
    .await
}

const TEST_TARGET: &str = "目标";

fn provider(base_url: &str, api_key: Option<&str>, timeout_secs: u64) -> ProviderConfig {
    ProviderConfig {
        kind: ProviderKind::OpenAiCompatible,
        base_url: base_url.to_string(),
        api_key: api_key.map(str::to_string),
        api_key_env: None,
        timeout_secs,
    }
}

fn model(
    provider_name: &str,
    model_name: &str,
    temperature: f64,
    timeout_secs: u64,
    input_cost: f64,
    output_cost: f64,
) -> ModelConfig {
    ModelConfig {
        provider: provider_name.to_string(),
        model: model_name.to_string(),
        temperature,
        max_tokens: Some(64),
        context_length: None,
        reasoning_effort: None,
        input_cost_per_1k: input_cost,
        output_cost_per_1k: output_cost,
        timeout_secs,
    }
}

fn catalog(
    providers: Vec<(&str, ProviderConfig)>,
    models: Vec<(&str, ModelConfig)>,
    pools: Vec<(&str, Vec<&str>)>,
    roles: Vec<(Role, &str)>,
) -> ModelRouter {
    let providers = providers
        .into_iter()
        .map(|(name, cfg)| (name.to_string(), cfg))
        .collect::<BTreeMap<_, _>>();
    let models = models
        .into_iter()
        .map(|(name, cfg)| (name.to_string(), cfg))
        .collect::<BTreeMap<_, _>>();
    let pools = pools
        .into_iter()
        .map(|(name, members)| {
            (
                name.to_string(),
                PoolConfig {
                    members: members.into_iter().map(str::to_string).collect(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut role_cfg = RoleConfig::default();
    for (role, target) in roles {
        role_cfg.set(role, Some(target.to_string()));
    }
    ModelRouter::new(providers, models, pools, role_cfg)
}

#[test]
fn chat_url_normalization_covers_base_forms() {
    use EndpointStyle::{LegacyDialogue, OpenAiCompatible};
    assert_eq!(
        openai::normalize_chat_url("http://host:8080", OpenAiCompatible).unwrap(),
        "http://host:8080/v1/chat/completions"
    );
    assert_eq!(
        openai::normalize_chat_url("http://host:8080/v1/", OpenAiCompatible).unwrap(),
        "http://host:8080/v1/chat/completions"
    );
    assert_eq!(
        openai::normalize_chat_url("http://host:8080/api", OpenAiCompatible).unwrap(),
        "http://host:8080/api/v1/chat/completions"
    );
    assert_eq!(
        openai::normalize_chat_url("http://host:8080/chat/completions", OpenAiCompatible).unwrap(),
        "http://host:8080/chat/completions"
    );
    assert_eq!(
        openai::normalize_chat_url("http://host:8080", LegacyDialogue).unwrap(),
        "http://host:8080/chat/completions"
    );
    assert_eq!(
        openai::normalize_chat_url("http://host:8080/v1/", LegacyDialogue).unwrap(),
        "http://host:8080/v1/chat/completions"
    );
    assert!(openai::normalize_chat_url("not a url", OpenAiCompatible).is_err());
    assert!(openai::normalize_chat_url("ftp://host/x", OpenAiCompatible).is_err());
}

#[test]
fn resolve_api_key_treats_blank_as_unset_and_supports_env() {
    assert_eq!(resolve_api_key(Some("  "), None), None);
    assert_eq!(resolve_api_key(None, Some("  ")), None);
    assert_eq!(
        resolve_api_key(Some("  sk-direct  "), Some("UNUSED_ENV")),
        Some("sk-direct".to_string())
    );
    let name = "BATON_TEST_LLM_ROUTER_KEY_ENV_9F3A";
    std::env::set_var(name, "  sk-from-env  ");
    assert_eq!(
        resolve_api_key(Some("   "), Some(name)),
        Some("sk-from-env".to_string())
    );
    assert_eq!(
        resolve_api_key(None, Some(name)),
        Some("sk-from-env".to_string())
    );
    std::env::remove_var(name);
    assert_eq!(resolve_api_key(None, Some(name)), None);
}

#[test]
fn debug_output_redacts_api_keys_for_all_config_structs() {
    let provider = ProviderConfig {
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://example.invalid".to_string(),
        api_key: Some("sk-super-secret-value-1234".to_string()),
        api_key_env: Some("MY_KEY".to_string()),
        timeout_secs: 5,
    };
    let debug = format!("{provider:?}");
    assert!(!debug.contains("sk-super-secret-value-1234"));
    assert!(debug.contains("[REDACTED]"));

    let workflow = WorkflowConfig {
        api_key: Some("sk-workflow-secret-5678".to_string()),
        ..WorkflowConfig::default()
    };
    let debug = format!("{workflow:?}");
    assert!(!debug.contains("sk-workflow-secret-5678"));
    assert!(debug.contains("[REDACTED]"));

    let search = crate::config::SearchConfig {
        api_key: Some("sk-search-secret-9012".to_string()),
        ..crate::config::SearchConfig::default()
    };
    let debug = format!("{search:?}");
    assert!(!debug.contains("sk-search-secret-9012"));
    assert!(debug.contains("[REDACTED]"));

    let fingerprint = crate::config::FingerprintConfig {
        api_key: Some("sk-fp-secret-3456".to_string()),
        ..crate::config::FingerprintConfig::default()
    };
    let debug = format!("{fingerprint:?}");
    assert!(!debug.contains("sk-fp-secret-3456"));
    assert!(debug.contains("[REDACTED]"));

    let dialogue = crate::config::DialogueConfig {
        api_key: Some("sk-dialogue-secret-7890".to_string()),
        ..crate::config::DialogueConfig::default()
    };
    let debug = format!("{dialogue:?}");
    assert!(!debug.contains("sk-dialogue-secret-7890"));
    assert!(debug.contains("[REDACTED]"));
}

#[test]
fn role_resolution_uses_pool_order_and_direct_models() {
    let router = catalog(
        vec![("p1", provider("http://127.0.0.1:1", None, 5))],
        vec![
            ("m1", model("p1", "model-a", 0.1, 5, 0.0, 0.0)),
            ("m2", model("p1", "model-b", 0.1, 5, 0.0, 0.0)),
        ],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool"), (Role::Exploration, "m2")],
    );
    let target = router.resolve_role(Role::WorkflowMain).expect("pool role");
    assert_eq!(target.pool.as_deref(), Some("pool"));
    assert_eq!(target.members.len(), 2);
    assert_eq!(target.members[0].model.model, "model-a");
    assert_eq!(target.members[1].model.model, "model-b");
    assert_eq!(target.members[0].pool.as_deref(), Some("pool"));

    let target = router.resolve_role(Role::Exploration).expect("model role");
    assert!(target.pool.is_none());
    assert_eq!(target.members[0].model_name, "m2");

    let err = router
        .resolve_role(Role::Embedding)
        .expect_err("embedding unconfigured");
    assert!(matches!(err.kind, RouterErrorKind::Unconfigured));

    let err = router
        .resolve_target("missing")
        .expect_err("missing target");
    assert!(matches!(err.kind, RouterErrorKind::Unconfigured));
}

#[tokio::test]
async fn chat_sends_expected_request_and_reports_usage_metadata() {
    let mock = MockServer::start(chat_ok("hello", 1000, 500)).await;
    let router = catalog(
        vec![("p1", provider(&mock.base, Some("test-key-123"), 5))],
        vec![("m1", model("p1", "test-model", 0.25, 5, 0.002, 0.004))],
        vec![("daily", vec!["m1"])],
        vec![(Role::WorkflowMain, "daily")],
    );
    let options = ChatOptions::new("system prompt", "user prompt");
    let result = router
        .chat(Role::WorkflowMain, &options)
        .await
        .expect("chat success");
    assert_eq!(result.content, "hello");
    assert_eq!(result.provider, "p1");
    assert_eq!(result.model, "test-model");
    assert_eq!(result.pool.as_deref(), Some("daily"));
    assert_eq!(result.role.as_deref(), Some("workflow_main"));
    let usage = &result.usage;
    assert_eq!(usage.provider.as_deref(), Some("p1"));
    assert_eq!(usage.model.as_deref(), Some("test-model"));
    assert_eq!(usage.pool.as_deref(), Some("daily"));
    assert_eq!(usage.role.as_deref(), Some("workflow_main"));
    assert_eq!(usage.prompt_tokens, Some(1000));
    assert_eq!(usage.completion_tokens, Some(500));
    assert_eq!(usage.calls, 1);
    assert!((usage.cost_usd - 0.004).abs() < 1e-9);
    assert_eq!(usage.attempts.len(), 1);
    assert!(usage.attempts[0].ok);
    assert!(!usage.fallback_used);
    assert!(usage.latency_ms.is_some());

    let captured = mock.requests();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].method, "POST");
    assert_eq!(captured[0].path, "/v1/chat/completions");
    assert_eq!(
        captured[0].authorization.as_deref(),
        Some("Bearer test-key-123")
    );
    let body = captured[0].json_body();
    assert_eq!(body["model"], "test-model");
    assert_eq!(body["temperature"], 0.25);
    assert_eq!(body["max_tokens"], 64);
    assert_eq!(body["stream"], false);
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][0]["content"], "system prompt");
    assert_eq!(body["messages"][1]["content"], "user prompt");
    assert!(!captured[0].body.contains("test-key-123"));
}

#[tokio::test]
async fn chat_failover_handles_retryable_failures_in_order() {
    enum Failure {
        Status(u16),
        Text(String),
        Delayed,
    }
    let cases: Vec<(&str, Failure)> = vec![
        ("http 408", Failure::Status(408)),
        ("http 429", Failure::Status(429)),
        ("http 500", Failure::Status(500)),
        ("invalid json", Failure::Text("not json secret-body".into())),
        (
            "missing choices",
            Failure::Text(json!({"choices": []}).to_string()),
        ),
        ("timeout", Failure::Delayed),
    ];
    for (label, failure) in cases {
        let first = MockServer::start(match &failure {
            Failure::Status(status) => MockReply::text(*status, "backend error body"),
            Failure::Text(body) => MockReply::text(200, body.clone()),
            Failure::Delayed => chat_ok("too late", 1, 1).delayed(Duration::from_millis(1600)),
        })
        .await;
        let second = MockServer::start(chat_ok("recovered", 10, 5)).await;
        let router = catalog(
            vec![
                ("p1", provider(&first.base, Some("key-one-secret"), 1)),
                ("p2", provider(&second.base, Some("key-two-secret"), 5)),
            ],
            vec![
                ("m1", model("p1", "model-one", 0.1, 1, 0.0, 0.0)),
                ("m2", model("p2", "model-two", 0.1, 5, 0.0, 0.0)),
            ],
            vec![("pool", vec!["m1", "m2"])],
            vec![(Role::WorkflowMain, "pool")],
        );
        let started = Instant::now();
        // The timeout case disables adaptive timeout escalation with an
        // explicit max_tokens override so member failover is exercised in
        // bounded time; adaptive timeout retries have dedicated tests.
        let options = if matches!(failure, Failure::Delayed) {
            ChatOptions {
                max_tokens: Some(1024),
                ..ChatOptions::new("s", "u")
            }
        } else {
            ChatOptions::new("s", "u")
        };
        let result = router
            .chat(Role::WorkflowMain, &options)
            .await
            .unwrap_or_else(|err| panic!("{label}: {err:?}"));
        let elapsed = started.elapsed();
        assert_eq!(result.content, "recovered", "{label}");
        assert_eq!(result.provider, "p2", "{label}");
        assert_eq!(result.model, "model-two", "{label}");
        assert_eq!(result.usage.attempts.len(), 2, "{label}");
        assert!(!result.usage.attempts[0].ok, "{label}");
        assert!(result.usage.attempts[1].ok, "{label}");
        assert!(result.usage.fallback_used, "{label}");
        assert_eq!(result.usage.pool.as_deref(), Some("pool"), "{label}");
        assert_eq!(first.requests().len(), 1, "{label}");
        assert_eq!(second.requests().len(), 1, "{label}");
        let safe_attempt_error = result.usage.attempts[0].error.clone().unwrap_or_default();
        assert!(!safe_attempt_error.contains("backend error body"));
        assert!(!safe_attempt_error.contains("key-one-secret"));
        if matches!(failure, Failure::Delayed) {
            assert!(
                elapsed >= Duration::from_millis(900),
                "{label}: {elapsed:?}"
            );
            assert!(
                elapsed < Duration::from_millis(1800),
                "{label}: {elapsed:?}"
            );
        }
    }
}

#[tokio::test]
async fn chat_failover_handles_connection_error_and_all_members_failing() {
    // First member is an unreachable port; second succeeds.
    let second = MockServer::start(chat_ok("ok", 1, 1)).await;
    let router = catalog(
        vec![
            ("p1", provider("http://127.0.0.1:0", None, 2)),
            ("p2", provider(&second.base, None, 5)),
        ],
        vec![
            ("m1", model("p1", "dead", 0.1, 2, 0.0, 0.0)),
            ("m2", model("p2", "alive", 0.1, 5, 0.0, 0.0)),
        ],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool")],
    );
    let result = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("failover after connect error");
    assert_eq!(result.content, "ok");
    assert_eq!(result.usage.attempts.len(), 2);
    assert!(!result.usage.attempts[0].ok);
    assert!(result.usage.attempts[1].ok);
    assert!(result.usage.fallback_used);

    // All members failing returns an error with every attempt recorded and no
    // silent mock fallback.
    let first = MockServer::start(MockReply::text(503, "down secret-body")).await;
    let second = MockServer::start(MockReply::text(500, "also down")).await;
    let router = catalog(
        vec![
            ("p1", provider(&first.base, Some("sk-leak-one"), 5)),
            ("p2", provider(&second.base, Some("sk-leak-two"), 5)),
        ],
        vec![
            ("m1", model("p1", "model-one", 0.1, 5, 0.0, 0.0)),
            ("m2", model("p2", "model-two", 0.1, 5, 0.0, 0.0)),
        ],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool")],
    );
    let error = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect_err("all members failed");
    assert!(matches!(error.kind, RouterErrorKind::Http { status: 500 }));
    assert_eq!(error.attempts.len(), 2);
    assert!(error.attempts.iter().all(|attempt| !attempt.ok));
    assert!(error.usage.is_none());
    assert!(!error.message.contains("secret-body"));
    assert!(!error.message.contains("sk-leak"));
    let all_attempt_text = format!("{:?}", error.attempts);
    assert!(!all_attempt_text.contains("secret-body"));
    assert!(!all_attempt_text.contains("sk-leak"));
}

#[tokio::test]
async fn chat_does_not_follow_redirects_and_never_leaks_secret_body() {
    let target = MockServer::start(chat_ok("should not be reached", 1, 1)).await;
    let redirector = MockServer::start(MockReply::redirect(format!("{}/steal", target.base))).await;
    let router = catalog(
        vec![(
            "p1",
            provider(&redirector.base, Some("sk-redirect-secret"), 5),
        )],
        vec![("m1", model("p1", "model-one", 0.1, 5, 0.0, 0.0))],
        vec![],
        vec![(Role::WorkflowMain, "m1")],
    );
    let error = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect_err("redirect is an HTTP error");
    assert!(matches!(error.kind, RouterErrorKind::Http { status: 302 }));
    assert!(!error.message.contains("sk-redirect-secret"));
    assert_eq!(target.requests().len(), 0);
    assert_eq!(redirector.requests().len(), 1);
}

#[tokio::test]
async fn chat_enforces_response_size_limit_without_echoing_body() {
    let mut huge = String::with_capacity(MAX_RESPONSE_BYTES + 2048);
    huge.push_str("{\"leak\":\"");
    huge.push_str(&"x".repeat(MAX_RESPONSE_BYTES));
    huge.push_str("\"}");
    let mock = MockServer::start(MockReply::text(200, huge)).await;
    let router = catalog(
        vec![("p1", provider(&mock.base, Some("sk-size-secret"), 5))],
        vec![("m1", model("p1", "model-one", 0.1, 5, 0.0, 0.0))],
        vec![],
        vec![(Role::WorkflowMain, "m1")],
    );
    let error = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect_err("oversized response");
    assert!(matches!(
        error.kind,
        RouterErrorKind::InvalidResponse(ResponseIssue::TooLarge)
    ));
    assert!(!error.message.contains("leak"));
    assert!(!error.message.contains("sk-size-secret"));
}

#[tokio::test]
async fn invalid_response_carries_usage_metadata_for_callers() {
    let mock = MockServer::start(MockReply::json(
        200,
        json!({
            "choices": [],
            "usage": {"prompt_tokens": 7, "completion_tokens": 3}
        }),
    ))
    .await;
    let router = catalog(
        vec![("p1", provider(&mock.base, None, 5))],
        vec![("m1", model("p1", "model-one", 0.1, 5, 0.002, 0.004))],
        vec![],
        vec![(Role::WorkflowMain, "m1")],
    );
    let error = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect_err("missing choices");
    assert!(matches!(
        error.kind,
        RouterErrorKind::InvalidResponse(ResponseIssue::MissingContent)
    ));
    let usage = error.usage.expect("usage attached");
    assert_eq!(usage.prompt_tokens, Some(7));
    assert_eq!(usage.completion_tokens, Some(3));
    assert_eq!(usage.calls, 1);
    assert_eq!(usage.attempts.len(), 1);
    assert!(!usage.attempts[0].ok);
    assert!((usage.cost_usd - (0.000014 + 0.000012)).abs() < 1e-9);
}

#[tokio::test]
async fn embeddings_batch_request_usage_and_dimension_validation() {
    let mock = MockServer::start(MockReply::json(
        200,
        json!({
            "data": [
                {"index": 1, "embedding": [0.0, 1.0]},
                {"index": 0, "embedding": [1.0, 0.0]}
            ],
            "usage": {"prompt_tokens": 12, "total_tokens": 12}
        }),
    ))
    .await;
    let router = catalog(
        vec![("e1", provider(&mock.base, Some("embed-key"), 5))],
        vec![(
            "embed-model",
            model("e1", "text-embedding-test", 0.0, 5, 0.001, 0.0),
        )],
        vec![],
        vec![(Role::Embedding, "embed-model")],
    );
    let inputs = vec!["first".to_string(), "second".to_string()];
    let result = router
        .embeddings(Role::Embedding, &inputs)
        .await
        .expect("embeddings success");
    assert_eq!(result.vectors, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
    assert_eq!(result.provider, "e1");
    assert_eq!(result.model, "text-embedding-test");
    assert_eq!(result.usage.prompt_tokens, Some(12));
    assert_eq!(result.usage.calls, 1);
    assert!((result.usage.cost_usd - 0.000012).abs() < 1e-9);
    assert_eq!(result.usage.role.as_deref(), Some("embedding"));
    let captured = mock.requests();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].path, "/v1/embeddings");
    assert_eq!(
        captured[0].authorization.as_deref(),
        Some("Bearer embed-key")
    );
    let body = captured[0].json_body();
    assert_eq!(body["model"], "text-embedding-test");
    assert_eq!(body["input"], json!(["first", "second"]));

    // Dimension mismatch is an invalid response.
    let mismatch = MockServer::start(MockReply::json(
        200,
        json!({"data": [
            {"index": 0, "embedding": [1.0, 0.0]},
            {"index": 1, "embedding": [1.0, 0.0, 0.0]}
        ]}),
    ))
    .await;
    let router = catalog(
        vec![("e1", provider(&mismatch.base, None, 5))],
        vec![("embed-model", model("e1", "m", 0.0, 5, 0.0, 0.0))],
        vec![],
        vec![(Role::Embedding, "embed-model")],
    );
    let error = router
        .embeddings(Role::Embedding, &inputs)
        .await
        .expect_err("dimension mismatch");
    assert!(matches!(
        error.kind,
        RouterErrorKind::InvalidResponse(ResponseIssue::BadPayload(_))
    ));
    assert!(error.message.contains("维度不一致"), "{}", error.message);
}

#[tokio::test]
async fn embeddings_failover_and_timeout_are_reported() {
    let first = MockServer::start(MockReply::text(429, "rate limited secret")).await;
    let second = MockServer::start(MockReply::json(
        200,
        json!({"data": [{"index": 0, "embedding": [1.0, 2.0]}]}),
    ))
    .await;
    let router = catalog(
        vec![
            ("e1", provider(&first.base, Some("k1"), 5)),
            ("e2", provider(&second.base, Some("k2"), 5)),
        ],
        vec![
            ("em1", model("e1", "m1", 0.0, 5, 0.0, 0.0)),
            ("em2", model("e2", "m2", 0.0, 5, 0.0, 0.0)),
        ],
        vec![("pool", vec!["em1", "em2"])],
        vec![(Role::Embedding, "pool")],
    );
    let result = router
        .embeddings(Role::Embedding, &["x".to_string()])
        .await
        .expect("embeddings failover");
    assert_eq!(result.vectors, vec![vec![1.0, 2.0]]);
    assert_eq!(result.provider, "e2");
    assert_eq!(result.usage.attempts.len(), 2);
    assert!(result.usage.fallback_used);

    let slow = MockServer::start(
        MockReply::json(200, json!({"data": [{"embedding": [1.0]}]}))
            .delayed(Duration::from_millis(1600)),
    )
    .await;
    let router = catalog(
        vec![("e1", provider(&slow.base, None, 1))],
        vec![("em1", model("e1", "m1", 0.0, 1, 0.0, 0.0))],
        vec![],
        vec![(Role::Embedding, "em1")],
    );
    let started = Instant::now();
    let error = router
        .embeddings(Role::Embedding, &["x".to_string()])
        .await
        .expect_err("timeout");
    assert!(matches!(
        error.kind,
        RouterErrorKind::Timeout { timeout_secs: 1 }
    ));
    assert!(error.message.contains("超时"), "{}", error.message);
    assert!(started.elapsed() < Duration::from_millis(1400));
}

#[tokio::test]
async fn provider_probe_uses_models_endpoint() {
    let mock = MockServer::start(MockReply::json(200, json!({"data": []}))).await;
    let router = catalog(
        vec![("p1", provider(&mock.base, Some("probe-key"), 5))],
        vec![],
        vec![],
        vec![],
    );
    router.probe_provider("p1").await.expect("probe ok");
    let captured = mock.requests();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].method, "GET");
    assert_eq!(captured[0].path, "/v1/models");
    assert_eq!(
        captured[0].authorization.as_deref(),
        Some("Bearer probe-key")
    );
    let error = router.probe_provider("missing").await.expect_err("missing");
    assert!(matches!(error.kind, RouterErrorKind::Unconfigured));
}

#[allow(dead_code)]
fn _target_anchor() -> &'static str {
    TEST_TARGET
}

#[tokio::test]
async fn chat_hedged_starts_fallback_early_and_first_success_wins() {
    let primary =
        MockServer::start(chat_ok("slow-primary", 100, 50).delayed(Duration::from_millis(1500)))
            .await;
    let secondary = MockServer::start(chat_ok("fast-secondary", 10, 5)).await;
    let router = catalog(
        vec![
            ("p1", provider(&primary.base, Some("key-one-secret"), 5)),
            ("p2", provider(&secondary.base, Some("key-two-secret"), 5)),
        ],
        vec![
            ("m1", model("p1", "model-one", 0.1, 5, 0.0, 0.0)),
            ("m2", model("p2", "model-two", 0.1, 5, 0.002, 0.004)),
        ],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool")],
    )
    .with_hedge_delay_ms(80);
    assert_eq!(router.hedge_delay_ms(), 80);

    let started = Instant::now();
    let result = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("hedged fallback succeeds");
    let elapsed = started.elapsed();
    assert_eq!(result.content, "fast-secondary");
    assert_eq!(result.provider, "p2");
    assert_eq!(result.model, "model-two");
    assert_eq!(result.usage.attempts.len(), 2);
    assert!(!result.usage.attempts[0].ok);
    assert!(result.usage.attempts[1].ok);
    assert!(result.usage.fallback_used);
    assert!(elapsed < Duration::from_millis(900), "elapsed: {elapsed:?}");
    assert_eq!(primary.requests().len(), 1);
    assert_eq!(secondary.requests().len(), 1);
    assert!(result
        .usage
        .attempts
        .iter()
        .all(|attempt| !format!("{attempt:?}").contains("secret")));
    assert!((result.usage.cost_usd - 0.00004).abs() < 1e-9);
}

#[tokio::test]
async fn chat_hedged_does_not_start_fallback_when_primary_is_fast() {
    let primary =
        MockServer::start(chat_ok("primary-ok", 10, 5).delayed(Duration::from_millis(10))).await;
    let secondary = MockServer::start(chat_ok("should-not-run", 1, 1)).await;
    let router = catalog(
        vec![
            ("p1", provider(&primary.base, None, 5)),
            ("p2", provider(&secondary.base, None, 5)),
        ],
        vec![
            ("m1", model("p1", "model-one", 0.1, 5, 0.0, 0.0)),
            ("m2", model("p2", "model-two", 0.1, 5, 0.0, 0.0)),
        ],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool")],
    )
    .with_hedge_delay_ms(400);

    let result = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("primary succeeds before hedge delay");
    assert_eq!(result.content, "primary-ok");
    assert_eq!(result.provider, "p1");
    assert_eq!(result.usage.attempts.len(), 1);
    assert!(result.usage.attempts[0].ok);
    assert!(!result.usage.fallback_used);
    assert_eq!(primary.requests().len(), 1);
    assert_eq!(
        secondary.requests().len(),
        0,
        "secondary must not be called when primary answers before the hedge timer"
    );
}

#[tokio::test]
async fn chat_hedged_starts_next_member_immediately_after_failure() {
    let failing = MockServer::start(MockReply::text(503, "down secret-body")).await;
    let secondary = MockServer::start(chat_ok("recovered", 2, 1)).await;
    let router = catalog(
        vec![
            ("p1", provider(&failing.base, Some("key-secret"), 5)),
            ("p2", provider(&secondary.base, None, 5)),
        ],
        vec![
            ("m1", model("p1", "model-one", 0.1, 5, 0.0, 0.0)),
            ("m2", model("p2", "model-two", 0.1, 5, 0.0, 0.0)),
        ],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool")],
    )
    // Deliberately huge hedge delay: failover must still happen immediately
    // because the first member failed, not wait for the timer.
    .with_hedge_delay_ms(10_000);

    let started = Instant::now();
    let result = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("failover succeeds");
    assert_eq!(result.content, "recovered");
    assert_eq!(result.provider, "p2");
    assert_eq!(result.usage.attempts.len(), 2);
    assert!(!result.usage.attempts[0].ok);
    assert!(result.usage.attempts[1].ok);
    assert!(started.elapsed() < Duration::from_millis(800));
    let debug = format!("{:?}", result.usage.attempts);
    assert!(!debug.contains("secret-body"));
    assert!(!debug.contains("key-secret"));
}

#[tokio::test]
async fn chat_hedged_all_fail_returns_last_error_with_bounded_wait() {
    let slow_primary =
        MockServer::start(chat_ok("too late", 1, 1).delayed(Duration::from_millis(1400))).await;
    let failing_secondary = MockServer::start(MockReply::text(500, "also down")).await;
    let router = catalog(
        vec![
            ("p1", provider(&slow_primary.base, None, 1)),
            ("p2", provider(&failing_secondary.base, None, 5)),
        ],
        vec![
            ("m1", model("p1", "slow", 0.1, 1, 0.0, 0.0)),
            ("m2", model("p2", "down", 0.1, 5, 0.0, 0.0)),
        ],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool")],
    )
    .with_hedge_delay_ms(60);

    let started = Instant::now();
    // Explicit max_tokens disables adaptive timeout escalation so the slow
    // primary actually times out within the bounded assertion window.
    let options = ChatOptions {
        max_tokens: Some(1024),
        ..ChatOptions::new("s", "u")
    };
    let error = router
        .chat(Role::WorkflowMain, &options)
        .await
        .expect_err("both members failed");
    assert!(matches!(error.kind, RouterErrorKind::Timeout { .. }));
    assert_eq!(error.attempts.len(), 2);
    assert!(error.attempts.iter().all(|attempt| !attempt.ok));
    assert!(error.usage.is_none());
    assert!(started.elapsed() < Duration::from_millis(1400));
}

#[test]
fn hedge_delay_zero_disables_hedging_and_clamps_large_values() {
    let router = catalog(
        vec![("p1", provider("http://127.0.0.1:1", None, 5))],
        vec![("m1", model("p1", "m1", 0.1, 5, 0.0, 0.0))],
        vec![],
        vec![(Role::WorkflowMain, "m1")],
    );
    assert_eq!(router.hedge_delay_ms(), 0);
    let clamped = catalog(
        vec![("p1", provider("http://127.0.0.1:1", None, 5))],
        vec![("m1", model("p1", "m1", 0.1, 5, 0.0, 0.0))],
        vec![],
        vec![(Role::WorkflowMain, "m1")],
    )
    .with_hedge_delay_ms(999_999);
    assert_eq!(clamped.hedge_delay_ms(), 60_000);
}

#[test]
fn role_context_window_uses_smallest_member_window_and_output_limit() {
    let mut m1 = model("p1", "model-a", 0.1, 5, 0.0, 0.0);
    m1.context_length = Some(32_000);
    m1.max_tokens = Some(1024);
    let mut m2 = model("p1", "model-b", 0.1, 5, 0.0, 0.0);
    m2.context_length = Some(8_000);
    m2.max_tokens = Some(4096);
    let mut m3 = model("p1", "model-c", 0.1, 5, 0.0, 0.0);
    m3.context_length = Some(0); // zero is ignored
    m3.max_tokens = None;
    let mut m4 = model("p1", "model-d", 0.1, 5, 0.0, 0.0);
    m4.max_tokens = None;

    let router = catalog(
        vec![("p1", provider("http://127.0.0.1:1", None, 5))],
        vec![("m1", m1), ("m2", m2), ("m3", m3), ("m4", m4)],
        vec![("high", vec!["m1", "m2"])],
        vec![
            (Role::WorkflowMain, "high"),
            (Role::Exploration, "m3"),
            (Role::DialogueOrganizer, "m4"),
        ],
    );

    assert_eq!(
        router.context_window_for_role(Role::WorkflowMain),
        Some(8_000)
    );
    assert_eq!(router.max_output_tokens_for_role(Role::WorkflowMain), 4096);
    assert_eq!(router.context_window_for_role(Role::Exploration), None);
    assert_eq!(router.max_output_tokens_for_role(Role::Exploration), 2048);
    assert_eq!(
        router.context_window_for_role(Role::DialogueReasoning),
        None
    );
    assert_eq!(
        router.max_output_tokens_for_role(Role::DialogueReasoning),
        2048
    );
    assert_eq!(router.context_window_for_role(Role::Embedding), None);
}

#[tokio::test]
async fn chat_forwards_reasoning_effort_and_model_max_tokens_without_context_length() {
    let mock = MockServer::start(chat_ok("ok", 10, 5)).await;
    let mut configured = model("p1", "reasoning-model", 0.1, 5, 0.0, 0.0);
    configured.max_tokens = Some(256);
    configured.context_length = Some(16_000);
    configured.reasoning_effort = Some("low".to_string());
    let router = catalog(
        vec![("p1", provider(&mock.base, None, 5))],
        vec![("m1", configured)],
        vec![],
        vec![(Role::WorkflowMain, "m1")],
    );

    router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("chat success");
    let body = mock.requests()[0].json_body();
    assert_eq!(body["reasoning_effort"], "low");
    assert_eq!(body["max_tokens"], 256);
    assert!(
        body.get("context_length").is_none(),
        "context_length is Baton-side only"
    );

    // Explicit ChatOptions.max_tokens still overrides the model limit.
    let options = ChatOptions {
        max_tokens: Some(1024),
        ..ChatOptions::new("s", "u")
    };
    router
        .chat(Role::WorkflowMain, &options)
        .await
        .expect("chat override success");
    let body = mock.requests()[1].json_body();
    assert_eq!(body["max_tokens"], 1024);
    assert_eq!(body["reasoning_effort"], "low");
}

#[tokio::test]
async fn chat_omits_reasoning_effort_when_unset_or_blank() {
    for effort in [None, Some("   ".to_string())] {
        let mock = MockServer::start(chat_ok("ok", 1, 1)).await;
        let mut configured = model("p1", "plain-model", 0.1, 5, 0.0, 0.0);
        configured.reasoning_effort = effort;
        let router = catalog(
            vec![("p1", provider(&mock.base, None, 5))],
            vec![("m1", configured)],
            vec![],
            vec![(Role::WorkflowMain, "m1")],
        );
        router
            .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
            .await
            .expect("chat success");
        let body = mock.requests()[0].json_body();
        assert!(body.get("reasoning_effort").is_none(), "{body}");
    }
}

#[tokio::test]
async fn chat_hedged_forwards_reasoning_effort_and_model_max_tokens() {
    let primary =
        MockServer::start(chat_ok("slow-primary", 1, 1).delayed(Duration::from_millis(1500))).await;
    let secondary = MockServer::start(chat_ok("fast-secondary", 2, 1)).await;
    let mut m1 = model("p1", "model-one", 0.1, 5, 0.0, 0.0);
    m1.reasoning_effort = Some("high".to_string());
    m1.context_length = Some(9_000);
    m1.max_tokens = Some(300);
    let mut m2 = model("p2", "model-two", 0.1, 5, 0.0, 0.0);
    m2.reasoning_effort = Some("minimal".to_string());
    m2.context_length = Some(12_000);
    m2.max_tokens = Some(432);
    let router = catalog(
        vec![
            ("p1", provider(&primary.base, None, 5)),
            ("p2", provider(&secondary.base, None, 5)),
        ],
        vec![("m1", m1), ("m2", m2)],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool")],
    )
    .with_hedge_delay_ms(80);

    let result = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("hedged fallback succeeds");
    assert_eq!(result.content, "fast-secondary");
    let secondary_body = secondary.requests()[0].json_body();
    assert_eq!(secondary_body["reasoning_effort"], "minimal");
    assert_eq!(secondary_body["max_tokens"], 432);
    assert!(secondary_body.get("context_length").is_none());
}

#[tokio::test]
async fn openai_chat_detects_truncation_and_preserves_existing_issues() {
    // finish_reason=length with empty content and reasoning token details.
    let mock = MockServer::start(truncated_reply(
        Value::String(String::new()),
        8192,
        Some(8123),
    ))
    .await;
    let err = raw_chat(&mock, Some(8192))
        .await
        .err()
        .expect("length with empty content is truncation");
    match err {
        OpenAiError::InvalidResponse { issue, raw_usage } => {
            assert_eq!(
                issue,
                ResponseIssue::Truncated {
                    max_tokens: Some(8192),
                    completion_tokens: Some(8192),
                    reasoning_tokens: Some(8123),
                    has_partial_content: false,
                }
            );
            let usage = raw_usage.expect("raw usage preserved");
            assert_eq!(usage.prompt_tokens, Some(100));
            assert_eq!(usage.completion_tokens, Some(8192));
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // finish_reason=max_tokens (case-insensitive) with partial non-JSON
    // content and top-level reasoning_tokens fallback.
    let mock = MockServer::start(MockReply::json(
        200,
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "{\"facts\":[\"cut off"
                },
                "finish_reason": "MAX_TOKENS"
            }],
            "usage": {
                "prompt_tokens": 50,
                "completion_tokens": 8192,
                "reasoning_tokens": 7000
            }
        }),
    ))
    .await;
    let err = raw_chat(&mock, Some(8192))
        .await
        .err()
        .expect("length with partial content is truncation");
    match err {
        OpenAiError::InvalidResponse { issue, .. } => {
            assert_eq!(
                issue,
                ResponseIssue::Truncated {
                    max_tokens: Some(8192),
                    completion_tokens: Some(8192),
                    reasoning_tokens: Some(7000),
                    has_partial_content: true,
                }
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // Non-length finish_reason with empty content stays EmptyContent.
    let mock = MockServer::start(MockReply::json(
        200,
        json!({
            "choices": [{
                "message": {"role": "assistant", "content": ""},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5}
        }),
    ))
    .await;
    let err = raw_chat(&mock, Some(8192))
        .await
        .err()
        .expect("stop with empty content");
    assert!(matches!(
        err,
        OpenAiError::InvalidResponse {
            issue: ResponseIssue::EmptyContent,
            ..
        }
    ));

    // Missing finish_reason stays a normal success.
    let mock = MockServer::start(chat_ok("ok", 1, 2)).await;
    let success = raw_chat(&mock, None)
        .await
        .expect("missing finish_reason must not be treated as truncation");
    assert_eq!(success.content, "ok");
    assert_eq!(success.prompt_tokens, Some(1));
    assert_eq!(success.completion_tokens, Some(2));
}

#[test]
fn escalation_budget_and_timeout_scaling_have_expected_bounds() {
    assert_eq!(
        next_max_tokens_after_truncation(Some(8192), Some(8192)),
        Some(32768)
    );
    assert_eq!(
        next_max_tokens_after_truncation(Some(32768), Some(32768)),
        Some(65536)
    );
    assert_eq!(
        next_max_tokens_after_truncation(Some(65536), Some(65536)),
        None
    );
    assert_eq!(
        next_max_tokens_after_truncation(Some(1024), Some(1024)),
        Some(16384)
    );
    assert_eq!(
        next_max_tokens_after_truncation(None, Some(8192)),
        Some(32768)
    );
    assert_eq!(next_max_tokens_after_truncation(None, None), Some(32768));
    assert_eq!(
        next_max_tokens_after_truncation(None, Some(40000)),
        Some(65536)
    );

    assert_eq!(escalated_timeout_secs(60, 60, Some(8192), 32768), 240);
    assert_eq!(escalated_timeout_secs(60, 240, Some(32768), 65536), 300);
    assert_eq!(escalated_timeout_secs(60, 60, None, 32768), 120);
    assert_eq!(escalated_timeout_secs(10, 10, Some(1024), 16384), 160);
    assert_eq!(escalated_timeout_secs(600, 600, Some(8192), 32768), 600);
}

#[tokio::test]
async fn chat_escalates_max_tokens_after_truncation_without_failover() {
    let mock = MockServer::start_sequence(vec![
        truncated_reply(Value::String(String::new()), 8192, Some(8192)),
        MockReply::json(
            200,
            json!({
                "choices": [{
                    "message": {"role": "assistant", "content": "{\"facts\":[]}"},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 100, "completion_tokens": 500}
            }),
        ),
    ])
    .await;
    let mut configured = model("p1", "deepseek-flash", 0.1, 60, 0.0, 0.0);
    configured.max_tokens = Some(8192);
    let router = catalog(
        vec![("p1", provider(&mock.base, Some("sk-escalation-secret"), 5))],
        vec![("m1", configured)],
        vec![("daily", vec!["m1"])],
        vec![(Role::WorkflowMain, "daily")],
    );

    let result = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("second request succeeds after escalation");
    assert_eq!(result.content, "{\"facts\":[]}");
    assert_eq!(result.provider, "p1");
    assert_eq!(result.model, "deepseek-flash");
    assert_eq!(result.usage.attempts.len(), 1);
    assert!(result.usage.attempts[0].ok);
    assert!(!result.usage.fallback_used);
    assert_eq!(result.usage.completion_tokens, Some(500));

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    let first = requests[0].json_body();
    let second = requests[1].json_body();
    assert_eq!(first["max_tokens"], 8192);
    assert_eq!(second["max_tokens"], 32768);
    assert_ne!(first["max_tokens"], second["max_tokens"]);
    assert!(!requests[1].body.contains("sk-escalation-secret"));
}

#[tokio::test]
async fn chat_reports_truncation_after_escalation_cap() {
    let mock = MockServer::start_sequence(vec![
        truncated_reply(Value::String(String::new()), 8192, Some(8192)),
        truncated_reply(
            Value::String("{\"facts\":[\"cut".to_string()),
            32768,
            Some(32000),
        ),
        truncated_reply(Value::String(String::new()), 65536, Some(65536)),
    ])
    .await;
    let mut configured = model("p1", "deepseek-flash", 0.1, 60, 0.0, 0.0);
    configured.max_tokens = Some(8192);
    let router = catalog(
        vec![("p1", provider(&mock.base, Some("sk-secret-key"), 5))],
        vec![("m1", configured)],
        vec![("daily", vec!["m1"])],
        vec![(Role::WorkflowMain, "daily")],
    );

    let error = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect_err("all budgets truncated");
    assert!(matches!(
        &error.kind,
        RouterErrorKind::InvalidResponse(ResponseIssue::Truncated {
            max_tokens: Some(65536),
            completion_tokens: Some(65536),
            reasoning_tokens: Some(65536),
            has_partial_content: false,
        })
    ));
    for needle in [
        "finish_reason=length",
        "max_tokens=65536",
        "completion_tokens=65536",
        "reasoning_tokens=65536",
        "被 max_tokens 截断",
        "请提高 max_tokens",
    ] {
        assert!(
            error.message.contains(needle),
            "missing {needle}: {}",
            error.message
        );
    }
    assert!(!error.message.contains("content 为空"));
    assert!(!error.message.contains("不是合法 JSON"));
    assert!(!error.message.contains("sk-secret-key"));

    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    let budgets: Vec<_> = requests
        .iter()
        .map(|request| {
            request
                .json_body()
                .get("max_tokens")
                .and_then(Value::as_u64)
        })
        .collect();
    assert_eq!(budgets, vec![Some(8192), Some(32768), Some(65536)]);
    assert_eq!(error.attempts.len(), 1);
    let attempt_error = error.attempts[0].error.as_deref().unwrap_or_default();
    assert!(attempt_error.contains("finish_reason=length"));
    assert!(attempt_error.contains("max_tokens=65536"));
}

#[tokio::test]
async fn explicit_chat_max_tokens_override_does_not_escalate_on_truncation() {
    let mock = MockServer::start_sequence(vec![
        truncated_reply(Value::String(String::new()), 1024, Some(1024)),
        chat_ok("should-not-be-requested", 1, 1),
    ])
    .await;
    let mut configured = model("p1", "connectivity-model", 0.1, 60, 0.0, 0.0);
    configured.max_tokens = Some(8192);
    let router = catalog(
        vec![("p1", provider(&mock.base, None, 5))],
        vec![("m1", configured)],
        vec![],
        vec![(Role::WorkflowMain, "m1")],
    );
    let options = ChatOptions {
        max_tokens: Some(1024),
        ..ChatOptions::new("s", "u")
    };

    let error = router
        .chat(Role::WorkflowMain, &options)
        .await
        .expect_err("explicit override is not auto-escalated");
    assert!(matches!(
        &error.kind,
        RouterErrorKind::InvalidResponse(ResponseIssue::Truncated {
            max_tokens: Some(1024),
            completion_tokens: Some(1024),
            ..
        })
    ));
    assert!(error.message.contains("max_tokens=1024"));
    assert_eq!(mock.requests().len(), 1);
    assert_eq!(mock.requests()[0].json_body()["max_tokens"], 1024);
}

#[tokio::test]
async fn chat_hedged_member_escalates_max_tokens_and_wins() {
    let primary = MockServer::start_sequence(vec![
        truncated_reply(Value::String(String::new()), 8192, Some(8192)),
        chat_ok("primary-escalated", 100, 500),
    ])
    .await;
    let secondary = MockServer::start(chat_ok("secondary", 1, 1)).await;
    let mut m1 = model("p1", "model-one", 0.1, 60, 0.0, 0.0);
    m1.max_tokens = Some(8192);
    let router = catalog(
        vec![
            ("p1", provider(&primary.base, None, 5)),
            ("p2", provider(&secondary.base, None, 5)),
        ],
        vec![
            ("m1", m1),
            ("m2", model("p2", "model-two", 0.1, 60, 0.0, 0.0)),
        ],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool")],
    )
    .with_hedge_delay_ms(2_000);

    let result = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("hedged primary succeeds after internal escalation");
    assert_eq!(result.content, "primary-escalated");
    assert_eq!(result.provider, "p1");
    assert_eq!(result.usage.attempts.len(), 1);
    assert!(result.usage.attempts[0].ok);
    assert!(!result.usage.fallback_used);
    assert_eq!(secondary.requests().len(), 0);

    let primary_requests = primary.requests();
    assert_eq!(primary_requests.len(), 2);
    assert_eq!(primary_requests[0].json_body()["max_tokens"], 8192);
    assert_eq!(primary_requests[1].json_body()["max_tokens"], 32768);
}

#[tokio::test]
async fn chat_hedged_falls_back_after_primary_truncation_exhaustion() {
    let primary = MockServer::start_sequence(vec![
        truncated_reply(Value::String(String::new()), 8192, Some(8192)),
        truncated_reply(
            Value::String("{\"facts\":[\"cut".to_string()),
            32768,
            Some(32000),
        ),
        truncated_reply(Value::String(String::new()), 65536, Some(65536)),
    ])
    .await;
    let secondary = MockServer::start(chat_ok("secondary-recovered", 2, 1)).await;
    let mut m1 = model("p1", "model-one", 0.1, 60, 0.0, 0.0);
    m1.max_tokens = Some(8192);
    let router = catalog(
        vec![
            ("p1", provider(&primary.base, None, 5)),
            ("p2", provider(&secondary.base, None, 5)),
        ],
        vec![
            ("m1", m1),
            ("m2", model("p2", "model-two", 0.1, 60, 0.0, 0.0)),
        ],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool")],
    )
    .with_hedge_delay_ms(10_000);

    let result = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("secondary succeeds after primary exhaustion");
    assert_eq!(result.content, "secondary-recovered");
    assert_eq!(result.provider, "p2");
    assert_eq!(result.usage.attempts.len(), 2);
    assert!(!result.usage.attempts[0].ok);
    assert!(result.usage.attempts[1].ok);
    assert!(result.usage.fallback_used);
    assert_eq!(primary.requests().len(), 3);
    assert_eq!(secondary.requests().len(), 1);
    assert!(result.usage.attempts[0]
        .error
        .as_deref()
        .unwrap_or_default()
        .contains("finish_reason=length"));
}

#[tokio::test]
async fn escalation_http_failure_keeps_original_truncation_diagnostics() {
    let mock = MockServer::start_sequence(vec![
        truncated_reply(Value::String(String::new()), 8192, Some(8192)),
        MockReply::text(400, "bad request secret-body"),
    ])
    .await;
    let mut configured = model("p1", "deepseek-flash", 0.1, 60, 0.0, 0.0);
    configured.max_tokens = Some(8192);
    let router = catalog(
        vec![("p1", provider(&mock.base, Some("sk-secret-key"), 5))],
        vec![("m1", configured)],
        vec![("daily", vec!["m1"])],
        vec![(Role::WorkflowMain, "daily")],
    );

    let error = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect_err("escalated request returns HTTP 400");
    assert!(matches!(error.kind, RouterErrorKind::Http { status: 400 }));
    assert!(error.message.contains("HTTP 400"), "{}", error.message);
    assert!(
        error
            .message
            .contains("max_tokens 从 8192 提升到 32768 重试失败"),
        "{}",
        error.message
    );
    assert!(
        error.message.contains("finish_reason=length"),
        "{}",
        error.message
    );
    assert!(
        error.message.contains("max_tokens=8192"),
        "{}",
        error.message
    );
    assert!(!error.message.contains("bad request secret-body"));
    assert!(!error.message.contains("sk-secret-key"));
    assert_eq!(error.attempts.len(), 1);
    let attempt_error = error.attempts[0].error.as_deref().unwrap_or_default();
    assert!(attempt_error.contains("HTTP 400"));
    assert!(attempt_error.contains("finish_reason=length"));
    assert_eq!(mock.requests().len(), 2);
}

#[test]
fn timeout_escalation_bounds_and_cap() {
    assert_eq!(next_timeout_after_timeout(60, 60), Some(120));
    assert_eq!(next_timeout_after_timeout(1, 1), Some(120));
    assert_eq!(next_timeout_after_timeout(60, 120), Some(240));
    assert_eq!(next_timeout_after_timeout(1, 120), Some(240));
    assert_eq!(next_timeout_after_timeout(240, 240), Some(300));
    assert_eq!(next_timeout_after_timeout(300, 300), None);
    assert_eq!(next_timeout_after_timeout(400, 400), None);
    assert_eq!(next_timeout_after_timeout(60, 300), None);
    assert_eq!(MAX_INTERNAL_REQUEST_ATTEMPTS, 4);
}

#[tokio::test]
async fn chat_timeout_retries_with_higher_timeout_and_succeeds() {
    // First request exceeds the 1s timeout; the adaptive retry raises the
    // timeout and the second request succeeds even though it takes 1300ms
    // (> the original 1s timeout, proving the escalation).
    let mock = MockServer::start_sequence(vec![
        chat_ok("too-late", 1, 1).delayed(Duration::from_millis(1100)),
        chat_ok("recovered-after-timeout-escalation", 10, 5).delayed(Duration::from_millis(1300)),
    ])
    .await;
    let router = catalog(
        vec![("p1", provider(&mock.base, Some("sk-timeout-secret"), 1))],
        vec![("m1", model("p1", "slow-model", 0.1, 1, 0.0, 0.0))],
        vec![],
        vec![(Role::WorkflowMain, "m1")],
    );

    let result = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("second request succeeds after timeout escalation");
    assert_eq!(result.content, "recovered-after-timeout-escalation");
    assert_eq!(result.provider, "p1");
    assert_eq!(result.usage.attempts.len(), 1);
    assert!(result.usage.attempts[0].ok);
    assert!(!result.usage.fallback_used);
    let requests = mock.requests();
    assert_eq!(
        requests.len(),
        2,
        "one timeout attempt plus one escalated retry"
    );
    assert!(requests
        .iter()
        .all(|request| request.path == "/v1/chat/completions"));
    assert!(!requests[1].body.contains("sk-timeout-secret"));
}

#[tokio::test]
async fn explicit_chat_max_tokens_disables_timeout_escalation() {
    let mock =
        MockServer::start(chat_ok("too-late", 1, 1).delayed(Duration::from_millis(1600))).await;
    let router = catalog(
        vec![("p1", provider(&mock.base, Some("sk-secret"), 1))],
        vec![("m1", model("p1", "slow-model", 0.1, 1, 0.0, 0.0))],
        vec![],
        vec![(Role::WorkflowMain, "m1")],
    );
    let options = ChatOptions {
        max_tokens: Some(1024),
        ..ChatOptions::new("s", "u")
    };
    let started = Instant::now();
    let error = router
        .chat(Role::WorkflowMain, &options)
        .await
        .expect_err("explicit max_tokens disables timeout escalation");
    assert!(matches!(
        error.kind,
        RouterErrorKind::Timeout { timeout_secs: 1 }
    ));
    assert!(error.message.contains("超时"), "{}", error.message);
    assert!(!error.message.contains("被 max_tokens 截断"));
    assert_eq!(error.attempts.len(), 1);
    assert_eq!(mock.requests().len(), 1);
    assert!(started.elapsed() < Duration::from_millis(1400));
}

#[tokio::test]
async fn chat_hedged_member_retries_timeout_and_wins() {
    let primary = MockServer::start_sequence(vec![
        chat_ok("too-late", 1, 1).delayed(Duration::from_millis(1100)),
        chat_ok("primary-recovered", 10, 5),
    ])
    .await;
    let secondary = MockServer::start(chat_ok("secondary", 1, 1)).await;
    let router = catalog(
        vec![
            ("p1", provider(&primary.base, None, 1)),
            ("p2", provider(&secondary.base, None, 5)),
        ],
        vec![
            ("m1", model("p1", "model-one", 0.1, 1, 0.0, 0.0)),
            ("m2", model("p2", "model-two", 0.1, 5, 0.0, 0.0)),
        ],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool")],
    )
    .with_hedge_delay_ms(2_000);

    let result = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("primary succeeds after internal timeout escalation");
    assert_eq!(result.content, "primary-recovered");
    assert_eq!(result.provider, "p1");
    assert_eq!(result.usage.attempts.len(), 1);
    assert!(result.usage.attempts[0].ok);
    assert!(!result.usage.fallback_used);
    assert_eq!(primary.requests().len(), 2);
    assert_eq!(
        secondary.requests().len(),
        0,
        "secondary must not start before the hedge timer"
    );
}

#[tokio::test]
async fn provider_cooldown_skips_auth_billing_failures_and_expires() {
    let p1 = MockServer::start_sequence(vec![
        MockReply::text(402, "insufficient balance secret-body"),
        chat_ok("p1-recovered", 3, 2),
    ])
    .await;
    let p2 =
        MockServer::start_sequence(vec![chat_ok("p2-first", 1, 1), chat_ok("p2-second", 1, 1)])
            .await;
    let router = catalog(
        vec![
            ("p1", provider(&p1.base, Some("sk-p1-secret"), 5)),
            ("p2", provider(&p2.base, Some("sk-p2-secret"), 5)),
        ],
        vec![
            ("m1", model("p1", "model-one", 0.1, 5, 0.0, 0.0)),
            ("m2", model("p2", "model-two", 0.1, 5, 0.0, 0.0)),
        ],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool")],
    )
    .with_provider_cooldown(Duration::from_millis(150));

    // First call: p1 returns 402, p2 succeeds; p1 is marked cooling down.
    let first = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("p2 succeeds after p1 402");
    assert_eq!(first.content, "p2-first");
    assert_eq!(first.provider, "p2");
    assert_eq!(first.usage.attempts.len(), 2);
    assert_eq!(first.usage.attempts[0].status, Some(402));
    assert!(!first.usage.attempts[0].ok);
    assert_eq!(p1.requests().len(), 1);
    assert_eq!(p2.requests().len(), 1);

    // Second call: cooled p1 is skipped without any HTTP request.
    let second = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("p2 still succeeds while p1 is cooled");
    assert_eq!(second.content, "p2-second");
    assert_eq!(second.provider, "p2");
    assert_eq!(second.usage.attempts.len(), 2);
    let skipped = &second.usage.attempts[0];
    assert!(!skipped.ok);
    assert_eq!(skipped.status, None);
    let skipped_error = skipped.error.as_deref().unwrap_or_default();
    assert!(skipped_error.contains("冷却期"), "{skipped_error}");
    assert!(skipped_error.contains("HTTP 402"), "{skipped_error}");
    assert!(!skipped_error.contains("sk-p1-secret"));
    assert!(!skipped_error.contains("secret-body"));
    assert_eq!(
        p1.requests().len(),
        1,
        "p1 must not receive HTTP while cooled"
    );
    assert_eq!(p2.requests().len(), 2);

    // After the cooldown expires p1 is attempted again and clears it on success.
    tokio::time::sleep(Duration::from_millis(220)).await;
    let third = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("p1 succeeds after cooldown expiry");
    assert_eq!(third.content, "p1-recovered");
    assert_eq!(third.provider, "p1");
    assert_eq!(p1.requests().len(), 2);
    assert_eq!(p2.requests().len(), 2);
}

#[tokio::test]
async fn all_cooled_providers_are_still_attempted_to_avoid_deadlock() {
    let p1 = MockServer::start(MockReply::text(402, "balance secret")).await;
    let p2 = MockServer::start(MockReply::text(402, "balance secret")).await;
    let router = catalog(
        vec![
            ("p1", provider(&p1.base, Some("sk-one"), 5)),
            ("p2", provider(&p2.base, Some("sk-two"), 5)),
        ],
        vec![
            ("m1", model("p1", "model-one", 0.1, 5, 0.0, 0.0)),
            ("m2", model("p2", "model-two", 0.1, 5, 0.0, 0.0)),
        ],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool")],
    );

    for round in 1..=2 {
        let error = router
            .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
            .await
            .expect_err("both providers return 402");
        assert!(matches!(error.kind, RouterErrorKind::Http { status: 402 }));
        assert_eq!(error.attempts.len(), 2, "round {round}");
        assert!(
            error
                .attempts
                .iter()
                .all(|attempt| attempt.status == Some(402)),
            "all cooled members must still be attempted: {:?}",
            error.attempts
        );
        assert_eq!(p1.requests().len(), round);
        assert_eq!(p2.requests().len(), round);
    }
}

#[tokio::test]
async fn hedged_pool_skips_cooled_provider_members() {
    let p1 = MockServer::start(MockReply::text(402, "balance secret")).await;
    let p2 =
        MockServer::start_sequence(vec![chat_ok("p2-first", 1, 1), chat_ok("p2-second", 1, 1)])
            .await;
    let router = catalog(
        vec![
            ("p1", provider(&p1.base, Some("sk-one"), 5)),
            ("p2", provider(&p2.base, Some("sk-two"), 5)),
        ],
        vec![
            ("m1", model("p1", "model-one", 0.1, 5, 0.0, 0.0)),
            ("m2", model("p2", "model-two", 0.1, 5, 0.0, 0.0)),
        ],
        vec![("pool", vec!["m1", "m2"])],
        vec![(Role::WorkflowMain, "pool")],
    )
    .with_hedge_delay_ms(100);

    let first = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("hedged p2 succeeds");
    assert_eq!(first.provider, "p2");
    assert_eq!(p1.requests().len(), 1);
    assert_eq!(p2.requests().len(), 1);

    let second = router
        .chat(Role::WorkflowMain, &ChatOptions::new("s", "u"))
        .await
        .expect("hedged p2 still succeeds");
    assert_eq!(second.content, "p2-second");
    assert_eq!(
        p1.requests().len(),
        1,
        "cooled p1 must be skipped in hedged mode"
    );
    assert_eq!(p2.requests().len(), 2);
    assert_eq!(second.usage.attempts.len(), 2);
    assert!(second.usage.attempts[0]
        .error
        .as_deref()
        .unwrap_or_default()
        .contains("冷却期"));
}
