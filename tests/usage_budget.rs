//! Usage/cost closure tests:
//! * Workflow token usage is merged (not overwritten) with dialogue, search,
//!   embedding and initial-fingerprint usage; costs and real HTTP call counts
//!   accumulate.
//! * Once `max_cost_usd` is reached, in-flight tasks do not start new
//!   dialogue/search/embedding/exploration calls, and a budget hit between two
//!   calls (exploration -> search) stops the second HTTP request.

mod common;

use baton::config::{
    AppConfig, FingerprintMode, ModelConfig, ProviderConfig, ProviderKind, RoleConfig,
    SearchConfig, SearchProvider,
};
use baton::types::*;
use common::*;
use rusqlite::params;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

const KB_SOURCE: &str = "https://example.invalid/usage-kb";

fn chat_json(content: &Value, prompt: u64, completion: u64) -> MockReply {
    MockReply::ok_json(
        json!({
            "id": "chatcmpl-usage",
            "object": "chat.completion",
            "model": "mock",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": content},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": prompt,
                "completion_tokens": completion,
                "total_tokens": prompt + completion
            }
        })
        .to_string(),
    )
}

fn usage_mock() -> impl Fn(&CapturedHttp) -> MockReply + Send + Sync + 'static {
    |req: &CapturedHttp| {
        let body = req.body_json();
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/v1/chat/completions") => {
                let model = body["model"].as_str().unwrap_or("");
                match model {
                    "small-model" => chat_json(&json!("背景整理：base64 文本编码题"), 20, 10),
                    "reason-model" => {
                        let content = json!({
                            "summary": "建议先统计编码与行数。",
                            "suggestions": [{
                                "text": "检查 base64 解码结果",
                                "rationale": "附件包含 base64 线索",
                                "evidence_refs": ["notes.txt"]
                            }]
                        })
                        .to_string();
                        chat_json(&json!(content), 20, 10)
                    }
                    "explore-model" => {
                        let query = body["messages"]
                            .as_array()
                            .and_then(|items| items.get(1))
                            .and_then(|message| message["content"].as_str())
                            .map(|user| user.contains("trace"))
                            .unwrap_or(false);
                        let _ = query;
                        chat_json(&json!("{\"query\":\"base64 ctf writeup\"}"), 20, 10)
                    }
                    other => MockReply::json(400, format!("unexpected model {other}")),
                }
            }
            ("POST", "/v1/embeddings") => {
                let count = body["input"].as_array().map(Vec::len).unwrap_or(0);
                let data: Vec<Value> = (0..count)
                    .map(|index| json!({"index": index, "embedding": [1.0, 0.0, 0.0]}))
                    .collect();
                MockReply::ok_json(
                    json!({
                        "object": "list",
                        "model": "embed-model",
                        "data": data,
                        "usage": {"prompt_tokens": 30, "total_tokens": 30}
                    })
                    .to_string(),
                )
            }
            ("POST", "/tools/search") => MockReply::ok_json(
                json!({
                    "results": [{
                        "title": "Base64 writeup",
                        "url": "https://example.invalid/writeup",
                        "summary": "base64 analysis"
                    }]
                })
                .to_string(),
            ),
            (method, path) => MockReply::json(404, format!("unexpected {method} {path}")),
        }
    }
}

fn install_mock_catalog(cfg: &mut AppConfig, base: &str, kb_path: &std::path::Path) {
    cfg.workflow.mode = PlannerMode::Unconfigured;
    cfg.mock_override = false;
    cfg.providers = BTreeMap::new();
    cfg.providers.insert(
        "mock".to_string(),
        ProviderConfig {
            kind: ProviderKind::OpenAiCompatible,
            base_url: base.to_string(),
            api_key: Some("sk-test-usage-mock".to_string()),
            api_key_env: None,
            timeout_secs: 5,
        },
    );
    let model = |model_name: &str, input: f64, output: f64| ModelConfig {
        provider: "mock".to_string(),
        model: model_name.to_string(),
        temperature: 0.1,
        max_tokens: Some(256),
        context_length: None,
        reasoning_effort: None,
        input_cost_per_1k: input,
        output_cost_per_1k: output,
        timeout_secs: 5,
    };
    cfg.models = BTreeMap::new();
    cfg.models
        .insert("embed-model".to_string(), model("embed-model", 0.001, 0.0));
    cfg.models.insert(
        "dialogue-small".to_string(),
        model("small-model", 0.001, 0.002),
    );
    cfg.models.insert(
        "dialogue-reason".to_string(),
        model("reason-model", 0.002, 0.004),
    );
    cfg.models.insert(
        "explore-model".to_string(),
        model("explore-model", 0.001, 0.002),
    );
    cfg.roles = RoleConfig {
        workflow_main: None,
        exploration: Some("explore-model".to_string()),
        dialogue_organizer: Some("dialogue-small".to_string()),
        dialogue_reasoning: Some("dialogue-reason".to_string()),
        embedding: Some("embed-model".to_string()),
    };
    cfg.fingerprint.mode = FingerprintMode::Embedding;
    cfg.fingerprint.kb_share_allowed = true;
    cfg.fingerprint.base_url = Some(base.to_string());
    cfg.fingerprint.model = Some("embed-model".to_string());
    cfg.fingerprint.timeout_secs = 5;
    cfg.fingerprint.min_score = 0.0;
    cfg.fingerprint.kb_path = kb_path.to_path_buf();
    cfg.search = SearchConfig {
        provider: Some(SearchProvider::DeepSeek),
        base_url: Some(base.to_string()),
        api_key: Some("sk-test-search-key".to_string()),
        timeout_secs: 5,
        max_results: 5,
        count: 3,
        ..SearchConfig::default()
    };
}

