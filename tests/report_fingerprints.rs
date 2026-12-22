//! Automatic report fingerprints: executor reports -> fingerprint match ->
//! decision context / state, plus historical backfill after restart.

mod common;

use axum::extract::State;
use baton::config::{FingerprintMode, ModelConfig, ProviderConfig, ProviderKind};
use baton::types::*;
use baton::workflow::PlannerError;
use common::*;
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn write_kb(dir: &tempfile::TempDir, id: &str, keywords: &[&str]) -> std::path::PathBuf {
    let path = dir.path().join(format!("{id}.jsonl"));
    let line = json!({
        "id": id,
        "title": "报告指纹知识条目",
        "summary": "报告指纹测试条目",
        "source": "https://example.invalid/report-kb",
        "keywords": keywords,
        "excerpt": "报告指纹测试摘录"
    });
    std::fs::write(&path, format!("{line}\n")).expect("write KB");
    path
}

fn report_fingerprints(st: &ProblemState) -> Vec<&FingerprintView> {
    st.fingerprints
        .iter()
        .filter(|fp| fp.kind == "report")
        .collect()
}

fn embedding_mock_reply() -> impl Fn(&CapturedHttp) -> MockReply + Send + Sync + 'static {
    |req: &CapturedHttp| {
        let body = req.body_json();
        let count = body["input"].as_array().map(Vec::len).unwrap_or(0);
        let data: Vec<Value> = (0..count)
            .map(|index| json!({"index": index, "embedding": [1.0, 0.0]}))
            .collect();
        MockReply::ok_json(
            json!({
                "object": "list",
                "model": body["model"].as_str().unwrap_or("report-embed"),
                "data": data,
                "usage": {"prompt_tokens": 30, "total_tokens": 30}
            })
            .to_string(),
        )
    }
}

