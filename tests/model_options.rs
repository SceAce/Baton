//! End-to-end tests for model context/output/reasoning options through the
//! configuration HTTP API.

mod common;

use common::*;
use serde_json::{json, Value};

async fn put_config(app: &TestApp, body: &Value) -> (u16, Value) {
    let response = app
        .client
        .put(format!("{}/api/config", app.base))
        .json(body)
        .send()
        .await
        .expect("PUT /api/config");
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    let value = serde_json::from_str(&text).unwrap_or(Value::Null);
    (status, value)
}

fn model_view<'a>(body: &'a Value, name: &str) -> &'a Value {
    let view = body.get("config").unwrap_or(body);
    view["models"]
        .as_array()
        .and_then(|models| models.iter().find(|model| model["name"] == name))
        .unwrap_or_else(|| panic!("model {name} missing from config view: {body}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_api_roundtrips_and_validates_model_options() {
    let app = TestApp::new().await;

    let (status, body) = put_config(
        &app,
        &json!({
            "providers": {
                "p1": {"base_url": "http://127.0.0.1:1234/v1", "timeout_secs": 30}
            },
            "models": {
                "m1": {
                    "provider": "p1",
                    "model": "chat-model",
                    "max_tokens": 4096,
                    "context_length": 32768,
                    "reasoning_effort": " MEDIUM "
                }
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "PUT config failed: {body}");
    assert_eq!(model_view(&body, "m1")["max_tokens"], 4096);
    assert_eq!(model_view(&body, "m1")["context_length"], 32768);
    assert_eq!(model_view(&body, "m1")["reasoning_effort"], "medium");

    let (status, got) = app.get_raw("/api/config").await;
    assert_eq!(status, 200);
    assert_eq!(model_view(&got, "m1")["max_tokens"], 4096);
    assert_eq!(model_view(&got, "m1")["context_length"], 32768);
    assert_eq!(model_view(&got, "m1")["reasoning_effort"], "medium");

    let config_path = app.data_dir().join("config.toml");
    let text = std::fs::read_to_string(&config_path).expect("read config.toml");
    let persisted: toml::Value = toml::from_str(&text).expect("valid TOML");
    assert_eq!(
        persisted["models"]["m1"]["max_tokens"].as_integer(),
        Some(4096)
    );
    assert_eq!(
        persisted["models"]["m1"]["context_length"].as_integer(),
        Some(32768)
    );
    assert_eq!(
        persisted["models"]["m1"]["reasoning_effort"].as_str(),
        Some("medium")
    );

    // Partial update preserves unspecified fields.
    let (status, body) = put_config(&app, &json!({"models": {"m1": {"max_tokens": 1024}}})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(model_view(&body, "m1")["max_tokens"], 1024);
    assert_eq!(model_view(&body, "m1")["context_length"], 32768);
    assert_eq!(model_view(&body, "m1")["reasoning_effort"], "medium");

    // Explicit null clears fields and removes TOML keys.
    let (status, body) = put_config(
        &app,
        &json!({
            "models": {
                "m1": {
                    "max_tokens": null,
                    "context_length": null,
                    "reasoning_effort": null
                }
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(model_view(&body, "m1")["max_tokens"].is_null());
    assert!(model_view(&body, "m1")["context_length"].is_null());
    assert!(model_view(&body, "m1")["reasoning_effort"].is_null());
    let text = std::fs::read_to_string(&config_path).expect("read config.toml");
    let persisted: toml::Value = toml::from_str(&text).expect("valid TOML");
    let entry = persisted["models"]["m1"].as_table().expect("model table");
    assert!(!entry.contains_key("max_tokens"));
    assert!(!entry.contains_key("context_length"));
    assert!(!entry.contains_key("reasoning_effort"));

    for (payload, needle) in [
        (
            json!({"models": {"m1": {"reasoning_effort": "extreme"}}}),
            "models.m1.reasoning_effort 必须是 none/minimal/low/medium/high 之一",
        ),
        (
            json!({"models": {"m1": {"context_length": 0}}}),
            "models.m1.context_length 必须大于 0",
        ),
        (
            json!({"models": {"m1": {"context_length": 10_000_001}}}),
            "models.m1.context_length 不能超过 10000000",
        ),
        (
            json!({"models": {"m1": {"max_tokens": 0}}}),
            "models.m1.max_tokens 必须大于 0",
        ),
        (
            json!({"models": {"m1": {"max_tokens": 1_000_001}}}),
            "models.m1.max_tokens 不能超过 1000000",
        ),
    ] {
        let (status, body) = put_config(&app, &payload).await;
        assert_eq!(status, 400, "payload {payload}: {body}");
        let message = body["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(needle), "payload {payload}: {message}");
    }

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_put_hot_updates_capabilities_and_problem_state() {
    let app = TestApp::new().await;
    let created = app.create(CreateReq::new("能力热更新")).await;
    let pid = created.problem_id.clone();

    let (status, initial_caps) = app.get_raw("/api/capabilities").await;
    assert_eq!(status, 200, "{initial_caps}");
    assert_eq!(initial_caps["workflow"]["mode"], "mock");
    assert_eq!(initial_caps["fingerprint"]["mode"], "local");
    assert_eq!(initial_caps["search"]["mode"], "unconfigured");

    let (status, body) = put_config(
        &app,
        &json!({
            "providers": {
                "hot-provider": {"base_url": "http://127.0.0.1:9/v1", "timeout_secs": 5}
            },
            "models": {
                "hot-chat": {"provider": "hot-provider", "model": "chat-model"},
                "hot-embed": {"provider": "hot-provider", "model": "embed-model"}
            },
            "roles": {"workflow_main": "hot-chat", "embedding": "hot-embed"},
            "search": {
                "provider": "searxng",
                "base_url": "http://127.0.0.1:9/search",
                "max_results": 12
            },
            "fingerprint": {
                "mode": "embedding",
                "base_url": "http://127.0.0.1:9/v1",
                "model": "embed-model",
                "api_key_env": "BATON_TEST_FP_KEY_ENV"
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "PUT config failed: {body}");
    let cfg = body.get("config").unwrap_or(&body);
    assert_eq!(cfg["search"]["max_results"], 12);
    assert_eq!(
        cfg["search"]["count"], 12,
        "search count must follow an updated max_results"
    );
    assert_eq!(cfg["fingerprint"]["api_key_env"], "BATON_TEST_FP_KEY_ENV");

    let (status, caps) = app.get_raw("/api/capabilities").await;
    assert_eq!(status, 200, "{caps}");
    assert_eq!(caps["workflow"]["mode"], "real");
    assert_eq!(caps["workflow"]["configured"], true);
    assert_eq!(caps["search"]["mode"], "searxng");
    assert_eq!(caps["search"]["configured"], true);
    assert_eq!(caps["fingerprint"]["mode"], "embedding");
    assert_eq!(caps["fingerprint"]["configured"], true);

    let (status, state_json) = app.get_raw(&format!("/api/problems/{pid}")).await;
    assert_eq!(status, 200, "{state_json}");
    assert_eq!(state_json["capabilities"]["workflow"]["mode"], "real");
    assert_eq!(state_json["capabilities"]["workflow"]["configured"], true);
    assert_eq!(state_json["capabilities"]["search"]["mode"], "searxng");
    assert_eq!(state_json["capabilities"]["search"]["configured"], true);
    assert_eq!(
        state_json["capabilities"]["fingerprint"]["mode"],
        "embedding"
    );
    assert_eq!(
        state_json["capabilities"]["fingerprint"]["configured"],
        true
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_test_uses_model_reasoning_effort_max_tokens_override_and_no_context_length() {
    let mock = MockHttp::start(|request| {
        assert_eq!(request.path, "/v1/chat/completions");
        MockReply::ok_json(
            json!({
                "choices": [{"message": {"role": "assistant", "content": "OK"}}],
                "usage": {"prompt_tokens": 5, "completion_tokens": 1}
            })
            .to_string(),
        )
    })
    .await;
    let app = TestApp::new().await;
    let (status, body) = put_config(
        &app,
        &json!({
            "providers": {
                "p1": {"base_url": format!("{}/v1", mock.base), "timeout_secs": 10}
            },
            "models": {
                "m1": {
                    "provider": "p1",
                    "model": "chat-model",
                    "max_tokens": 512,
                    "context_length": 16000,
                    "reasoning_effort": "high"
                }
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "PUT config failed: {body}");

    let (status, result) = app
        .post_json_raw(
            "/api/config/test",
            &json!({"target": "model", "name": "m1"}),
        )
        .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["model"], "chat-model");

    let captured = mock.requests();
    assert_eq!(captured.len(), 1);
    let request_body = captured[0].body_json();
    assert_eq!(request_body["model"], "chat-model");
    // Config connectivity tests keep their explicit 1024-token override.
    assert_eq!(request_body["max_tokens"], 1024);
    assert_eq!(request_body["reasoning_effort"], "high");
    assert!(
        request_body.get("context_length").is_none(),
        "context_length must stay Baton-side"
    );

    app.shutdown().await;
}