fn write_kb(dir: &tempfile::TempDir) -> std::path::PathBuf {
    let path = dir.path().join("kb.jsonl");
    std::fs::write(
        &path,
        format!(
            "{}\n",
            json!({
                "id": "kb-usage",
                "title": "Base64 文本分析",
                "summary": "s",
                "source": KB_SOURCE,
                "keywords": ["base64", "文本分析"],
                "excerpt": "base64 文本分析"
            })
        ),
    )
    .unwrap();
    path
}

fn approx(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-8,
        "expected {expected}, got {actual}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn usage_and_cost_merge_workflow_dialogue_search_and_embedding() {
    let kb_dir = tempfile::TempDir::new().unwrap();
    let kb_path = write_kb(&kb_dir);
    let mock = MockHttp::start(usage_mock()).await;
    let base = mock.base.clone();
    let kb_for_cfg = kb_path.clone();

    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        dialogue_spec("对话咨询", "如何分析 base64 文本？"),
        search_spec("公开搜索", "base64 编码 writeup"),
        fingerprint_spec("指纹匹配"),
    ]));
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        install_mock_catalog(cfg, &base, &kb_for_cfg);
    })
    .await;
    let created = app
        .create(
            CreateReq::new("统计用量与费用合并")
                .title("用量闭环")
                .text("notes.txt", "base64 文本分析 行数 alpha beta alpha\n")
                .allow_external(true),
        )
        .await;
    let pid = created.problem_id.clone();

    let st = app
        .wait_state(
            &pid,
            "三类外部任务完成并处理",
            Duration::from_secs(30),
            |st| {
                st.tasks.len() == 3
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 3
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;

    // Workflow rounds use the scripted planner usage (10 prompt / 5 completion
    // per call, cost 0). Task stages add:
    //   initial embedding 30 + task fingerprint 30 + dialogue/search report
    //   fingerprints 2*30 + dialogue 40 prompt / 20 completion
    //   costs: initial .00003 + task fingerprint .00003 + report fingerprints
    //   .00006 + dialogue .00012 + search .00075
    let workflow_calls = st.usage.workflow_calls;
    assert_eq!(workflow_calls as usize, planner.calls());
    assert_eq!(st.usage.prompt_tokens, workflow_calls * 10 + 160);
    assert_eq!(st.usage.completion_tokens, workflow_calls * 5 + 20);
    approx(st.usage.cost_spent_usd, 0.00099);
    assert_eq!(st.usage.external_calls, 7);

    // Initial fingerprint usage is recorded on the problem even before any
    // task runs; verify the fingerprint records exist for both materials runs.
    assert!(st.fingerprints.iter().any(|fp| fp.kind == "initial"
        && fp.material_id.as_deref() == Some(created.state.materials[0].id.as_str())));
    assert!(st.fingerprints.iter().any(|fp| fp.kind == "task"));

    let requests = mock.requests();
    let count = |path: &str| {
        requests
            .iter()
            .filter(|r| r.method == "POST" && r.path == path)
            .count()
    };
    assert_eq!(
        count("/v1/embeddings"),
        4,
        "initial + task fingerprint + dialogue/search report fingerprints"
    );
    assert_eq!(
        count("/v1/chat/completions"),
        2,
        "dialogue organizer + reasoning"
    );
    assert_eq!(count("/tools/search"), 1, "one DeepSeek search call");

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn budget_limit_blocks_new_dialogue_search_and_embedding_calls() {
    let kb_dir = tempfile::TempDir::new().unwrap();
    let kb_path = write_kb(&kb_dir);
    let mock = MockHttp::start(usage_mock()).await;
    let base = mock.base.clone();
    let kb_for_cfg = kb_path.clone();

    let planner = ScriptedPlanner::new();
    let app = TestApp::with_scripted(planner, move |cfg| {
        install_mock_catalog(cfg, &base, &kb_for_cfg);
    })
    .await;
    let created = app
        .create(
            CreateReq::new("预算触发任务内拦截")
                .title("预算拦截")
                .text("notes.txt", "base64 文本分析 行数\n")
                .allow_external(true),
        )
        .await;
    let pid = created.problem_id.clone();
    // Let the initial creation round settle (initial embedding call happened).
    let _ = app
        .wait_state(&pid, "初始轮完成", Duration::from_secs(20), |st| {
            st.problem.status == ProblemStatus::WaitingUser
        })
        .await;
    let baseline_requests = mock.request_count();
    let before = app.get_state(&pid).await;
    assert_eq!(baseline_requests, 1, "only the initial embedding call");
    assert_eq!(before.usage.external_calls, 1);
    assert!(before.usage.cost_spent_usd > 0.0);

    // Mark the problem as over budget, then force three already-running
    // attempts through the executor (the claim guard normally blocks new ones).
    let now = baton::util::now_rfc3339();
    let budget_json = json!({
        "max_cost_usd": 0.5,
        "max_wall_seconds": null,
        "window_started_at": now
    })
    .to_string();
    let pid_sql = pid.clone();
    let budget_sql = budget_json.clone();
    let now_sql = now.clone();
    app.state
        .store
        .with_tx(move |tx| {
            tx.execute(
                "UPDATE problems SET status='running', cost_spent_usd=1.0, budget_json=?1, updated_at=?2 WHERE id=?3",
                params![budget_sql, now_sql, pid_sql],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let material_id = created.state.materials[0].id.clone();
    let task_specs = vec![
        (
            "t_dialogue_budget",
            "a_dialogue_budget",
            TaskKind::Dialogue,
            "预算内对话",
            json!({"question": "如何分析这道题？"}),
            vec![req("notes.txt")],
        ),
        (
            "t_search_budget",
            "a_search_budget",
            TaskKind::Search,
            "预算内搜索",
            json!({"query": "base64 writeup"}),
            vec![],
        ),
        (
            "t_fp_budget",
            "a_fp_budget",
            TaskKind::Fingerprint,
            "预算内指纹",
            json!({"material_id": material_id}),
            vec![req("notes.txt")],
        ),
        (
            "t_search_empty_budget",
            "a_search_empty_budget",
            TaskKind::Search,
            "预算内空查询",
            json!({"query": ""}),
            vec![],
        ),
    ];
    for (tid, aid, kind, title, input, requirements) in task_specs {
        insert_running_task(&app, &pid, tid, aid, kind, title, &input, &requirements).await;
    }

    let mut reports_checked = 0usize;
    for (tid, aid, _, _, _, _) in [
        (
            "t_dialogue_budget",
            "a_dialogue_budget",
            TaskKind::Dialogue,
            "",
            json!({}),
            Vec::<MaterialRequirement>::new(),
        ),
        (
            "t_search_budget",
            "a_search_budget",
            TaskKind::Search,
            "",
            json!({}),
            Vec::<MaterialRequirement>::new(),
        ),
        (
            "t_fp_budget",
            "a_fp_budget",
            TaskKind::Fingerprint,
            "",
            json!({}),
            Vec::<MaterialRequirement>::new(),
        ),
        (
            "t_search_empty_budget",
            "a_search_empty_budget",
            TaskKind::Search,
            "",
            json!({}),
            Vec::<MaterialRequirement>::new(),
        ),
    ] {
        let result = app
            .state
            .executor
            .run_attempt(&pid, tid, aid, tokio_util::sync::CancellationToken::new())
            .await
            .expect("executor finalizes budget-blocked attempts");
        assert_eq!(
            result.task_status,
            TaskStatus::Failed,
            "{aid} must fail without calling the service"
        );
        reports_checked += 1;
    }
    assert_eq!(reports_checked, 4);

    let after = app.get_state(&pid).await;
    for (aid, _) in [
        ("a_dialogue_budget", ()),
        ("a_search_budget", ()),
        ("a_fp_budget", ()),
        ("a_search_empty_budget", ()),
    ] {
        let report = after
            .reports
            .iter()
            .find(|r| r.attempt_id == aid)
            .unwrap_or_else(|| panic!("missing report for {aid}"));
        assert_eq!(report.status, ReportStatus::Failed);
        let error = report.error.as_deref().unwrap_or_default();
        assert!(
            error.contains("预算已达上限"),
            "{aid} error must explain the budget: {error}"
        );
        assert!(report.known.is_empty());
    }
    assert_eq!(
        mock.request_count(),
        baseline_requests,
        "no new external HTTP call may be made after the budget is reached"
    );
    assert_eq!(after.usage.external_calls, before.usage.external_calls);
    approx(after.usage.cost_spent_usd, 1.0);

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn budget_hit_after_exploration_skips_search_and_records_usage() {
    let kb_dir = tempfile::TempDir::new().unwrap();
    let kb_path = write_kb(&kb_dir);
    let mock = MockHttp::start(usage_mock()).await;
    let base = mock.base.clone();
    let kb_for_cfg = kb_path.clone();

    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![search_spec("探索搜索", "")]));
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        install_mock_catalog(cfg, &base, &kb_for_cfg);
    })
    .await;
    let created = app
        .create(
            CreateReq::new("budget stop after exploration")
                .title("探索预算")
                .budget(Some(0.00003), None),
        )
        .await;
    let pid = created.problem_id.clone();
    assert_eq!(created.state.materials.len(), 0);

    let st = app
        .wait_state(
            &pid,
            "探索后预算阻止搜索调用",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Failed
                    && st.reports.len() == 1
                    && st.reports[0].status == ReportStatus::Failed
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    let report = &st.reports[0];
    let error = report.error.as_deref().unwrap_or_default();
    assert!(error.contains("预算已达上限"), "error: {error}");
    assert!(report.known.is_empty());

    let requests = mock.requests();
    let chat_requests: Vec<&CapturedHttp> = requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/v1/chat/completions")
        .collect();
    assert_eq!(chat_requests.len(), 1, "exploration model was called once");
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.method == "POST" && r.path == "/tools/search")
            .count(),
        0,
        "search HTTP request must be skipped once the budget is reached"
    );
    // Exploration usage (20 prompt / 10 completion at 0.001/0.002 per 1k)
    // costs $0.00004; the scripted workflow calls cost 0.
    assert_eq!(st.usage.external_calls, 1);
    approx(st.usage.cost_spent_usd, 0.00004);
    assert_eq!(st.usage.prompt_tokens, st.usage.workflow_calls * 10 + 20);
    assert_eq!(st.usage.completion_tokens, st.usage.workflow_calls * 5 + 10);

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn zero_budget_skips_initial_fingerprint_embedding_call() {
    let kb_dir = tempfile::TempDir::new().unwrap();
    let kb_path = write_kb(&kb_dir);
    let mock = MockHttp::start(usage_mock()).await;
    let base = mock.base.clone();
    let kb_for_cfg = kb_path.clone();
    let planner = ScriptedPlanner::new();
    let app = TestApp::with_scripted(planner, move |cfg| {
        install_mock_catalog(cfg, &base, &kb_for_cfg);
    })
    .await;
    let created = app
        .create(
            CreateReq::new("初始指纹预算")
                .title("初始指纹预算")
                .text("notes.txt", "base64 文本分析 行数\n")
                .allow_external(true)
                .budget(Some(0.0), None),
        )
        .await;
    assert_eq!(created.state.materials.len(), 1);
    assert!(
        created.state.fingerprints.is_empty(),
        "embedding call must be skipped once max_cost_usd=0 is already reached"
    );
    assert_eq!(
        mock.request_count(),
        0,
        "no initial embedding HTTP request may be sent at the budget limit"
    );
    assert_eq!(created.state.usage.external_calls, 0);
    approx(created.state.usage.cost_spent_usd, 0.0);
    app.shutdown().await;
}

#[allow(clippy::too_many_arguments)]
async fn insert_running_task(
    app: &TestApp,
    pid: &str,
    tid: &str,
    aid: &str,
    kind: TaskKind,
    title: &str,
    input: &Value,
    requirements: &[MaterialRequirement],
) {
    let now = baton::util::now_rfc3339();
    let tid = tid.to_string();
    let aid = aid.to_string();
    let pid = pid.to_string();
    let title = title.to_string();
    let input_json = serde_json::to_string(input).unwrap();
    let req_json = serde_json::to_string(requirements).unwrap();
    let ws = format!("problems/{pid}/attempts/{aid}/workspace");
    let log_path = format!("problems/{pid}/attempts/{aid}/attempt.log");
    let kind_s = kind.as_str().to_string();
    app.state
        .store
        .with_tx(move |tx| {
            tx.execute(
                "INSERT INTO tasks(id, problem_id, dedupe_key, kind, title, input_json, requirements_json, status, current_attempt_id, attempt_count, created_at, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,'running',?8,1,?9,?9)",
                params![tid, pid, format!("dk_{tid}"), kind_s, title, input_json, req_json, aid, now],
            )?;
            tx.execute(
                "INSERT INTO task_attempts(id, task_id, problem_id, attempt_no, status, workspace_path, log_path, material_versions_json, created_at, started_at)
                 VALUES (?1,?2,?3,1,'running',?4,?5,'[]',?6,?6)",
                params![aid, tid, pid, ws, log_path, now],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}
