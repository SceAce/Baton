//! Tests for `POST /api/config/provider-models`: model list parsing,
//! credential resolution, error sanitization and no state mutation.

mod common;

use baton::config::{ProviderConfig, ProviderKind};
use common::*;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

async fn post_json(app: &TestApp, body: &Value) -> (u16, Value, String) {
    let response = app
        .client
        .post(format!("{}/api/config/provider-models", app.base))
        .json(body)
        .send()
        .await
        .expect("POST /api/config/provider-models");
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    let value = serde_json::from_str(&text).unwrap_or(Value::Null);
    (status, value, text)
}

struct EnvGuard {
    name: String,
    previous: Option<String>,
}

impl EnvGuard {
    fn set(name: String, value: &str) -> Self {
        let previous = std::env::var(&name).ok();
        std::env::set_var(&name, value);
        Self { name, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(&self.name, value),
            None => std::env::remove_var(&self.name),
        }
    }
}

fn model_ids(body: &Value) -> Vec<String> {
    body["models"]
        .as_array()
        .expect("models array")
        .iter()
        .map(|model| model["id"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_models_parses_sorts_dedups_and_does_not_mutate_state() {
    let mock = MockHttp::start(|_req| {
        MockReply::ok_json(
            json!({
                "object": "list",
                "data": [
                    {"id": "zeta-model", "owned_by": "org-z", "created": 1700000003_i64},
                    {"id": "alpha-model"},
                    {"id": "beta-model", "owned_by": "", "created": 1700000001_i64},
                    {"id": "alpha-model", "owned_by": "duplicate-owner"},
                    {"id": ""},
                    {"id": "   "},
                    {"owned_by": "missing-id"},
                    {"id": 42},
                    {"id": "  spaced-id  ", "owned_by": " spaced-org "}
                ]
            })
            .to_string(),
        )
    })
    .await;
    let app = TestApp::new().await;
    let (status, before) = app.get_raw("/api/config").await;
    assert_eq!(status, 200, "GET config failed: {before}");

    const EPHEMERAL_KEY: &str = "ephemeral-provider-key-8472";
    let (status, body, text) = post_json(
        &app,
        &json!({
            "provider": "temporary-provider",
            "base_url": format!("{}/v1", mock.base),
            "api_key": EPHEMERAL_KEY,
            "timeout_secs": 5,
            "kind": "openai_compatible"
        }),
    )
    .await;
    assert_eq!(status, 200, "provider-models failed: {text}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["provider"], "temporary-provider");
    assert_eq!(body["count"], 4, "{body}");
    assert_eq!(
        model_ids(&body),
        vec!["alpha-model", "beta-model", "spaced-id", "zeta-model"]
    );
    assert!(body["models"][0]["owned_by"].is_null(), "{body}");
    assert!(body["models"][0]["created"].is_null(), "{body}");
    assert!(body["models"][1]["owned_by"].is_null(), "{body}");
    assert_eq!(body["models"][1]["created"], 1700000001_i64);
    assert_eq!(body["models"][2]["owned_by"], "spaced-org");
    assert_eq!(body["models"][3]["owned_by"], "org-z");
    assert_eq!(body["models"][3]["created"], 1700000003_i64);
    assert!(!text.contains(EPHEMERAL_KEY), "response leaked key: {text}");

    let captured = mock.requests();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].method, "GET");
    assert_eq!(captured[0].path, "/v1/models");
    let expected_auth = format!("Bearer {EPHEMERAL_KEY}");
    assert_eq!(
        captured[0].header("authorization"),
        Some(expected_auth.as_str())
    );
    assert_eq!(captured[0].header("user-agent"), Some("Baton/0.1"));
    assert_eq!(captured[0].header("accept"), Some("application/json"));

    // No configuration, file or runtime state was changed by the request.
    let (status, after) = app.get_raw("/api/config").await;
    assert_eq!(status, 200);
    assert_eq!(before, after, "provider-models must not mutate config view");
    assert!(
        scan_dir_for_text(app.data_dir(), EPHEMERAL_KEY).is_empty(),
        "ephemeral key must not be persisted"
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_models_uses_saved_provider_key_and_base_url() {
    let mock = MockHttp::start(|_req| {
        MockReply::ok_json(json!({"data": [{"id": "saved-model", "owned_by": "cszx"}]}).to_string())
    })
    .await;
    let saved_base = format!("{}/v1", mock.base);
    let app = TestApp::with_scripted(ScriptedPlanner::new(), move |cfg| {
        cfg.providers.insert(
            "cszx".to_string(),
            ProviderConfig {
                kind: ProviderKind::OpenAiCompatible,
                base_url: saved_base.clone(),
                api_key: Some("saved-provider-key-555".to_string()),
                api_key_env: None,
                timeout_secs: 45,
            },
        );
    })
    .await;

    let (status, body, text) = post_json(&app, &json!({"provider": "cszx"})).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["provider"], "cszx");
    assert_eq!(body["count"], 1);
    assert_eq!(model_ids(&body), vec!["saved-model"]);
    assert!(!text.contains("saved-provider-key-555"));

    let captured = mock.requests();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].path, "/v1/models");
    assert_eq!(
        captured[0].header("authorization"),
        Some("Bearer saved-provider-key-555")
    );
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_models_resolves_api_key_env_and_rejects_raw_key_in_env() {
    let mock = MockHttp::start(|_req| {
        MockReply::ok_json(json!({"data": [{"id": "env-model"}]}).to_string())
    })
    .await;
    let app = TestApp::new().await;
    let env_name = format!(
        "BATON_TEST_PROVIDER_MODELS_KEY_{}_{}",
        std::process::id(),
        unique_suffix()
    );
    let _guard = EnvGuard::set(env_name.clone(), "env-provider-key-777");

    let (status, body, text) = post_json(
        &app,
        &json!({
            "base_url": mock.base,
            "api_key_env": env_name,
            "timeout_secs": 5
        }),
    )
    .await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["provider"], "custom");
    assert_eq!(model_ids(&body), vec!["env-model"]);
    assert!(!text.contains("env-provider-key-777"));
    let captured = mock.requests();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].path, "/v1/models");
    assert_eq!(
        captured[0].header("authorization"),
        Some("Bearer env-provider-key-777")
    );

    // A raw secret pasted into api_key_env is rejected before any request.
    let after_env_requests = mock.request_count();
    let (status, body, text) = post_json(
        &app,
        &json!({
            "base_url": mock.base,
            "api_key_env": "sk-raw-secret-not-an-env-name"
        }),
    )
    .await;
    assert_eq!(status, 400, "{text}");
    assert_eq!(err_code(&body), "invalid_provider_request");
    assert_eq!(mock.request_count(), after_env_requests);

    // An unset environment variable yields a clear 400 without hitting upstream.
    let (status, body, _text) = post_json(
        &app,
        &json!({
            "base_url": mock.base,
            "api_key_env": "BATON_TEST_DEFINITELY_UNSET_PROVIDER_KEY"
        }),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "invalid_provider_request");
    assert_eq!(mock.request_count(), after_env_requests);
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_models_empty_list_is_ok() {
    let mock = MockHttp::start(|_req| MockReply::ok_json(json!({"data": []}).to_string())).await;
    let app = TestApp::new().await;
    let (status, body, text) =
        post_json(&app, &json!({"base_url": mock.base, "timeout_secs": 5})).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["count"], 0);
    assert_eq!(body["models"], json!([]));
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_models_caps_result_at_1000_sorted_ids() {
    let mock = MockHttp::start(|_req| {
        let data: Vec<Value> = (0..1100)
            .rev()
            .map(|index| json!({"id": format!("model-{index:04}")}))
            .collect();
        MockReply::ok_json(json!({"data": data}).to_string())
    })
    .await;
    let app = TestApp::new().await;
    let (status, body, text) =
        post_json(&app, &json!({"base_url": mock.base, "timeout_secs": 5})).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["count"], 1000);
    let ids = model_ids(&body);
    assert_eq!(ids.len(), 1000);
    assert_eq!(ids.first().map(String::as_str), Some("model-0000"));
    assert_eq!(ids.last().map(String::as_str), Some("model-0999"));
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_models_does_not_follow_redirects() {
    let target = MockHttp::start(|_req| {
        MockReply::ok_json(json!({"data": [{"id": "redirect-target-secret"}]}).to_string())
    })
    .await;
    let target_base = target.base.clone();
    let redirector = MockHttp::start(move |_req| MockReply {
        status: 302,
        content_type: "text/plain".to_string(),
        body: format!(r#"<a href="{target_base}/v1/models">redirect</a>"#),
    })
    .await;
    let app = TestApp::new().await;
    let (status, body, text) = post_json(
        &app,
        &json!({"base_url": redirector.base, "timeout_secs": 5}),
    )
    .await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(body["ok"], false, "{body}");
    assert!(
        body["error"].as_str().unwrap_or_default().contains("302"),
        "{body}"
    );
    assert_eq!(target.request_count(), 0, "redirect must not be followed");
    assert!(!text.contains("redirect-target-secret"));
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_models_sanitizes_upstream_errors() {
    let app = TestApp::new().await;

    let unauthorized = MockHttp::start(|_req| {
        MockReply::json(401, r#"{"error":{"message":"upstream-secret-body-401"}}"#)
    })
    .await;
    let (status, body, text) = post_json(
        &app,
        &json!({
            "base_url": unauthorized.base,
            "api_key": "secret-key-401",
            "timeout_secs": 5
        }),
    )
    .await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(body["ok"], false, "{body}");
    let error = body["error"].as_str().unwrap_or_default();
    assert!(error.contains("401"), "{error}");
    assert!(!text.contains("upstream-secret-body-401"), "{text}");
    assert!(!text.contains("secret-key-401"), "{text}");

    let server_error =
        MockHttp::start(|_req| MockReply::text(500, "upstream-secret-body-500")).await;
    let (status, body, text) = post_json(
        &app,
        &json!({"base_url": server_error.base, "timeout_secs": 5}),
    )
    .await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(body["ok"], false);
    assert!(body["error"].as_str().unwrap_or_default().contains("500"));
    assert!(!text.contains("upstream-secret-body-500"));

    let bad_json = MockHttp::start(|_req| MockReply::text(200, "not-json-secret-body")).await;
    let (status, body, text) =
        post_json(&app, &json!({"base_url": bad_json.base, "timeout_secs": 5})).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(body["ok"], false);
    assert!(body["error"].as_str().unwrap_or_default().contains("JSON"));
    assert!(!text.contains("not-json-secret-body"));

    let missing_data = MockHttp::start(|_req| {
        MockReply::ok_json(r#"{"error":{"message":"secret-body-missing-data"}}"#)
    })
    .await;
    let (status, body, text) = post_json(
        &app,
        &json!({"base_url": missing_data.base, "timeout_secs": 5}),
    )
    .await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(body["ok"], false);
    assert!(
        body["error"].as_str().unwrap_or_default().contains("data"),
        "{body}"
    );
    assert!(!text.contains("secret-body-missing-data"));

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_models_reports_timeout_without_leaking() {
    let slow = MockHttp::start(|_req| {
        std::thread::sleep(Duration::from_millis(1300));
        MockReply::ok_json(r#"{"data":[{"id":"slow-secret-model"}]}"#)
    })
    .await;
    let app = TestApp::new().await;
    let started = Instant::now();
    let (status, body, text) = post_json(
        &app,
        &json!({
            "base_url": slow.base,
            "api_key": "timeout-secret-key",
            "timeout_secs": 1
        }),
    )
    .await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(body["ok"], false, "{body}");
    assert!(
        body["error"].as_str().unwrap_or_default().contains("超时"),
        "{body}"
    );
    assert!(started.elapsed() < Duration::from_millis(2500));
    assert!(!text.contains("timeout-secret-key"));
    assert!(!text.contains("slow-secret-model"));
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_models_validates_request_fields() {
    let mock = MockHttp::start(|_req| {
        MockReply::ok_json(json!({"data": [{"id": "should-not-be-called"}]}).to_string())
    })
    .await;
    let app = TestApp::new().await;

    let cases = vec![
        json!({}),
        json!({"provider": "ghost"}),
        json!({"base_url": "ftp://example.com/v1"}),
        json!({"base_url": "not a url"}),
        json!({"base_url": mock.base, "timeout_secs": 0}),
        json!({"base_url": mock.base, "timeout_secs": 301}),
        json!({"base_url": mock.base, "kind": "anthropic"}),
    ];
    for case in cases {
        let (status, body, text) = post_json(&app, &case).await;
        assert_eq!(status, 400, "case {case} should be 400, got {text}");
        assert_eq!(err_code(&body), "invalid_provider_request", "case {case}");
    }

    let malformed = app
        .client
        .post(format!("{}/api/config/provider-models", app.base))
        .header("content-type", "application/json")
        .body("{not-json")
        .send()
        .await
        .expect("malformed request");
    assert_eq!(malformed.status().as_u16(), 400);
    let body: Value =
        serde_json::from_str(&malformed.text().await.unwrap_or_default()).unwrap_or(Value::Null);
    assert_eq!(err_code(&body), "invalid_json");

    assert_eq!(
        mock.request_count(),
        0,
        "invalid requests must not hit upstream"
    );
    app.shutdown().await;
}
