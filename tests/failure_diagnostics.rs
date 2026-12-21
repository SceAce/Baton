//! Failure diagnostics: every model-router attempt (timeouts, HTTP errors,
//! hedged cancels, cooldown skips) is persisted in `decision_runs.usage_json`
//! and exposed through `ProblemState.runs[].attempts` and the waiting reason,
//! without double-counting token/cost usage.

mod common;

use baton::config::{ModelConfig, PoolConfig, ProviderConfig, ProviderKind, RoleConfig};
use baton::types::*;
use baton::workflow::PlannerError;
use common::*;
use rusqlite::{params, OptionalExtension};
use serde_json::Value;
use std::time::Duration;

async fn retry_count(app: &TestApp, problem_id: &str) -> i64 {
    app.state
        .store
        .model_retry_count(problem_id)
        .await
        .expect("load model retry count")
}

async fn run_usage_json(app: &TestApp, run_id: &str) -> Option<Value> {
    let run_id = run_id.to_string();
    let raw: Option<String> = app
        .state
        .store
        .with_tx(move |tx| {
            Ok(tx
                .query_row(
                    "SELECT usage_json FROM decision_runs WHERE id=?1",
                    params![run_id],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .await
        .expect("query decision_runs usage_json");
    raw.and_then(|text| serde_json::from_str(&text).ok())
}

fn configure_pool(
    cfg: &mut baton::config::AppConfig,
    providers: Vec<(&str, String, &str)>,
    models: Vec<(&str, &str, &str)>,
) {
    // Legacy workflow fields must look complete for planner_from_app_config
    // to select LlmPlanner; actual routing uses the explicit pool below.
    cfg.workflow.mode = PlannerMode::Real;
    cfg.workflow.base_url = Some("http://127.0.0.1:1".to_string());
    cfg.workflow.model = Some("dummy-workflow-model".to_string());
    cfg.workflow.api_key = Some("sk-workflow-placeholder".to_string());
    cfg.workflow.timeout_secs = 5;
    cfg.model_hedge_delay_ms = 0;
    cfg.report_batch_wait_ms = 0;

    cfg.providers.clear();
    for (name, base_url, api_key) in providers {
        cfg.providers.insert(
            name.to_string(),
            ProviderConfig {
                kind: ProviderKind::OpenAiCompatible,
                base_url,
                api_key: Some(api_key.to_string()),
                api_key_env: None,
                timeout_secs: 5,
            },
        );
    }
    cfg.models.clear();
    let member_keys: Vec<String> = models.iter().map(|(key, _, _)| key.to_string()).collect();
    for (model_key, provider_name, model_name) in models {
        cfg.models.insert(
            model_key.to_string(),
            ModelConfig {
                provider: provider_name.to_string(),
                model: model_name.to_string(),
                temperature: 0.1,
                max_tokens: None,
                context_length: None,
                reasoning_effort: None,
                input_cost_per_1k: 0.01,
                output_cost_per_1k: 0.02,
                timeout_secs: 5,
            },
        );
    }
    cfg.pools.clear();
    cfg.pools.insert(
        "daily".to_string(),
        PoolConfig {
            members: member_keys,
        },
    );
    cfg.roles = RoleConfig {
        workflow_main: Some("daily".to_string()),
        ..RoleConfig::default()
    };
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_524_and_402_attempts_are_persisted_exposed_and_do_not_inflate_usage() {
    let mock_524 =
        MockHttp::start(|_| MockReply::text(524, "gateway timeout secret-body-524")).await;
    let mock_402 =
        MockHttp::start(|_| MockReply::text(402, "insufficient balance secret-body-402")).await;
    let base_524 = mock_524.base.clone();
    let base_402 = mock_402.base.clone();
    let app = TestApp::configured(move |cfg| {
        configure_pool(
            cfg,
            vec![
                ("p524", base_524.clone(), "sk-secret-524"),
                ("p402", base_402.clone(), "sk-secret-402"),
            ],
            vec![("m524", "p524", "model-524"), ("m402", "p402", "model-402")],
        );
    })
    .await;
    assert_eq!(app.state.planner.mode(), PlannerMode::Real);

    let created = app
        .create(CreateReq::new("HTTP 524 与 402 尝试诊断持久化").title("失败尝试诊断"))
        .await;
    let pid = created.problem_id.clone();

    let state = app
        .wait_state(
            &pid,
            "402 不可重试并等待人工",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() == 1
                    && st.runs[0].status == "failed"
            },
        )
        .await;
    assert_eq!(mock_524.request_count(), 1);
    assert_eq!(mock_402.request_count(), 1);
    assert_eq!(retry_count(&app, &pid).await, 0);
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "model_retry"), 0);
    assert_eq!(event_count(&events, "round_failed"), 1);

    let run = &state.runs[0];
    assert_eq!(run.error_code.as_deref(), Some("model_error"));
    let run_message = run.error_message.as_deref().unwrap_or("");
    assert!(run_message.contains("HTTP 402"), "{run_message}");
    assert!(run_message.contains("余额不足"), "{run_message}");
    assert!(run_message.contains("停止自动重试"), "{run_message}");
    assert!(!run_message.contains("secret-body"));
    assert!(!run_message.contains("sk-secret"));
    assert_eq!(
        run.attempts.len(),
        2,
        "both model attempts retained: {:?}",
        run.attempts
    );
    assert_eq!(run.attempts[0].provider, "p524");
    assert_eq!(run.attempts[0].model, "model-524");
    assert_eq!(run.attempts[0].status, Some(524));
    assert!(!run.attempts[0].ok);
    assert_eq!(run.attempts[1].provider, "p402");
    assert_eq!(run.attempts[1].model, "model-402");
    assert_eq!(run.attempts[1].status, Some(402));
    assert!(!run.attempts[1].ok);

    // decision_runs.usage_json retains attempts without fabricating tokens/cost.
    let usage = run_usage_json(&app, &run.id)
        .await
        .expect("failed run has usage_json with attempts");
    let stored_attempts = usage["attempts"].as_array().expect("stored attempts array");
    assert_eq!(stored_attempts.len(), 2);
    assert_eq!(stored_attempts[0]["status"], 524);
    assert_eq!(stored_attempts[1]["status"], 402);
    assert!(
        usage.get("prompt_tokens").is_none(),
        "no fabricated prompt tokens: {usage}"
    );
    assert!(
        usage.get("completion_tokens").is_none(),
        "no fabricated completion tokens: {usage}"
    );
    assert_eq!(usage["cost_usd"], 0.0);

    // Problem usage totals did not grow and no secret/body leaked into rows.
    assert_eq!(state.usage.prompt_tokens, 0);
    assert_eq!(state.usage.completion_tokens, 0);
    assert_eq!(state.usage.cost_spent_usd, 0.0);
    assert_eq!(state.usage.external_calls, 0);

    // Waiting reason includes the last error and every attempt summary.
    let waiting = state
        .problem
        .waiting_reason
        .as_ref()
        .expect("waiting reason");
    assert_eq!(waiting.code, WaitingCode::ModelError);
    assert!(
        waiting.message.contains("2 个模型尝试均失败"),
        "{}",
        waiting.message
    );
    assert!(
        waiting.message.contains("model-524 HTTP 524"),
        "{}",
        waiting.message
    );
    assert!(
        waiting.message.contains("model-402 HTTP 402"),
        "{}",
        waiting.message
    );
    assert!(waiting.message.contains("余额不足"), "{}", waiting.message);
    assert!(!waiting.message.contains("secret-body"));
    assert!(!waiting.message.contains("sk-secret"));
    let details = waiting.details.as_ref().expect("waiting details");
    assert_eq!(details["attempts"].as_array().map(Vec::len), Some(2));

    // GET /api/problems/{id} exposes attempts in runs.
    let (status, body) = app.get_raw(&format!("/api/problems/{pid}")).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["runs"][0]["attempts"].as_array().map(Vec::len),
        Some(2)
    );
    let body_text = body.to_string();
    assert!(!body_text.contains("secret-body"));
    assert!(!body_text.contains("sk-secret"));

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_524_auto_retry_persists_attempts_each_run_without_usage_drift() {
    let mock_524 = MockHttp::start(|_| MockReply::text(524, "gateway timeout secret-body")).await;
    let base = mock_524.base.clone();
    let app = TestApp::configured(move |cfg| {
        configure_pool(
            cfg,
            vec![("p524", base.clone(), "sk-secret-524")],
            vec![("m524", "p524", "model-524")],
        );
    })
    .await;
    let created = app
        .create(CreateReq::new("HTTP 524 自动重试保留诊断").title("524 诊断"))
        .await;
    let pid = created.problem_id.clone();

    let state = app
        .wait_state(
            &pid,
            "524 自动重试五次后等待人工",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() == 6
                    && st.runs.iter().all(|run| run.status == "failed")
            },
        )
        .await;
    assert_eq!(mock_524.request_count(), 6);
    assert_eq!(retry_count(&app, &pid).await, 5);
    for run in &state.runs {
        assert_eq!(run.error_code.as_deref(), Some("model_error"));
        assert!(run
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("HTTP 524")));
        assert_eq!(run.attempts.len(), 1);
        assert_eq!(run.attempts[0].status, Some(524));
        let usage = run_usage_json(&app, &run.id)
            .await
            .expect("attempts persisted for failed retry run");
        assert_eq!(usage["attempts"].as_array().map(Vec::len), Some(1));
        assert!(usage.get("prompt_tokens").is_none());
        assert_eq!(usage["cost_usd"], 0.0);
    }
    assert_eq!(state.usage.prompt_tokens, 0);
    assert_eq!(state.usage.completion_tokens, 0);
    assert_eq!(state.usage.cost_spent_usd, 0.0);
    let waiting = state
        .problem
        .waiting_reason
        .as_ref()
        .expect("waiting reason");
    assert!(
        waiting.message.contains("已自动重试 5 次仍失败"),
        "{}",
        waiting.message
    );
    assert!(
        waiting
            .message
            .contains("1 个模型尝试均失败：model-524 HTTP 524"),
        "{}",
        waiting.message
    );
    assert_eq!(
        waiting
            .details
            .as_ref()
            .and_then(|details| details["attempts"].as_array().map(Vec::len)),
        Some(1)
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timeout_attempts_persist_even_without_token_usage() {
    let planner = ScriptedPlanner::new();
    let attempts = vec![
        ModelAttempt {
            provider: "cszx".to_string(),
            model: "cszx-1214".to_string(),
            status: None,
            ok: false,
            error: Some("请求超时".to_string()),
            latency_ms: 120_000,
        },
        ModelAttempt {
            provider: "cszx".to_string(),
            model: "cszx-v41".to_string(),
            status: Some(524),
            ok: false,
            error: Some("HTTP 524".to_string()),
            latency_ms: 500,
        },
        ModelAttempt {
            provider: "deepseek".to_string(),
            model: "deepseek".to_string(),
            status: Some(402),
            ok: false,
            error: Some("HTTP 402".to_string()),
            latency_ms: 200,
        },
    ];
    for _ in 0..6 {
        planner.push_error(
            PlannerError::timeout("模型请求超时（超过 120 秒）").with_attempts(attempts.clone()),
        );
    }
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = app
        .create(CreateReq::new("超时无真实用量仍保存尝试诊断").title("超时诊断"))
        .await;
    let pid = created.problem_id.clone();

    let state = app
        .wait_state(
            &pid,
            "超时自动重试耗尽并等待人工",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() == 6
                    && st.runs.iter().all(|run| run.status == "failed")
            },
        )
        .await;
    for run in &state.runs {
        assert_eq!(run.error_code.as_deref(), Some("model_timeout"));
        assert_eq!(
            run.attempts.len(),
            3,
            "attempts visible on every failed run"
        );
        assert_eq!(run.attempts[0].model, "cszx-1214");
        assert!(run.attempts[0]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("超时"));
        assert_eq!(run.attempts[1].status, Some(524));
        assert_eq!(run.attempts[2].status, Some(402));
        let usage = run_usage_json(&app, &run.id)
            .await
            .expect("timeout run usage_json stores attempts");
        assert_eq!(usage["attempts"].as_array().map(Vec::len), Some(3));
        assert!(usage.get("prompt_tokens").is_none());
        assert!(usage.get("completion_tokens").is_none());
        assert_eq!(usage["cost_usd"], 0.0);
    }
    assert_eq!(state.usage.prompt_tokens, 0);
    assert_eq!(state.usage.completion_tokens, 0);
    assert_eq!(state.usage.cost_spent_usd, 0.0);

    let waiting = state
        .problem
        .waiting_reason
        .as_ref()
        .expect("waiting reason");
    assert_eq!(waiting.code, WaitingCode::ModelError);
    assert!(
        waiting.message.contains("已自动重试 5 次仍失败"),
        "{}",
        waiting.message
    );
    assert!(
        waiting
            .message
            .contains("3 个模型尝试均失败：cszx-1214 超时、cszx-v41 HTTP 524、deepseek HTTP 402"),
        "waiting message must summarize all attempts: {}",
        waiting.message
    );
    let details = waiting.details.as_ref().expect("waiting details");
    assert_eq!(details["attempts"].as_array().map(Vec::len), Some(3));
    assert_eq!(details["attempts"][0]["model"], "cszx-1214");

    let (status, body) = app.get_raw(&format!("/api/problems/{pid}")).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["runs"][0]["attempts"].as_array().map(Vec::len),
        Some(3)
    );
    assert_eq!(
        body["problem"]["waiting_reason"]["details"]["attempts"]
            .as_array()
            .map(Vec::len),
        Some(3)
    );
    app.shutdown().await;
}
