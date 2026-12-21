//! Role::Exploration integration tests for search query generation:
//! success rewrite, failure/parse fallback, share-policy sanitization and
//! mock-mode suppression.

mod common;

use baton::config::{
    AppConfig, ModelConfig, ProviderConfig, ProviderKind, RoleConfig, SearchConfig, SearchProvider,
};
use baton::types::*;
use common::*;
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;
use url::form_urlencoded;

const PRIVATE_MARKER: &str = "PRIVATE_MARKER_EXPLORE";
const CANDIDATE_FLAG: &str = "flag{explore_prompt_candidate}";
const GENERATED_QUERY: &str = "base64 ctf writeup";

fn chat_reply(content: &str) -> MockReply {
    MockReply::chat_completion(content)
}

fn install_exploration_config(cfg: &mut AppConfig, base: &str, mock_mode: bool) {
    if mock_mode {
        cfg.workflow.mode = PlannerMode::Mock;
    } else {
        cfg.workflow.mode = PlannerMode::Unconfigured;
        cfg.mock_override = false;
    }
    cfg.providers = BTreeMap::new();
    cfg.providers.insert(
        "mock".to_string(),
        ProviderConfig {
            kind: ProviderKind::OpenAiCompatible,
            base_url: base.to_string(),
            api_key: Some("sk-test-explore".to_string()),
            api_key_env: None,
            timeout_secs: 5,
        },
    );
    cfg.models = BTreeMap::new();
    cfg.models.insert(
        "explore-model".to_string(),
        ModelConfig {
            provider: "mock".to_string(),
            model: "explore-model".to_string(),
            temperature: 0.2,
            max_tokens: Some(128),
            context_length: None,
            reasoning_effort: None,
            input_cost_per_1k: 0.001,
            output_cost_per_1k: 0.002,
            timeout_secs: 5,
        },
    );
    cfg.roles = RoleConfig {
        workflow_main: None,
        exploration: Some("explore-model".to_string()),
        dialogue_organizer: None,
        dialogue_reasoning: None,
        embedding: None,
    };
    cfg.search = SearchConfig {
        provider: Some(SearchProvider::Searxng),
        base_url: Some(base.to_string()),
        api_key: None,
        timeout_secs: 5,
        max_results: 5,
        ..SearchConfig::default()
    };
}

fn search_reply(req: &CapturedHttp) -> MockReply {
    if req.method == "GET" && req.path == "/search" {
        MockReply::ok_json(
            json!({
                "query": "q",
                "results": [{
                    "title": "Exploration result",
                    "url": "https://example.invalid/explore-result",
                    "content": "search summary"
                }]
            })
            .to_string(),
        )
    } else {
        MockReply::json(404, format!("unexpected {} {}", req.method, req.path))
    }
}