async fn wait_report_fingerprint(app: &TestApp, pid: &str, label: &str) -> ProblemState {
    app.wait_state(pid, label, Duration::from_secs(25), |st| {
        st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
            && st.reports.len() == 1
            && st.reports.iter().all(|r| r.processed_round.is_some())
            && st.problem.status == ProblemStatus::WaitingUser
            && report_fingerprints(st).len() == 1
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shell_report_creates_report_fingerprint_and_feeds_next_context() {
    let kb_dir = tempfile::TempDir::new().unwrap();
    let kb_path = write_kb(&kb_dir, "kb-report", &["base64", "exif"]);
    let planner = ScriptedPlanner::new();
    let marker = "PRIVATE_MARKER_REPORT_FP";
    let candidate = "flag{report_fp_candidate}";
    let command = format!("printf 'base64 {marker} {candidate} exif\\n'");
    planner.push_plan(plan_with_tasks(vec![shell_spec("报告指纹探测", &command)]));
    planner.push_plan(plan_conclusion("已收到报告指纹参考", &[]));

    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        cfg.fingerprint.kb_path = kb_path;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("纯文本目标：分析报告输出")
                .title("报告自动指纹")
                .markers(&[marker]),
        )
        .await;
    let pid = created.problem_id.clone();
    assert!(
        created.state.materials.is_empty(),
        "no materials on purpose"
    );

    let st = wait_report_fingerprint(&app, &pid, "报告处理并生成 report 指纹").await;
    let task_id = st.tasks[0].id.clone();
    let attempt_id = st.tasks[0].attempts[0].id.clone();
    let report_id = st.reports[0].id.clone();

    let fps = report_fingerprints(&st);
    assert_eq!(fps.len(), 1);
    let fp = fps[0];
    assert_eq!(fp.kind, "report");
    assert!(
        fp.material_id.is_none(),
        "pure-text reports bind no material"
    );
    assert_eq!(fp.task_id.as_deref(), Some(task_id.as_str()));
    assert_eq!(fp.attempt_id.as_deref(), Some(attempt_id.as_str()));
    assert_eq!(fp.status, ModuleStatus::Ok);
    assert_eq!(fp.backend, "local-keyword");
    assert!(fp.error.is_none());
    assert!(fp.candidates.iter().any(|c| c.kb_id == "kb-report"
        && c.material_version_id.is_none()
        && c.matched_fields == vec!["content".to_string()]));

    let contexts = planner.contexts();
    assert_eq!(contexts.len(), 2, "initial plan + report round");
    assert_eq!(contexts[0].fingerprints.len(), 0);
    let ctx_fps: Vec<&DecisionFingerprint> = contexts[1]
        .fingerprints
        .iter()
        .filter(|fp| fp.kind == "report")
        .collect();
    assert_eq!(
        ctx_fps.len(),
        1,
        "report fingerprint reaches next context once"
    );
    assert_eq!(ctx_fps[0].task_id.as_deref(), Some(task_id.as_str()));
    assert_eq!(ctx_fps[0].kb_id.as_deref(), Some("kb-report"));
    assert_eq!(ctx_fps[0].backend, "local-keyword");
    assert_eq!(ctx_fps[0].status, ModuleStatus::Ok);
    assert!(ctx_fps[0].material_id.is_none());
    assert!(ctx_fps[0].material_version_id.is_none());
    assert!(contexts[1].new_reports.iter().any(|r| r.id == report_id));

    let context_json = serde_json::to_string(&contexts[1]).unwrap();
    assert!(!context_json.contains(marker), "private marker leaked");
    assert!(!context_json.contains(candidate), "candidate leaked");
    assert!(context_json.contains("[REDACTED_PRIVATE]"));
    assert!(context_json.contains("[REDACTED_CANDIDATE]"));

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_fingerprint_is_not_duplicated_when_a_round_retries() {
    let kb_dir = tempfile::TempDir::new().unwrap();
    let kb_path = write_kb(&kb_dir, "kb-retry", &["base64"]);
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec(
        "输出报告",
        "printf 'base64 report for retry\\n'",
    )]));
    planner.push_error(PlannerError::timeout("模拟主模型超时".to_string()));
    planner.set_default_plan(plan_conclusion("重试后已处理报告", &[]));

    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        cfg.fingerprint.kb_path = kb_path;
    })
    .await;
    let created = app
        .create(CreateReq::new("报告指纹重试去重").title("重试不重复指纹"))
        .await;
    let pid = created.problem_id.clone();

    // Round 2 fails with a retryable timeout; the engine automatically retries
    // and re-runs the same pending report on round 3.
    let settled = app
        .wait_state(
            &pid,
            "模型超时自动重试后处理报告且不重复生成指纹",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
                    && st.runs.len() == 3
                    && st.runs[1].status == "failed"
                    && st.runs[2].status == "committed"
                    && st.problem.status == ProblemStatus::WaitingUser
                    && report_fingerprints(st).len() == 1
            },
        )
        .await;
    assert_eq!(settled.reports[0].processed_round, Some(3));
    let fp_id = report_fingerprints(&settled)[0].id.clone();
    let attempt_id = settled.reports[0].attempt_id.clone();

    let fps = report_fingerprints(&settled);
    assert_eq!(
        fps.len(),
        1,
        "retry must not duplicate the report fingerprint"
    );
    assert_eq!(fps[0].id, fp_id);
    assert_eq!(fps[0].attempt_id.as_deref(), Some(attempt_id.as_str()));

    let contexts = planner.contexts();
    assert_eq!(contexts.len(), 3);
    let report_fps: Vec<&DecisionFingerprint> = contexts[2]
        .fingerprints
        .iter()
        .filter(|fp| fp.kind == "report")
        .collect();
    assert_eq!(
        report_fps.len(),
        1,
        "context still carries one report fingerprint"
    );
    assert_eq!(
        settled
            .fingerprints
            .iter()
            .filter(
                |fp| fp.kind == "report" && fp.attempt_id.as_deref() == Some(attempt_id.as_str())
            )
            .count(),
        1
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_fingerprint_records_no_match_and_unconfigured() {
    // NoMatch: local KB has no matching keyword.
    let kb_dir = tempfile::TempDir::new().unwrap();
    let kb_path = write_kb(&kb_dir, "kb-none", &["neverpresentkeyword"]);
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec(
        "普通输出",
        "printf 'plain report without any keyword\\n'",
    )]));
    planner.push_plan(plan_conclusion("无匹配", &[]));
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        cfg.fingerprint.kb_path = kb_path;
    })
    .await;
    let created = app.create(CreateReq::new("无匹配报告指纹")).await;
    let pid = created.problem_id.clone();
    let st = wait_report_fingerprint(&app, &pid, "NoMatch 报告指纹落库").await;
    let fp = report_fingerprints(&st)[0];
    assert_eq!(fp.status, ModuleStatus::NoMatch);
    assert!(fp.candidates.is_empty());
    assert!(fp.error.is_none());
    assert_eq!(fp.backend, "local-keyword");
    let ctx_fp = planner
        .last_context()
        .unwrap()
        .fingerprints
        .into_iter()
        .find(|fp| fp.kind == "report")
        .expect("NoMatch report fingerprint still present in context");
    assert_eq!(ctx_fp.status, ModuleStatus::NoMatch);
    app.shutdown().await;

    // Unconfigured: no network, explicit failure record.
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec(
        "未配置输出",
        "printf 'base64 report\\n'",
    )]));
    planner.push_plan(plan_conclusion("未配置", &[]));
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.fingerprint.mode = baton::config::FingerprintMode::Unconfigured;
    })
    .await;
    let created = app.create(CreateReq::new("未配置报告指纹")).await;
    let pid = created.problem_id.clone();
    let st = wait_report_fingerprint(&app, &pid, "Unconfigured 报告指纹落库").await;
    let fp = report_fingerprints(&st)[0];
    assert_eq!(fp.status, ModuleStatus::Unconfigured);
    assert!(fp.candidates.is_empty());
    assert_eq!(fp.backend, "unconfigured");
    assert!(
        fp.error.as_deref().unwrap_or("").contains("未配置"),
        "error: {:?}",
        fp.error
    );
    assert_eq!(st.usage.external_calls, 0);
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_fingerprint_embedding_sanitizes_outbound_and_counts_usage() {
    let kb_dir = tempfile::TempDir::new().unwrap();
    let kb_path = write_kb(&kb_dir, "kb-embed-report", &["base64"]);
    let mock = MockHttp::start(embedding_mock_reply()).await;
    let base = mock.base.clone();
    let planner = ScriptedPlanner::new();
    let marker = "PRIVATE_MARKER_EMBED_REPORT";
    let candidate = "flag{embed_report_candidate}";
    let secret = "sk-embed-report-secret-123456";
    let command = format!("printf 'base64 {marker} {candidate} token={secret}\\n'");
    planner.push_plan(plan_with_tasks(vec![shell_spec("嵌入路径报告", &command)]));
    planner.push_plan(plan_conclusion("嵌入路径完成", &[]));

    let kb_for_cfg = kb_path.clone();
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        cfg.fingerprint.mode = baton::config::FingerprintMode::Embedding;
        cfg.fingerprint.kb_share_allowed = true;
        cfg.fingerprint.base_url = Some(base);
        cfg.fingerprint.api_key = Some("sk-test-fingerprint".to_string());
        cfg.fingerprint.model = Some("report-embed".to_string());
        cfg.fingerprint.kb_path = kb_for_cfg;
        cfg.fingerprint.timeout_secs = 5;
        cfg.fingerprint.min_score = 0.0;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("嵌入报告指纹脱敏与用量")
                .markers(&[marker])
                .allow_external(false),
        )
        .await;
    let pid = created.problem_id.clone();
    let st = wait_report_fingerprint(&app, &pid, "embedding 报告指纹完成").await;
    let fp = report_fingerprints(&st)[0];
    assert_eq!(fp.status, ModuleStatus::Ok);
    assert_eq!(fp.backend, "embedding:report-embed");
    assert!(fp
        .candidates
        .iter()
        .any(|c| c.kb_id == "kb-embed-report" && c.material_version_id.is_none()));
    assert_eq!(
        fp.error.as_deref(),
        None,
        "unexpected error: {:?}",
        fp.error
    );

    // One report fingerprint embedding call; no material initial fingerprint.
    let requests = mock.requests();
    assert_eq!(
        requests.len(),
        1,
        "only the report fingerprint embedding call"
    );
    assert_eq!(requests[0].path, "/v1/embeddings");
    let body = requests[0].body_json();
    let inputs = body["input"].as_array().expect("embedding inputs");
    let query = inputs[0].as_str().expect("query text");
    assert!(query.starts_with("summary: "), "query: {query}");
    assert!(query.contains("[REDACTED_PRIVATE]"));
    assert!(query.contains("[REDACTED_CANDIDATE]"));
    assert!(query.contains("[REDACTED_SECRET]"));
    assert!(!query.contains(marker));
    assert!(!query.contains(candidate));
    assert!(!query.contains(secret));

    let workflow_calls = st.usage.workflow_calls;
    assert_eq!(workflow_calls, 2);
    assert_eq!(
        st.usage.prompt_tokens,
        workflow_calls * 10 + 30,
        "embedding usage merged into problem usage"
    );
    assert_eq!(st.usage.completion_tokens, workflow_calls * 5);
    assert_eq!(st.usage.external_calls, 1);

    let context_json = serde_json::to_string(&planner.last_context().unwrap()).unwrap();
    assert!(!context_json.contains(marker));
    assert!(!context_json.contains(candidate));
    assert!(!context_json.contains(secret));
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn historical_report_fingerprints_backfilled_after_restart_and_not_repeated() {
    let kb_dir = tempfile::TempDir::new().unwrap();
    let kb_path = write_kb(&kb_dir, "kb-backfill", &["base64"]);
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec(
        "历史报告任务",
        "printf 'base64 historical report output\\n'",
    )]));
    planner.push_plan(plan_conclusion("历史轮完成", &[]));
    let kb_for_cfg = kb_path.clone();
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        cfg.fingerprint.kb_path = kb_for_cfg;
    })
    .await;
    let created = app
        .create(CreateReq::new("历史报告指纹回填").title("等待中的历史题"))
        .await;
    let pid = created.problem_id.clone();
    let st = wait_report_fingerprint(&app, &pid, "新报告指纹生成").await;
    let task_id = st.tasks[0].id.clone();
    let attempt_id = st.reports[0].attempt_id.clone();
    // Simulate an older problem persisted before report fingerprints existed.
    let pid_sql = pid.clone();
    app.state
        .store
        .with_tx(move |tx| {
            tx.execute(
                "DELETE FROM fingerprints WHERE problem_id=?1 AND kind='report'",
                params![pid_sql],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let stripped = app.get_state(&pid).await;
    assert!(report_fingerprints(&stripped).is_empty());
    assert_eq!(stripped.problem.status, ProblemStatus::WaitingUser);

    let data_dir = app.data_dir().to_path_buf();
    app.crash().await;

    // Restart: historical report fingerprints are backfilled asynchronously
    // without waiting for new reports or invoking the planner.
    let planner2 = ScriptedPlanner::new();
    let kb_for_restart = kb_path.clone();
    let app2 = TestApp::start_in(
        &data_dir,
        move |cfg| {
            cfg.fingerprint.kb_path = kb_for_restart;
        },
        planner2.clone(),
    )
    .await;
    let backfilled = app2
        .wait_state(
            &pid,
            "重启后回填历史 report 指纹",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && report_fingerprints(st).len() == 1
            },
        )
        .await;
    let fp = report_fingerprints(&backfilled)[0];
    let backfilled_id = fp.id.clone();
    assert_eq!(fp.status, ModuleStatus::Ok);
    assert_eq!(fp.backend, "local-keyword");
    assert_eq!(fp.task_id.as_deref(), Some(task_id.as_str()));
    assert_eq!(fp.attempt_id.as_deref(), Some(attempt_id.as_str()));
    assert!(fp.material_id.is_none());
    assert!(fp.candidates.iter().any(|c| c.kb_id == "kb-backfill"));
    assert_eq!(planner2.calls(), 0, "backfill must not call the planner");

    // Explicit re-run is idempotent (including after another restart).
    assert_eq!(app2.state.backfill_report_fingerprints().await, 0);
    let again = app2.get_state(&pid).await;
    assert_eq!(report_fingerprints(&again).len(), 1);
    assert_eq!(report_fingerprints(&again)[0].id, backfilled_id);
    app2.crash().await;

    let planner3 = ScriptedPlanner::new();
    let kb_for_restart = kb_path.clone();
    let app3 = TestApp::start_in(
        &data_dir,
        move |cfg| {
            cfg.fingerprint.kb_path = kb_for_restart;
        },
        planner3.clone(),
    )
    .await;
    let settled = app3
        .wait_state(
            &pid,
            "再次重启后不重复生成",
            Duration::from_secs(15),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 1
                    && st.reports.len() == 1
            },
        )
        .await;
    assert_eq!(app3.state.backfill_report_fingerprints().await, 0);
    let final_state = app3.get_state(&pid).await;
    assert_eq!(report_fingerprints(&final_state).len(), 1);
    assert_eq!(report_fingerprints(&final_state)[0].id, backfilled_id);
    assert_eq!(settled.tasks.len(), 1);
    assert_eq!(planner3.calls(), 0);
    app3.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_fingerprint_cost_exhausting_budget_stops_before_planner() {
    let kb_dir = tempfile::TempDir::new().unwrap();
    let kb_path = write_kb(&kb_dir, "kb-budget-mid", &["base64"]);
    let mock = MockHttp::start(embedding_mock_reply()).await;
    let base = mock.base.clone();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec(
        "预算报告任务",
        "printf 'base64 budget report\\n'",
    )]));
    // No second plan is enqueued: a report-processing round would consume the
    // default empty plan and increment planner.calls().
    let kb_for_cfg = kb_path.clone();
    let base_for_cfg = base.clone();
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        cfg.providers.insert(
            "mock-provider".to_string(),
            ProviderConfig {
                kind: ProviderKind::OpenAiCompatible,
                base_url: base_for_cfg.clone(),
                api_key: Some("sk-test-budget-embed".to_string()),
                api_key_env: None,
                timeout_secs: 5,
            },
        );
        cfg.models.insert(
            "embed-model".to_string(),
            ModelConfig {
                provider: "mock-provider".to_string(),
                model: "report-embed".to_string(),
                temperature: 0.1,
                max_tokens: None,
                context_length: None,
                reasoning_effort: None,
                input_cost_per_1k: 0.001,
                output_cost_per_1k: 0.0,
                timeout_secs: 5,
            },
        );
        cfg.roles.embedding = Some("embed-model".to_string());
        cfg.fingerprint.mode = FingerprintMode::Embedding;
        cfg.fingerprint.kb_share_allowed = true;
        cfg.fingerprint.base_url = Some(base_for_cfg);
        cfg.fingerprint.model = Some("report-embed".to_string());
        cfg.fingerprint.kb_path = kb_for_cfg;
        cfg.fingerprint.timeout_secs = 5;
        cfg.fingerprint.min_score = 0.0;
        cfg.report_batch_wait_ms = 0;
    })
    .await;

    // 30 prompt tokens * $0.001/1k = $0.00003, which exceeds the $0.00002
    // budget during report fingerprinting (before the planner call).
    let created = app
        .create(
            CreateReq::new("报告指纹消耗预算后停止调用模型")
                .title("报告指纹预算复查")
                .budget(Some(0.00002), None),
        )
        .await;
    let pid = created.problem_id.clone();
    let state = app
        .wait_state(
            &pid,
            "报告指纹消耗预算后进入预算等待",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
                    && st.problem.status == ProblemStatus::WaitingUser
                    && st
                        .problem
                        .waiting_reason
                        .as_ref()
                        .map(|w| w.code == WaitingCode::BudgetLimit)
                        .unwrap_or(false)
            },
        )
        .await;

    assert_eq!(
        planner.calls(),
        1,
        "the planner must not be invoked for the budget-blocked report round"
    );
    assert_eq!(
        state.runs.len(),
        1,
        "no decision run row is created once report fingerprints exhaust the budget"
    );
    assert_eq!(
        state.usage.workflow_calls, 1,
        "only the initial decision round called the planner"
    );
    assert_eq!(
        mock.request_count(),
        1,
        "one report fingerprint embedding request was made"
    );
    assert!(state
        .fingerprints
        .iter()
        .any(|fp| fp.kind == "report" && fp.status == ModuleStatus::Ok));
    assert!(
        state.usage.cost_spent_usd >= 0.00002,
        "fingerprint cost must be recorded: {}",
        state.usage.cost_spent_usd
    );
    assert_eq!(
        state.reports[0].processed_round, None,
        "the pending report must be retained"
    );
    let waiting = state
        .problem
        .waiting_reason
        .as_ref()
        .expect("waiting reason");
    assert_eq!(waiting.code, WaitingCode::BudgetLimit);
    assert!(waiting.message.contains("费用"), "{}", waiting.message);

    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "round_started"), 1);
    assert_eq!(event_count(&events, "round_failed"), 0);

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backfill_respects_budget_and_skips_external_calls() {
    let kb_dir = tempfile::TempDir::new().unwrap();
    let kb_path = write_kb(&kb_dir, "kb-budget", &["base64"]);
    let mock = MockHttp::start(embedding_mock_reply()).await;
    let base = mock.base.clone();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec(
        "预算报告任务",
        "printf 'base64 budget report\\n'",
    )]));
    planner.push_plan(plan_conclusion("预算轮完成", &[]));
    let kb_for_cfg = kb_path.clone();
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        cfg.fingerprint.mode = baton::config::FingerprintMode::Embedding;
        cfg.fingerprint.kb_share_allowed = true;
        cfg.fingerprint.base_url = Some(base);
        cfg.fingerprint.model = Some("report-embed".to_string());
        cfg.fingerprint.kb_path = kb_for_cfg;
        cfg.fingerprint.timeout_secs = 5;
        cfg.fingerprint.min_score = 0.0;
    })
    .await;
    let created = app.create(CreateReq::new("预算限制下回填报告指纹")).await;
    let pid = created.problem_id.clone();
    let st = wait_report_fingerprint(&app, &pid, "自动报告指纹生成").await;
    assert_eq!(mock.request_count(), 1, "automatic report fingerprint call");
    let external_before = st.usage.external_calls;
    let prompt_before = st.usage.prompt_tokens;

    // Simulate historical data without report fingerprints and an exhausted budget.
    let pid_sql = pid.clone();
    app.state
        .store
        .with_tx(move |tx| {
            tx.execute(
                "DELETE FROM fingerprints WHERE problem_id=?1 AND kind='report'",
                params![pid_sql.clone()],
            )?;
            let now = baton::util::now_rfc3339();
            let budget = json!({
                "max_cost_usd": 0.5,
                "max_wall_seconds": null,
                "window_started_at": now
            })
            .to_string();
            tx.execute(
                "UPDATE problems SET cost_spent_usd=1.0, budget_json=?1, updated_at=?2 WHERE id=?3",
                params![budget, now, pid_sql],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let created_count = app.state.backfill_report_fingerprints().await;
    assert_eq!(created_count, 1, "budget-blocked record is still persisted");
    assert_eq!(
        mock.request_count(),
        1,
        "no external embedding call once max_cost_usd is reached"
    );
    let after = app.get_state(&pid).await;
    assert_eq!(after.usage.external_calls, external_before);
    assert_eq!(after.usage.prompt_tokens, prompt_before);
    let fp = report_fingerprints(&after)[0];
    assert_eq!(fp.status, ModuleStatus::Error);
    assert!(
        fp.error.as_deref().unwrap_or("").contains("费用已达上限")
            || fp.error.as_deref().unwrap_or("").contains("预算"),
        "error: {:?}",
        fp.error
    );
    assert!(fp.candidates.is_empty());

    assert_eq!(app.state.backfill_report_fingerprints().await, 0);
    assert_eq!(mock.request_count(), 1);
    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// Concurrent automatic report fingerprint matching
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct ConcurrentEmbedState {
    in_flight: Arc<AtomicUsize>,
    max_in_flight: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    delay_ms: u64,
}

async fn concurrent_embed_handler(
    State(ctx): State<ConcurrentEmbedState>,
    request: axum::extract::Request,
) -> axum::response::Response {
    use axum::body::Body;
    use axum::http::StatusCode;
    use axum::response::Response;

    let body = axum::body::to_bytes(request.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let count = parsed["input"].as_array().map(Vec::len).unwrap_or(0);
    ctx.calls.fetch_add(1, Ordering::SeqCst);
    let current = ctx.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    ctx.max_in_flight.fetch_max(current, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(ctx.delay_ms)).await;
    ctx.in_flight.fetch_sub(1, Ordering::SeqCst);
    let data: Vec<Value> = (0..count)
        .map(|index| json!({"index": index, "embedding": [1.0, 0.0]}))
        .collect();
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "object": "list",
                "model": "report-embed",
                "data": data,
                "usage": {"prompt_tokens": 30, "total_tokens": 30}
            })
            .to_string(),
        ))
        .expect("concurrent embed response")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_report_fingerprints_match_in_parallel_and_persist_all() {
    use axum::Router;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let kb_dir = tempfile::TempDir::new().unwrap();
    let kb_path = write_kb(&kb_dir, "kb-concurrent", &["base64"]);
    let gate = Gate::new();
    let names: Vec<String> = (0..4).map(|index| format!("report-{index}")).collect();
    let tasks: Vec<TaskSpec> = names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            gate.gated_spec(
                &format!("并发报告任务{index}"),
                name,
                &format!("printf 'base64 concurrent report {index}\\n'"),
            )
        })
        .collect();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(tasks));

    let state = ConcurrentEmbedState {
        in_flight: Arc::new(AtomicUsize::new(0)),
        max_in_flight: Arc::new(AtomicUsize::new(0)),
        calls: Arc::new(AtomicUsize::new(0)),
        delay_ms: 150,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind concurrent embed mock");
    let addr = listener.local_addr().expect("concurrent embed addr");
    let server_state = state.clone();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            Router::new()
                .fallback(concurrent_embed_handler)
                .with_state(server_state),
        )
        .await;
    });
    let base = format!("http://{addr}");
    let kb_for_cfg = kb_path.clone();
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        cfg.fingerprint.mode = FingerprintMode::Embedding;
        cfg.fingerprint.kb_share_allowed = true;
        cfg.fingerprint.base_url = Some(base);
        cfg.fingerprint.api_key = Some("sk-test-concurrent-embed".to_string());
        cfg.fingerprint.model = Some("report-embed".to_string());
        cfg.fingerprint.kb_path = kb_for_cfg;
        cfg.fingerprint.timeout_secs = 5;
        cfg.fingerprint.min_score = 0.0;
        cfg.report_batch_wait_ms = 500;
    })
    .await;
    let created = app
        .create(CreateReq::new("多份报告并行生成指纹").title("并行报告指纹"))
        .await;
    let pid = created.problem_id.clone();
    gate.wait_ready_count(&names, 4, Duration::from_secs(20))
        .await;
    gate.release_all(&names);

    let st = app
        .wait_state(
            &pid,
            "四份报告并行指纹完成且全部处理",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 4
                    && st
                        .tasks
                        .iter()
                        .all(|task| task.status == TaskStatus::Completed)
                    && st.reports.len() == 4
                    && st
                        .reports
                        .iter()
                        .all(|report| report.processed_round.is_some())
                    && report_fingerprints(st).len() == 4
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;

    assert_eq!(state.calls.load(Ordering::SeqCst), 4, "one call per report");
    let max_concurrent = state.max_in_flight.load(Ordering::SeqCst);
    assert!(
        max_concurrent >= 2,
        "report fingerprint matching must run concurrently, max in flight was {max_concurrent}"
    );

    for report in &st.reports {
        let fp = report_fingerprints(&st)
            .into_iter()
            .find(|fp| fp.attempt_id.as_deref() == Some(report.attempt_id.as_str()))
            .unwrap_or_else(|| panic!("missing report fingerprint for {}", report.id));
        assert_eq!(fp.status, ModuleStatus::Ok);
        assert_eq!(fp.task_id.as_deref(), Some(report.task_id.as_str()));
        assert!(fp
            .candidates
            .iter()
            .any(|candidate| candidate.kb_id == "kb-concurrent"));
    }

    let workflow_calls = st.usage.workflow_calls;
    assert_eq!(
        st.usage.prompt_tokens,
        workflow_calls * 10 + 4 * 30,
        "all four embedding usages counted once each"
    );
    assert_eq!(st.usage.completion_tokens, workflow_calls * 5);
    assert_eq!(st.usage.external_calls, 4);

    handle.abort();
    app.shutdown().await;
}
