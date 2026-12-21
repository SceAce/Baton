//! End-to-end tests for saved model configuration profiles:
//! list/create/update/delete/apply, secret redaction, 0600 persistence and
//! active-profile computation against the live effective configuration.

mod common;

use baton::config::{ModelConfig, PoolConfig, ProviderConfig, ProviderKind};
use baton::config_profiles::{model_profiles_path, MAX_PROFILES, MAX_PROFILE_FILE_BYTES};
use common::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tokio::sync::Mutex;

static TEST_LOCK: Mutex<()> = Mutex::const_new(());

const SECRET_A: &str = "sk-alpha-secret-should-not-leak";
const SECRET_B: &str = "sk-beta-secret-should-not-leak";
const SECRET_CHANGED: &str = "sk-alpha-changed-secret-should-not-leak";

fn encode_segment(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn profile_url(name: &str) -> String {
    format!("/api/config/profiles/{}", encode_segment(name))
}

fn apply_url(name: &str) -> String {
    format!("{}/apply", profile_url(name))
}

async fn read_json(resp: reqwest::Response) -> (u16, Value) {
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn put_json(app: &TestApp, path: &str, body: &Value) -> (u16, Value) {
    let resp = app
        .client
        .put(format!("{}{}", app.base, path))
        .json(body)
        .send()
        .await
        .unwrap_or_else(|e| panic!("PUT {path} failed: {e}"));
    read_json(resp).await
}

async fn delete_json(app: &TestApp, path: &str) -> (u16, Value) {
    let resp = app
        .client
        .delete(format!("{}{}", app.base, path))
        .send()
        .await
        .unwrap_or_else(|e| panic!("DELETE {path} failed: {e}"));
    read_json(resp).await
}

async fn create_profile(app: &TestApp, body: &Value) -> (u16, Value) {
    app.post_json_raw("/api/config/profiles", body).await
}

async fn apply_profile(app: &TestApp, name: &str) -> (u16, Value) {
    app.post_json_raw(&apply_url(name), &json!({})).await
}

fn error_code(body: &Value) -> &str {
    body.get("error")
        .and_then(|err| err.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn error_message(body: &Value) -> &str {
    body.get("error")
        .and_then(|err| err.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn find_profile<'a>(body: &'a Value, name: &str) -> &'a Value {
    body.get("profiles")
        .and_then(Value::as_array)
        .and_then(|profiles| profiles.iter().find(|profile| profile["name"] == name))
        .unwrap_or_else(|| panic!("profile {name} missing from {body}"))
}

fn profile_path(app: &TestApp) -> PathBuf {
    model_profiles_path(&app.state.config_runtime.effective_snapshot())
}

fn config_path(app: &TestApp) -> PathBuf {
    app.state.config.config_file_path()
}

#[cfg(unix)]
fn assert_mode_600(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)
        .unwrap_or_else(|e| panic!("stat {}: {e}", path.display()))
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "{} must be 0600", path.display());
}

fn read_toml(path: &Path) -> toml::Value {
    let text =
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    toml::from_str(&text).unwrap_or_else(|e| panic!("parse TOML {}: {e}", path.display()))
}

fn model_json_value(provider: &str, model: &str) -> Value {
    json!({
        "provider": provider,
        "model": model,
        "temperature": 0.1,
        "max_tokens": 2048,
        "context_length": 8000,
        "reasoning_effort": "low",
        "input_cost_per_1k": 0.0,
        "output_cost_per_1k": 0.0,
        "timeout_secs": 30
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_from_current_lists_active_and_persists_secrets_0600() {
    let _guard = TEST_LOCK.lock().await;
    let app = TestApp::with_scripted(ScriptedPlanner::new(), |cfg| {
        cfg.providers.insert(
            "alpha".to_string(),
            ProviderConfig {
                kind: ProviderKind::OpenAiCompatible,
                base_url: "http://127.0.0.1:19001/v1".to_string(),
                api_key: Some(SECRET_A.to_string()),
                api_key_env: Some("ALPHA_KEY".to_string()),
                timeout_secs: 37,
            },
        );
        cfg.models.insert(
            "m-alpha".to_string(),
            ModelConfig {
                provider: "alpha".to_string(),
                model: "model-a".to_string(),
                temperature: 0.2,
                max_tokens: Some(2048),
                context_length: Some(32000),
                reasoning_effort: Some("medium".to_string()),
                input_cost_per_1k: 0.1,
                output_cost_per_1k: 0.2,
                timeout_secs: 40,
            },
        );
        cfg.pools.insert(
            "daily".to_string(),
            PoolConfig {
                members: vec!["m-alpha".to_string()],
            },
        );
        cfg.roles.workflow_main = Some("daily".to_string());
        cfg.roles.exploration = Some("m-alpha".to_string());
        cfg.roles.dialogue_organizer = Some("m-alpha".to_string());
        cfg.roles.dialogue_reasoning = Some("m-alpha".to_string());
    })
    .await;
    let path = profile_path(&app);
    assert_eq!(path, app.data_dir().join("model_profiles.toml"));

    // Missing file is an empty list and is not created by reads.
    let (status, body) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["count"], 0);
    assert_eq!(body["profiles"], json!([]));
    assert!(!path.exists());
    assert!(!config_path(&app).exists());

    // Snapshot the current saved catalog (including secrets).
    let (status, body) = create_profile(&app, &json!({"name": "高速方案"})).await;
    assert_eq!(status, 201, "create failed: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["created"], true);
    assert_eq!(body["overwritten"], false);
    let profile = &body["profile"];
    assert_eq!(profile["name"], "高速方案");
    assert_eq!(profile["description"], "");
    assert_eq!(profile["active"], true);
    assert_eq!(profile["provider_count"], 1);
    assert_eq!(profile["model_count"], 1);
    assert_eq!(profile["pool_count"], 1);
    assert_eq!(profile["provider_names"], json!(["alpha"]));
    assert_eq!(profile["model_names"], json!(["m-alpha"]));
    assert_eq!(profile["pool_names"], json!(["daily"]));
    assert_eq!(profile["roles"]["workflow_main"], "daily");
    assert_eq!(profile["roles"]["exploration"], "m-alpha");
    assert_eq!(profile["roles"]["dialogue_organizer"], "m-alpha");
    assert_eq!(profile["roles"]["dialogue_reasoning"], "m-alpha");
    assert!(profile["roles"]["embedding"].is_null());
    assert!(!profile["created_at"].as_str().unwrap_or("").is_empty());
    assert!(!profile["updated_at"].as_str().unwrap_or("").is_empty());
    assert!(
        !body.to_string().contains(SECRET_A),
        "secret leaked in POST response"
    );
    assert!(
        !config_path(&app).exists(),
        "profile save must not write config.toml"
    );

    // File exists with 0600 and stores the full catalog + secret.
    assert!(path.is_file());
    #[cfg(unix)]
    assert_mode_600(&path);
    let stored = read_toml(&path);
    let stored_profile = &stored["profiles"]["高速方案"];
    assert_eq!(
        stored_profile["providers"]["alpha"]["api_key"].as_str(),
        Some(SECRET_A)
    );
    assert_eq!(
        stored_profile["providers"]["alpha"]["api_key_env"].as_str(),
        Some("ALPHA_KEY")
    );
    assert_eq!(
        stored_profile["providers"]["alpha"]["timeout_secs"].as_integer(),
        Some(37)
    );
    assert_eq!(
        stored_profile["models"]["m-alpha"]["max_tokens"].as_integer(),
        Some(2048)
    );
    assert_eq!(
        stored_profile["models"]["m-alpha"]["context_length"].as_integer(),
        Some(32000)
    );
    assert_eq!(
        stored_profile["models"]["m-alpha"]["reasoning_effort"].as_str(),
        Some("medium")
    );
    assert_eq!(
        stored_profile["pools"]["daily"]["members"]
            .as_array()
            .map(|members| members
                .iter()
                .filter_map(|m| m.as_str())
                .collect::<Vec<_>>()),
        Some(vec!["m-alpha"])
    );
    assert_eq!(
        stored_profile["roles"]["workflow_main"].as_str(),
        Some("daily")
    );

    // List matches metadata, never exposes secrets.
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["count"], 1);
    let listed = find_profile(&list, "高速方案");
    assert_eq!(listed["active"], true);
    assert_eq!(listed["provider_count"], 1);
    assert!(
        !list.to_string().contains(SECRET_A),
        "secret leaked in GET list"
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_with_config_payload_validates_and_only_saves_model_catalog() {
    let _guard = TEST_LOCK.lock().await;
    let app = TestApp::new().await;

    // Save baseline config A through the normal config API.
    let (status, body) = put_json(
        &app,
        "/api/config",
        &json!({
            "providers": {
                "alpha": {
                    "base_url": "http://127.0.0.1:19011/v1",
                    "api_key": SECRET_A,
                    "timeout_secs": 30
                }
            },
            "models": {
                "m-alpha": model_json_value("alpha", "model-a")
            },
            "pools": {"daily": ["m-alpha"]},
            "roles": {
                "workflow_main": "daily",
                "exploration": "m-alpha",
                "dialogue_organizer": null,
                "dialogue_reasoning": null,
                "embedding": null
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "PUT baseline failed: {body}");
    let config_before = std::fs::read(config_path(&app)).expect("config.toml");

    // Create profile B from a full PUT-style config payload. Existing provider
    // key is preserved when omitted; new provider key is stored.
    let (status, body) = create_profile(
        &app,
        &json!({
            "name": "方案 B",
            "description": "第二个方案",
            "config": {
                "server": {"bind": "127.0.0.1:9999"},
                "limits": {"max_workers": 3, "max_rounds_per_problem": 12},
                "providers": {
                    "alpha": {
                        "base_url": "http://127.0.0.1:19011/v1",
                        "api_key": "",
                        "timeout_secs": 30
                    },
                    "beta": {
                        "base_url": "http://127.0.0.1:19022/v1",
                        "api_key": SECRET_B,
                        "timeout_secs": 45
                    }
                },
                "models": {
                    "m-alpha": model_json_value("alpha", "model-a"),
                    "m-beta": {
                        "provider": "beta",
                        "model": "model-b",
                        "temperature": 0.3,
                        "max_tokens": 4096,
                        "context_length": 64000,
                        "reasoning_effort": "high",
                        "input_cost_per_1k": 0.5,
                        "output_cost_per_1k": 1.5,
                        "timeout_secs": 45
                    }
                },
                "pools": {"daily": ["m-alpha"], "beta-pool": ["m-beta"]},
                "roles": {
                    "workflow_main": "beta-pool",
                    "exploration": "m-beta",
                    "dialogue_organizer": "m-alpha",
                    "dialogue_reasoning": "m-beta",
                    "embedding": "m-beta"
                },
                "search": {"max_results": 4, "count": 4, "timeout_secs": 12},
                "fingerprint": {
                    "mode": "local",
                    "min_score": 0.33,
                    "max_candidates": 2,
                    "timeout_secs": 11
                }
            }
        }),
    )
    .await;
    assert_eq!(status, 201, "create B failed: {body}");
    assert_eq!(body["created"], true);
    assert_eq!(body["overwritten"], false);
    let profile = &body["profile"];
    assert_eq!(profile["name"], "方案 B");
    assert_eq!(profile["description"], "第二个方案");
    assert_eq!(profile["active"], false);
    assert_eq!(profile["provider_count"], 2);
    assert_eq!(profile["model_count"], 2);
    assert_eq!(profile["pool_count"], 2);
    assert_eq!(profile["provider_names"], json!(["alpha", "beta"]));
    assert_eq!(profile["model_names"], json!(["m-alpha", "m-beta"]));
    assert_eq!(profile["pool_names"], json!(["beta-pool", "daily"]));
    assert_eq!(profile["roles"]["workflow_main"], "beta-pool");
    assert_eq!(profile["roles"]["dialogue_reasoning"], "m-beta");
    assert_eq!(profile["roles"]["embedding"], "m-beta");
    let body_text = body.to_string();
    assert!(!body_text.contains(SECRET_A) && !body_text.contains(SECRET_B));

    // config.toml and the live config are untouched.
    let config_after = std::fs::read(config_path(&app)).expect("config.toml");
    assert_eq!(
        config_after, config_before,
        "profile save must not rewrite config.toml"
    );
    let (status, current) = app.get_raw("/api/config").await;
    assert_eq!(status, 200);
    assert_eq!(current["providers"].as_array().map(Vec::len), Some(1));
    assert_eq!(current["providers"][0]["name"], "alpha");
    assert_eq!(current["models"].as_array().map(Vec::len), Some(1));
    assert_eq!(current["models"][0]["name"], "m-alpha");
    assert_eq!(current["limits"]["max_workers"], 5);
    assert_eq!(current["search"]["timeout_secs"], 15);

    // Profile file stores both secrets and only the model catalog.
    let stored = read_toml(&profile_path(&app));
    let stored_profile = &stored["profiles"]["方案 B"];
    assert_eq!(
        stored_profile["providers"]["alpha"]["api_key"].as_str(),
        Some(SECRET_A),
        "omitted/blank existing api_key must be preserved"
    );
    assert_eq!(
        stored_profile["providers"]["beta"]["api_key"].as_str(),
        Some(SECRET_B)
    );
    assert_eq!(
        stored_profile["models"]["m-beta"]["context_length"].as_integer(),
        Some(64000)
    );
    assert_eq!(
        stored_profile["models"]["m-beta"]["reasoning_effort"].as_str(),
        Some("high")
    );
    assert_eq!(
        stored_profile["roles"]["dialogue_organizer"].as_str(),
        Some("m-alpha")
    );
    let profile_table = stored_profile.as_table().expect("profile table");
    assert!(!profile_table.contains_key("server"));
    assert!(!profile_table.contains_key("limits"));
    assert!(!profile_table.contains_key("search"));
    assert!(!profile_table.contains_key("fingerprint"));
    #[cfg(unix)]
    assert_mode_600(&profile_path(&app));

    // List never exposes secrets and marks B inactive.
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["count"], 1);
    assert_eq!(find_profile(&list, "方案 B")["active"], false);
    let list_text = list.to_string();
    assert!(!list_text.contains(SECRET_A) && !list_text.contains(SECRET_B));

    // Invalid config payloads are rejected with 400 invalid_profile and no
    // profile is created; secrets are not echoed.
    let invalid_cases = [
        json!({
            "name": "坏方案",
            "config": {
                "providers": {
                    "p": {"base_url": "not-a-url", "api_key": "sk-should-not-leak"}
                }
            }
        }),
        json!({
            "name": "坏方案2",
            "config": {
                "models": {"m": {"provider": "missing", "model": "x"}}
            }
        }),
        json!({
            "name": "坏方案3",
            "config": {
                "providers": {
                    "p": {
                        "base_url": "http://127.0.0.1:1/v1",
                        "api_key_env": "sk-should-not-leak"
                    }
                }
            }
        }),
    ];
    for payload in invalid_cases {
        let (status, response) = create_profile(&app, &payload).await;
        assert_eq!(status, 400, "payload {payload}: {response}");
        assert_eq!(error_code(&response), "invalid_profile");
        assert!(!error_message(&response).contains("sk-should-not-leak"));
        assert!(!error_message(&response).contains(SECRET_A));
        assert!(!response.to_string().contains("sk-should-not-leak"));
    }
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200);
    assert_eq!(
        list["count"], 1,
        "invalid creates must not persist profiles"
    );

    // Description > 500 chars is rejected.
    let (status, response) = create_profile(
        &app,
        &json!({"name": "长描述", "description": "x".repeat(501)}),
    )
    .await;
    assert_eq!(status, 400, "{response}");
    assert_eq!(error_code(&response), "invalid_profile");

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overwrite_update_validation_and_delete_lifecycle() {
    let _guard = TEST_LOCK.lock().await;
    let app = TestApp::new().await;

    let (status, body) = create_profile(&app, &json!({"name": "p1", "description": "first"})).await;
    assert_eq!(status, 201, "{body}");
    let created_at = body["profile"]["created_at"]
        .as_str()
        .expect("created_at")
        .to_string();
    assert_eq!(body["profile"]["active"], true);

    // Duplicate without overwrite -> 409 profile_exists, original preserved.
    let (status, body) = create_profile(&app, &json!({"name": "p1"})).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(error_code(&body), "profile_exists");
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200);
    assert_eq!(find_profile(&list, "p1")["description"], "first");

    // Overwrite replaces content/description/updated_at but keeps created_at.
    let (status, body) = create_profile(
        &app,
        &json!({
            "name": "p1",
            "description": "second",
            "overwrite": true,
            "config": {
                "providers": {
                    "p": {
                        "base_url": "http://127.0.0.1:19033/v1",
                        "api_key": "sk-overwrite-secret"
                    }
                },
                "models": {
                    "m": {
                        "provider": "p",
                        "model": "x",
                        "max_tokens": 512
                    }
                },
                "pools": {"pool": ["m"]},
                "roles": {
                    "workflow_main": "pool",
                    "exploration": null,
                    "dialogue_organizer": null,
                    "dialogue_reasoning": null,
                    "embedding": null
                }
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "overwrite failed: {body}");
    assert_eq!(body["created"], false);
    assert_eq!(body["overwritten"], true);
    assert_eq!(body["profile"]["description"], "second");
    assert_eq!(body["profile"]["created_at"], created_at);
    assert_eq!(body["profile"]["active"], false);
    assert_eq!(body["profile"]["provider_names"], json!(["p"]));
    assert!(!body.to_string().contains("sk-overwrite-secret"));

    // Overwrite of a missing name creates it.
    let (status, body) = create_profile(
        &app,
        &json!({"name": "new-one", "overwrite": true, "description": "n"}),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["created"], true);
    assert_eq!(body["overwritten"], false);
    assert_eq!(body["profile"]["active"], true);

    // PUT description only; catalog/created_at preserved.
    let url = profile_url("p1");
    let (status, body) = put_json(&app, &url, &json!({"description": "third"})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["profile"]["description"], "third");
    assert_eq!(body["profile"]["created_at"], created_at);
    assert_eq!(body["profile"]["provider_names"], json!(["p"]));

    // PUT explicit null clears the description.
    let (status, body) = put_json(&app, &url, &json!({"description": null})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["profile"]["description"], "");

    // PUT config replaces the catalog; description kept.
    let (status, body) = put_json(
        &app,
        &url,
        &json!({
            "config": {
                "providers": {"q": {"base_url": "http://127.0.0.1:19044/v1"}},
                "models": {"mq": {"provider": "q", "model": "mq"}},
                "pools": {"pq": ["mq"]},
                "roles": {
                    "workflow_main": "pq",
                    "exploration": null,
                    "dialogue_organizer": null,
                    "dialogue_reasoning": null,
                    "embedding": null
                }
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["profile"]["provider_names"], json!(["q"]));
    assert_eq!(body["profile"]["roles"]["workflow_main"], "pq");
    assert_eq!(body["profile"]["active"], false);

    // Change current main config, then PUT from_current refreshes the catalog.
    let (status, config_body) = put_json(
        &app,
        "/api/config",
        &json!({
            "providers": {"r": {"base_url": "http://127.0.0.1:19055/v1"}},
            "models": {"mr": {"provider": "r", "model": "mr"}},
            "pools": {"pr": ["mr"]},
            "roles": {
                "workflow_main": "pr",
                "exploration": null,
                "dialogue_organizer": null,
                "dialogue_reasoning": null,
                "embedding": null
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "{config_body}");
    let (status, body) = put_json(&app, &url, &json!({"from_current": true})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["profile"]["provider_names"], json!(["r"]));
    assert_eq!(body["profile"]["active"], true);
    assert_eq!(body["profile"]["created_at"], created_at);

    // config wins when both config and from_current are provided.
    let (status, body) = put_json(
        &app,
        &url,
        &json!({
            "from_current": true,
            "config": {
                "providers": {"s": {"base_url": "http://127.0.0.1:19066/v1"}},
                "models": {"ms": {"provider": "s", "model": "ms"}},
                "pools": {"ps": ["ms"]},
                "roles": {
                    "workflow_main": "ps",
                    "exploration": null,
                    "dialogue_organizer": null,
                    "dialogue_reasoning": null,
                    "embedding": null
                }
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["profile"]["provider_names"], json!(["s"]));
    assert_eq!(body["profile"]["active"], false);

    // PUT request validation and missing profile.
    let (status, body) = put_json(&app, &url, &json!({})).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(error_code(&body), "invalid_profile_request");
    let (status, body) = put_json(&app, &profile_url("ghost"), &json!({"description": "x"})).await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(error_code(&body), "profile_not_found");
    let (status, body) = put_json(
        &app,
        &url,
        &json!({"config": {"models": {"bad": {"provider": "ghost", "model": "x"}}}}),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(error_code(&body), "invalid_profile");
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200);
    assert_eq!(find_profile(&list, "p1")["provider_names"], json!(["s"]));

    // Name validation across POST and path parameters.
    for name in [
        "",
        "   ",
        "a/b",
        "a\\b",
        "..",
        "a..b",
        "bad\nname",
        &"a".repeat(65),
    ] {
        let (status, body) = create_profile(&app, &json!({"name": name})).await;
        assert_eq!(status, 400, "name {name:?}: {body}");
        assert_eq!(error_code(&body), "invalid_profile_name", "name {name:?}");
    }
    let (status, body) = create_profile(&app, &json!({})).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(error_code(&body), "invalid_profile_name");
    let (status, body) = delete_json(&app, "/api/config/profiles/a%2Fb").await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(error_code(&body), "invalid_profile_name");
    let (status, body) = delete_json(&app, "/api/config/profiles/x%5Cy").await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(error_code(&body), "invalid_profile_name");
    let (status, body) = apply_profile(&app, "ghost").await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(error_code(&body), "profile_not_found");

    // DELETE lifecycle.
    let (status, body) = delete_json(&app, &url).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["deleted"], "p1");
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200);
    assert_eq!(list["count"], 1);
    assert_eq!(list["profiles"][0]["name"], "new-one");
    let (status, body) = delete_json(&app, &url).await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(error_code(&body), "profile_not_found");

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn apply_switches_catalog_preserves_other_config_and_hot_reloads() {
    let _guard = TEST_LOCK.lock().await;
    let mock_a = MockHttp::start(|request| {
        assert_eq!(request.path, "/v1/chat/completions");
        MockReply::chat_completion("OK")
    })
    .await;
    let mock_b = MockHttp::start(|request| {
        assert_eq!(request.path, "/v1/chat/completions");
        MockReply::chat_completion("OK")
    })
    .await;
    let base_a = format!("{}/v1", mock_a.base);
    let base_b = format!("{}/v1", mock_b.base);
    let base_a_cfg = base_a.clone();

    let app = TestApp::with_scripted(ScriptedPlanner::new(), move |cfg| {
        cfg.bind = "127.0.0.1:9911".to_string();
        cfg.max_workers = 3;
        cfg.max_rounds_per_problem = 77;
        cfg.shell_timeout_secs = 123;
        cfg.model_hedge_delay_ms = 500;
        cfg.search.timeout_secs = 19;
        cfg.search.max_results = 4;
        cfg.search.count = 4;
        cfg.fingerprint.min_score = 0.42;
        cfg.fingerprint.max_candidates = 2;
        cfg.fingerprint.timeout_secs = 17;
        cfg.providers.insert(
            "alpha".to_string(),
            ProviderConfig {
                kind: ProviderKind::OpenAiCompatible,
                base_url: base_a_cfg,
                api_key: Some(SECRET_A.to_string()),
                api_key_env: None,
                timeout_secs: 31,
            },
        );
        cfg.models.insert(
            "m-alpha".to_string(),
            ModelConfig {
                provider: "alpha".to_string(),
                model: "model-a".to_string(),
                temperature: 0.25,
                max_tokens: Some(2048),
                context_length: Some(32000),
                reasoning_effort: Some("low".to_string()),
                input_cost_per_1k: 0.11,
                output_cost_per_1k: 0.22,
                timeout_secs: 31,
            },
        );
        cfg.pools.insert(
            "pool-a".to_string(),
            PoolConfig {
                members: vec!["m-alpha".to_string()],
            },
        );
        cfg.roles.workflow_main = Some("pool-a".to_string());
        cfg.roles.exploration = Some("m-alpha".to_string());
        cfg.roles.dialogue_organizer = Some("m-alpha".to_string());
        cfg.roles.dialogue_reasoning = Some("m-alpha".to_string());
        cfg.roles.embedding = Some("m-alpha".to_string());
    })
    .await;
    let profile_file = profile_path(&app);
    let config_file = config_path(&app);
    let fingerprint_kb = app
        .state
        .config_runtime
        .effective_snapshot()
        .fingerprint
        .kb_path
        .display()
        .to_string();
    assert!(!config_file.exists());

    // Snapshot A, then create B from a config payload.
    let (status, body) = create_profile(&app, &json!({"name": "A方案"})).await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["profile"]["active"], true);

    let (status, body) = create_profile(
        &app,
        &json!({
            "name": "B方案",
            "description": "切换目标",
            "config": {
                "providers": {
                    "beta": {
                        "base_url": base_b,
                        "api_key": SECRET_B,
                        "api_key_env": "BETA_KEY_ENV",
                        "timeout_secs": 41
                    }
                },
                "models": {
                    "m-beta": {
                        "provider": "beta",
                        "model": "model-b",
                        "temperature": 0.7,
                        "max_tokens": 8192,
                        "context_length": 131072,
                        "reasoning_effort": "high",
                        "input_cost_per_1k": 0.5,
                        "output_cost_per_1k": 1.5,
                        "timeout_secs": 41
                    }
                },
                "pools": {"pool-b": ["m-beta"]},
                "roles": {
                    "workflow_main": "pool-b",
                    "exploration": "m-beta",
                    "dialogue_organizer": "m-beta",
                    "dialogue_reasoning": "m-beta",
                    "embedding": "m-beta"
                }
            }
        }),
    )
    .await;
    assert_eq!(status, 201, "create B failed: {body}");
    assert_eq!(body["profile"]["active"], false);
    assert!(
        !config_file.exists(),
        "creating B must not write config.toml"
    );
    let profile_bytes_before = std::fs::read(&profile_file).expect("profile file");

    // Apply B.
    let (status, body) = apply_profile(&app, "B方案").await;
    assert_eq!(status, 200, "apply B failed: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["applied"], "B方案");
    let applied_view = &body["config"];
    assert_eq!(applied_view["config_exists"], true);
    assert_eq!(applied_view["server"]["bind"], "127.0.0.1:9911");
    assert_eq!(applied_view["limits"]["max_workers"], 3);
    assert_eq!(applied_view["limits"]["max_rounds_per_problem"], 77);
    assert_eq!(applied_view["limits"]["shell_timeout_secs"], 123);
    assert_eq!(applied_view["limits"]["model_hedge_delay_ms"], 500);
    assert_eq!(applied_view["search"]["timeout_secs"], 19);
    assert_eq!(applied_view["search"]["max_results"], 4);
    assert_eq!(applied_view["search"]["count"], 4);
    assert_eq!(applied_view["fingerprint"]["mode"], "local");
    assert_eq!(applied_view["fingerprint"]["min_score"], 0.42);
    assert_eq!(applied_view["fingerprint"]["max_candidates"], 2);
    assert_eq!(applied_view["fingerprint"]["timeout_secs"], 17);
    assert_eq!(applied_view["fingerprint"]["kb_path"], fingerprint_kb);
    assert_eq!(applied_view["providers"].as_array().map(Vec::len), Some(1));
    assert_eq!(applied_view["providers"][0]["name"], "beta");
    assert_eq!(applied_view["providers"][0]["api_key_configured"], true);
    assert_eq!(applied_view["providers"][0]["api_key_env"], "BETA_KEY_ENV");
    assert_eq!(applied_view["providers"][0]["timeout_secs"], 41);
    assert_eq!(applied_view["models"].as_array().map(Vec::len), Some(1));
    let model = &applied_view["models"][0];
    assert_eq!(model["name"], "m-beta");
    assert_eq!(model["provider"], "beta");
    assert_eq!(model["model"], "model-b");
    assert_eq!(model["temperature"], 0.7);
    assert_eq!(model["max_tokens"], 8192);
    assert_eq!(model["context_length"], 131072);
    assert_eq!(model["reasoning_effort"], "high");
    assert_eq!(model["timeout_secs"], 41);
    assert_eq!(applied_view["pools"][0]["name"], "pool-b");
    assert_eq!(applied_view["pools"][0]["members"], json!(["m-beta"]));
    assert_eq!(applied_view["roles"]["workflow_main"], "pool-b");
    assert_eq!(applied_view["roles"]["exploration"], "m-beta");
    assert_eq!(applied_view["roles"]["dialogue_organizer"], "m-beta");
    assert_eq!(applied_view["roles"]["dialogue_reasoning"], "m-beta");
    assert_eq!(applied_view["roles"]["embedding"], "m-beta");
    let apply_text = body.to_string();
    assert!(!apply_text.contains(SECRET_A) && !apply_text.contains(SECRET_B));

    // GET /api/config matches the apply response view.
    let (status, config_view) = app.get_raw("/api/config").await;
    assert_eq!(status, 200, "{config_view}");
    assert_eq!(config_view, body["config"]);

    // Effective runtime snapshot and persisted config.toml received B + secrets.
    let snapshot = app.state.config_runtime.effective_snapshot();
    assert!(!snapshot.providers.contains_key("alpha"));
    let beta = snapshot.providers.get("beta").expect("beta provider");
    assert_eq!(beta.api_key.as_deref(), Some(SECRET_B));
    assert_eq!(beta.api_key_env.as_deref(), Some("BETA_KEY_ENV"));
    assert_eq!(
        snapshot.models.get("m-beta").map(|m| m.model.as_str()),
        Some("model-b")
    );
    assert_eq!(snapshot.max_workers, 3);
    assert_eq!(snapshot.max_rounds_per_problem, 77);
    assert_eq!(snapshot.search.timeout_secs, 19);
    assert_eq!(snapshot.fingerprint.min_score, 0.42);
    assert_eq!(snapshot.roles.workflow_main.as_deref(), Some("pool-b"));

    let config_text = std::fs::read_to_string(&config_file).expect("config.toml");
    let persisted = read_toml(&config_file);
    assert_eq!(
        persisted["providers"]["beta"]["api_key"].as_str(),
        Some(SECRET_B)
    );
    assert_eq!(
        persisted["providers"]["beta"]["api_key_env"].as_str(),
        Some("BETA_KEY_ENV")
    );
    assert!(persisted["providers"]
        .as_table()
        .is_some_and(|t| !t.contains_key("alpha")));
    assert_eq!(
        persisted["models"]["m-beta"]["max_tokens"].as_integer(),
        Some(8192)
    );
    assert_eq!(
        persisted["models"]["m-beta"]["context_length"].as_integer(),
        Some(131072)
    );
    assert_eq!(
        persisted["models"]["m-beta"]["reasoning_effort"].as_str(),
        Some("high")
    );
    assert_eq!(persisted["roles"]["workflow_main"].as_str(), Some("pool-b"));
    assert_eq!(persisted["server"]["bind"].as_str(), Some("127.0.0.1:9911"));
    assert_eq!(persisted["limits"]["max_workers"].as_integer(), Some(3));
    assert_eq!(
        persisted["limits"]["max_rounds_per_problem"].as_integer(),
        Some(77)
    );
    assert_eq!(persisted["search"]["timeout_secs"].as_integer(), Some(19));
    assert_eq!(persisted["search"]["max_results"].as_integer(), Some(4));
    assert_eq!(persisted["search"]["count"].as_integer(), Some(4));
    assert_eq!(persisted["fingerprint"]["min_score"].as_float(), Some(0.42));
    assert_eq!(
        persisted["fingerprint"]["timeout_secs"].as_integer(),
        Some(17)
    );
    assert_eq!(
        persisted["fingerprint"]["kb_path"].as_str(),
        Some(fingerprint_kb.as_str())
    );
    #[cfg(unix)]
    assert_mode_600(&config_file);
    assert!(config_text.contains(SECRET_B));
    assert_eq!(
        std::fs::read(&profile_file).expect("profile file"),
        profile_bytes_before,
        "apply must not modify the profile file"
    );

    // Active markers flip.
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(find_profile(&list, "A方案")["active"], false);
    assert_eq!(find_profile(&list, "B方案")["active"], true);
    assert!(!list.to_string().contains(SECRET_A) && !list.to_string().contains(SECRET_B));

    // Hot-reloaded router uses B's endpoint + key.
    let (status, probe) = app
        .post_json_raw(
            "/api/config/test",
            &json!({"target": "role", "name": "workflow_main"}),
        )
        .await;
    assert_eq!(status, 200, "{probe}");
    assert_eq!(probe["ok"], true, "{probe}");
    assert_eq!(probe["model"], "model-b");
    let captured_b = mock_b.requests();
    assert_eq!(captured_b.len(), 1);
    assert_eq!(
        captured_b[0].header("authorization"),
        Some(format!("Bearer {SECRET_B}").as_str())
    );
    assert!(mock_a.requests().is_empty());

    // Switch back to A.
    let (status, body) = apply_profile(&app, "A方案").await;
    assert_eq!(status, 200, "apply A failed: {body}");
    assert_eq!(body["applied"], "A方案");
    assert_eq!(body["config"]["providers"][0]["name"], "alpha");
    assert_eq!(body["config"]["providers"][0]["api_key_configured"], true);
    assert_eq!(body["config"]["models"][0]["name"], "m-alpha");
    assert_eq!(body["config"]["models"][0]["max_tokens"], 2048);
    assert_eq!(body["config"]["pools"][0]["name"], "pool-a");
    assert_eq!(body["config"]["roles"]["workflow_main"], "pool-a");
    assert!(!body.to_string().contains(SECRET_A) && !body.to_string().contains(SECRET_B));
    let persisted_a = read_toml(&config_file);
    assert_eq!(
        persisted_a["providers"]["alpha"]["api_key"].as_str(),
        Some(SECRET_A)
    );
    assert!(persisted_a["providers"]
        .as_table()
        .is_some_and(|t| !t.contains_key("beta")));
    #[cfg(unix)]
    assert_mode_600(&config_file);
    assert_eq!(
        std::fs::read(&profile_file).expect("profile file"),
        profile_bytes_before,
        "apply must not modify the profile file"
    );
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200);
    assert_eq!(find_profile(&list, "A方案")["active"], true);
    assert_eq!(find_profile(&list, "B方案")["active"], false);
    let (status, probe) = app
        .post_json_raw(
            "/api/config/test",
            &json!({"target": "role", "name": "workflow_main"}),
        )
        .await;
    assert_eq!(status, 200, "{probe}");
    assert_eq!(probe["ok"], true, "{probe}");
    assert_eq!(probe["model"], "model-a");
    let captured_a = mock_a.requests();
    assert_eq!(captured_a.len(), 1);
    assert_eq!(
        captured_a[0].header("authorization"),
        Some(format!("Bearer {SECRET_A}").as_str())
    );
    assert_eq!(mock_b.requests().len(), 1);

    app.shutdown().await;
    mock_a.shutdown();
    mock_b.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_rejects_broken_profile_without_touching_config_or_profile_file() {
    let _guard = TEST_LOCK.lock().await;
    let app = TestApp::with_scripted(ScriptedPlanner::new(), |cfg| {
        cfg.providers.insert(
            "alpha".to_string(),
            ProviderConfig {
                kind: ProviderKind::OpenAiCompatible,
                base_url: "http://127.0.0.1:19101/v1".to_string(),
                api_key: Some(SECRET_A.to_string()),
                api_key_env: None,
                timeout_secs: 30,
            },
        );
        cfg.models.insert(
            "m-alpha".to_string(),
            ModelConfig {
                provider: "alpha".to_string(),
                model: "model-a".to_string(),
                temperature: 0.1,
                max_tokens: Some(2048),
                context_length: Some(8000),
                reasoning_effort: Some("low".to_string()),
                input_cost_per_1k: 0.0,
                output_cost_per_1k: 0.0,
                timeout_secs: 30,
            },
        );
        cfg.pools.insert(
            "daily".to_string(),
            PoolConfig {
                members: vec!["m-alpha".to_string()],
            },
        );
        cfg.roles.workflow_main = Some("daily".to_string());
    })
    .await;
    let (status, body) = put_json(&app, "/api/config", &json!({})).await;
    assert_eq!(status, 200, "PUT config failed: {body}");
    let config_file = config_path(&app);
    let config_before = std::fs::read(&config_file).expect("config.toml");

    // Semantically invalid profile: model references a missing provider.
    let broken = "[profiles.\"broken\"]\n\
        created_at = \"2026-01-01T00:00:00Z\"\n\
        updated_at = \"2026-01-01T00:00:00Z\"\n\
        [profiles.\"broken\".models.m1]\n\
        provider = \"ghost\"\n\
        model = \"x\"\n";
    let profile_file = profile_path(&app);
    std::fs::write(&profile_file, broken).expect("write broken profile");
    let broken_bytes = std::fs::read(&profile_file).expect("read broken profile");

    let (status, body) = app.post_json_raw(&apply_url("broken"), &json!({})).await;
    assert_eq!(status, 400, "apply broken: {body}");
    assert_eq!(error_code(&body), "invalid_profile");
    assert!(error_message(&body).contains("不存在的 provider"), "{body}");
    assert_eq!(
        std::fs::read(&config_file).expect("config.toml"),
        config_before,
        "failed apply must not touch config.toml"
    );
    assert_eq!(
        std::fs::read(&profile_file).expect("profile file"),
        broken_bytes,
        "failed apply must not touch the profile file"
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn corrupt_store_errors_are_safe_and_size_checked() {
    let _guard = TEST_LOCK.lock().await;
    let app = TestApp::new().await;
    let path = profile_path(&app);

    // Malformed TOML containing a secret-looking value: error must be generic.
    let corrupt = "profiles = [\napi_key = \"sk-corrupt-secret-do-not-leak\"\n";
    std::fs::write(&path, corrupt).expect("write corrupt");
    let (status, body) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 500, "{body}");
    assert_eq!(error_code(&body), "profile_store_error");
    assert!(!body.to_string().contains("sk-corrupt-secret-do-not-leak"));
    let (status, body) = create_profile(&app, &json!({"name": "x"})).await;
    assert_eq!(status, 500, "{body}");
    assert_eq!(error_code(&body), "profile_store_error");
    assert_eq!(
        std::fs::read_to_string(&path).expect("corrupt file"),
        corrupt,
        "failed writes must not clobber a corrupt store"
    );

    // Structurally valid TOML with the wrong type.
    std::fs::write(&path, "profiles = \"oops\"\n").expect("write wrong type");
    let (status, body) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 500, "{body}");
    assert_eq!(error_code(&body), "profile_store_error");

    // Invalid stored profile name.
    std::fs::write(&path, "[profiles.\"..\"]\n").expect("write bad name");
    let (status, body) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 500, "{body}");
    assert_eq!(error_code(&body), "profile_store_error");

    // Oversized store file.
    let oversized = vec![b'#'; MAX_PROFILE_FILE_BYTES + 1];
    std::fs::write(&path, oversized).expect("write oversized");
    let (status, body) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 500, "{body}");
    assert_eq!(error_code(&body), "profile_store_error");
    assert!(error_message(&body).contains("上限"), "{body}");

    // Missing file returns to empty.
    std::fs::remove_file(&path).expect("remove");
    let (status, body) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["count"], 0);

    // Oversized profiles are rejected before anything is written.
    let huge_key = "k".repeat(MAX_PROFILE_FILE_BYTES);
    let (status, body) = create_profile(
        &app,
        &json!({
            "name": "huge",
            "config": {
                "providers": {
                    "p": {
                        "base_url": "http://127.0.0.1:1/v1",
                        "api_key": huge_key
                    }
                }
            }
        }),
    )
    .await;
    assert_eq!(status, 400, "oversized profile: {body}");
    assert_eq!(error_code(&body), "invalid_profile");
    assert!(error_message(&body).contains("上限"), "{body}");
    assert!(!path.exists(), "oversized profile must not be written");

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn profile_limit_minimal_file_and_legacy_store_compatibility() {
    let _guard = TEST_LOCK.lock().await;
    let app = TestApp::new().await;
    let path = profile_path(&app);

    // File with unrelated keys and no `profiles` field -> empty list.
    std::fs::write(&path, "[other]\nvalue = 1\n").expect("write legacy store");
    let (status, body) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["count"], 0);

    // Minimal profile tables (missing providers/models/pools/roles) are valid.
    std::fs::write(
        &path,
        "[profiles.\"minimal\"]\ncreated_at = \"2026-01-01T00:00:00Z\"\nupdated_at = \"2026-01-01T00:00:00Z\"\n",
    )
    .expect("write minimal");
    let (status, body) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["count"], 1);
    let minimal = find_profile(&body, "minimal");
    assert_eq!(minimal["provider_count"], 0);
    assert_eq!(minimal["model_count"], 0);
    assert_eq!(minimal["pool_count"], 0);
    assert_eq!(minimal["active"], true);
    assert!(minimal["roles"]["workflow_main"].is_null());

    // Fill up to the profile limit directly in the store.
    let mut text = String::new();
    for index in 0..MAX_PROFILES {
        text.push_str(&format!(
            "[profiles.\"p{index}\"]\ncreated_at = \"2026-01-01T00:00:00Z\"\nupdated_at = \"2026-01-01T00:00:00Z\"\n"
        ));
    }
    std::fs::write(&path, text).expect("write full store");
    let (status, body) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["count"], MAX_PROFILES);
    assert_eq!(
        body["profiles"].as_array().map(Vec::len),
        Some(MAX_PROFILES)
    );

    let (status, body) = create_profile(&app, &json!({"name": "overflow"})).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(error_code(&body), "profile_too_many");

    // Overwriting an existing entry is allowed at the limit.
    let (status, body) = create_profile(
        &app,
        &json!({"name": "p0", "description": "updated", "overwrite": true}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["overwritten"], true);
    assert_eq!(body["profile"]["description"], "updated");
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200);
    assert_eq!(list["count"], MAX_PROFILES);

    // Deleting frees a slot.
    let (status, body) = delete_json(&app, &profile_url("p0")).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = create_profile(&app, &json!({"name": "overflow"})).await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["created"], true);
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200);
    assert_eq!(list["count"], MAX_PROFILES);
    assert!(list["profiles"]
        .as_array()
        .expect("profiles")
        .iter()
        .any(|profile| profile["name"] == "overflow"));

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn main_config_updates_recompute_active_and_keep_profile_file_unchanged() {
    let _guard = TEST_LOCK.lock().await;
    let app = TestApp::new().await;
    let profile_file = profile_path(&app);

    let config_a = json!({
        "providers": {
            "alpha": {
                "base_url": "http://127.0.0.1:19201/v1",
                "api_key": SECRET_A,
                "timeout_secs": 30
            }
        },
        "models": {
            "m-alpha": {
                "provider": "alpha",
                "model": "model-a",
                "temperature": 0.1,
                "max_tokens": 2048,
                "context_length": 8000,
                "reasoning_effort": "low",
                "timeout_secs": 30
            }
        },
        "pools": {"daily": ["m-alpha"]},
        "roles": {
            "workflow_main": "daily",
            "exploration": null,
            "dialogue_organizer": null,
            "dialogue_reasoning": null,
            "embedding": null
        }
    });
    let (status, body) = put_json(&app, "/api/config", &config_a).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = create_profile(&app, &json!({"name": "snap"})).await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["profile"]["active"], true);
    let bytes_before = std::fs::read(&profile_file).expect("profile file");

    // Changing both a model limit and the provider secret invalidates active.
    let (status, body) = put_json(
        &app,
        "/api/config",
        &json!({
            "providers": {
                "alpha": {
                    "base_url": "http://127.0.0.1:19201/v1",
                    "api_key": SECRET_CHANGED,
                    "timeout_secs": 30
                }
            },
            "models": {"m-alpha": {"max_tokens": 4096}}
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(find_profile(&list, "snap")["active"], false);
    assert!(!list.to_string().contains(SECRET_A) && !list.to_string().contains(SECRET_CHANGED));
    assert_eq!(
        std::fs::read(&profile_file).expect("profile file"),
        bytes_before,
        "PUT /api/config must not modify profiles"
    );

    // Restoring the exact catalog (including the original secret) reactivates.
    let (status, body) = put_json(&app, "/api/config", &config_a).await;
    assert_eq!(status, 200, "{body}");
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(find_profile(&list, "snap")["active"], true);
    assert_eq!(
        std::fs::read(&profile_file).expect("profile file"),
        bytes_before
    );

    app.shutdown().await;
}

struct EnvGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn env_override_redirects_profile_store() {
    let _guard = TEST_LOCK.lock().await;
    let custom_dir = tempfile::TempDir::new().expect("tempdir");
    let custom_path = custom_dir.path().join("custom_profiles.toml");
    let _env = EnvGuard::set(
        baton::config_profiles::MODEL_PROFILES_CONFIG_ENV,
        custom_path.to_str().expect("utf8 path"),
    );
    let app = TestApp::new().await;
    let derived = model_profiles_path(&app.state.config_runtime.effective_snapshot());
    assert_eq!(derived, custom_path);

    let (status, body) = create_profile(&app, &json!({"name": "env-profile"})).await;
    assert_eq!(status, 201, "{body}");
    assert!(custom_path.is_file(), "override path must be written");
    assert!(
        !app.data_dir().join("model_profiles.toml").exists(),
        "derived path must not be used when override is set"
    );
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["count"], 1);
    assert_eq!(list["profiles"][0]["name"], "env-profile");

    drop(_env);
    let (status, list) = app.get_raw("/api/config/profiles").await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(
        list["count"], 0,
        "without override the derived path is used"
    );

    app.shutdown().await;
}