fn search_query_of(req: &CapturedHttp) -> String {
    form_urlencoded::parse(req.query.as_bytes())
        .find(|(key, _)| key == "q")
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

fn approx(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-8,
        "expected {expected}, got {actual}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exploration_rewrites_weak_query_and_records_usage_without_leaking_secrets() {
    let mock =
        MockHttp::start(
            move |req: &CapturedHttp| match (req.method.as_str(), req.path.as_str()) {
                ("POST", "/v1/chat/completions") => {
                    chat_reply(&json!({"query": GENERATED_QUERY}).to_string())
                }
                _ => search_reply(req),
            },
        )
        .await;
    let base = mock.base.clone();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![search_spec("探索搜索", "")]));
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        install_exploration_config(cfg, &base, false);
    })
    .await;
    let created = app
        .create(
            CreateReq::new(&format!(
                "分析 base64 PRIVATE_MARKER_EXPLORE {CANDIDATE_FLAG}"
            ))
            .title("探索改写")
            .text(&format!("{PRIVATE_MARKER}_notes.txt"), "base64 文本分析\n")
            .markers(&[PRIVATE_MARKER]),
        )
        .await;
    let pid = created.problem_id.clone();

    let st = app
        .wait_state(
            &pid,
            "探索改写查询并完成搜索",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    let report = &st.reports[0];
    assert_eq!(report.status, ReportStatus::Completed);
    assert!(report
        .known
        .iter()
        .any(|entry| entry.contains("Exploration result")));
    assert!(
        st.usage.external_calls == 2,
        "exploration + search HTTP calls"
    );
    approx(st.usage.cost_spent_usd, 0.00004);
    assert_eq!(st.usage.prompt_tokens, st.usage.workflow_calls * 10 + 20);
    assert_eq!(st.usage.completion_tokens, st.usage.workflow_calls * 5 + 10);

    let requests = mock.requests();
    let chat: Vec<&CapturedHttp> = requests
        .iter()
        .filter(|r| r.path == "/v1/chat/completions")
        .collect();
    assert_eq!(chat.len(), 1);
    let explore_blob = chat[0].content_blob();
    assert!(
        !explore_blob.contains(PRIVATE_MARKER),
        "private marker leaked into exploration prompt: {explore_blob}"
    );
    assert!(
        !explore_blob.contains(CANDIDATE_FLAG),
        "candidate flag leaked into exploration prompt: {explore_blob}"
    );
    assert!(explore_blob.contains("[REDACTED_PRIVATE]"));
    assert!(explore_blob.contains("[REDACTED_CANDIDATE]"));
    let chat_body = chat[0].body_json();
    let user_message = chat_body["messages"][1]["content"].as_str().unwrap_or("");
    assert!(
        user_message.contains("notes.txt"),
        "material metadata included: {user_message}"
    );

    let searches: Vec<&CapturedHttp> = requests.iter().filter(|r| r.path == "/search").collect();
    assert_eq!(searches.len(), 1);
    assert_eq!(search_query_of(searches[0]), GENERATED_QUERY);

    let log = read_to_string(&app.data_dir().join(&st.tasks[0].attempts[0].log_path));
    assert!(log.contains("Exploration 生成查询"));
    assert!(log.contains(GENERATED_QUERY));
    assert!(!log.contains(PRIVATE_MARKER));
    assert!(!log.contains(CANDIDATE_FLAG));

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exploration_failure_or_unparsable_query_falls_back_to_target() {
    let target = "fallback target base64 challenge";

    // HTTP failure path.
    let failing =
        MockHttp::start(
            move |req: &CapturedHttp| match (req.method.as_str(), req.path.as_str()) {
                ("POST", "/v1/chat/completions") => MockReply::json(500, r#"{"error":"boom"}"#),
                _ => search_reply(req),
            },
        )
        .await;
    let base = failing.base.clone();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![search_spec("失败回退", "")]));
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        install_exploration_config(cfg, &base, false);
    })
    .await;
    let created = app
        .create(CreateReq::new(target).title("探索失败回退"))
        .await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(
            &pid,
            "探索失败后使用目标查询",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.iter().all(|r| r.processed_round.is_some())
            },
        )
        .await;
    assert_eq!(st.reports[0].status, ReportStatus::Completed);
    let requests = failing.requests();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.path == "/v1/chat/completions")
            .count(),
        1
    );
    let searches: Vec<&CapturedHttp> = requests.iter().filter(|r| r.path == "/search").collect();
    assert_eq!(searches.len(), 1);
    assert_eq!(search_query_of(searches[0]), target);
    assert_eq!(st.usage.external_calls, 2);
    approx(st.usage.cost_spent_usd, 0.0);
    let log = read_to_string(&app.data_dir().join(&st.tasks[0].attempts[0].log_path));
    assert!(log.contains("已回退到默认查询"));
    app.shutdown().await;

    // Parse failure path: model replies with a placeholder only.
    let unparsable =
        MockHttp::start(
            move |req: &CapturedHttp| match (req.method.as_str(), req.path.as_str()) {
                ("POST", "/v1/chat/completions") => chat_reply("???"),
                _ => search_reply(req),
            },
        )
        .await;
    let base = unparsable.base.clone();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![search_spec("解析回退", "")]));
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        install_exploration_config(cfg, &base, false);
    })
    .await;
    let created = app
        .create(CreateReq::new(target).title("探索解析回退"))
        .await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(
            &pid,
            "探索解析失败后使用目标查询",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.iter().all(|r| r.processed_round.is_some())
            },
        )
        .await;
    assert_eq!(st.reports[0].status, ReportStatus::Completed);
    let searches: Vec<CapturedHttp> = unparsable
        .requests()
        .into_iter()
        .filter(|r| r.path == "/search")
        .collect();
    assert_eq!(searches.len(), 1);
    assert_eq!(search_query_of(&searches[0]), target);
    // The failed-parse exploration call still made an HTTP call and its usage
    // is recorded.
    assert_eq!(st.usage.external_calls, 2);
    approx(st.usage.cost_spent_usd, 0.00004);
    let log = read_to_string(&app.data_dir().join(&st.tasks[0].attempts[0].log_path));
    assert!(log.contains("探索模型返回的查询无法解析"));
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mock_mode_never_calls_exploration_model() {
    let mock =
        MockHttp::start(
            move |req: &CapturedHttp| match (req.method.as_str(), req.path.as_str()) {
                ("POST", "/v1/chat/completions") => chat_reply(GENERATED_QUERY),
                _ => search_reply(req),
            },
        )
        .await;
    let base = mock.base.clone();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![search_spec("Mock 模式搜索", "")]));
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        install_exploration_config(cfg, &base, true);
    })
    .await;
    let target = "mock mode target";
    let created = app
        .create(CreateReq::new(target).title("Mock 不调用探索"))
        .await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(
            &pid,
            "Mock 模式直接使用目标查询",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.iter().all(|r| r.processed_round.is_some())
            },
        )
        .await;
    assert_eq!(st.reports[0].status, ReportStatus::Completed);
    let requests = mock.requests();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.path == "/v1/chat/completions")
            .count(),
        0,
        "mock mode must not call the exploration model"
    );
    let searches: Vec<&CapturedHttp> = requests.iter().filter(|r| r.path == "/search").collect();
    assert_eq!(searches.len(), 1);
    assert_eq!(search_query_of(searches[0]), target);
    assert_eq!(st.usage.external_calls, 1, "only the search HTTP call");
    app.shutdown().await;
}
