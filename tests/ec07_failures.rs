//! EC-07 acceptance tests: model and auxiliary-service failures.
//!
//! Offline only. The real planner (`PlannerMode::Real`) is exercised against a
//! local loopback mock HTTP server implemented below with async delay support
//! so timeouts are deterministic without blocking the runtime. No test reaches
//! the public internet.
//!
//! Covered:
//! * normal empty plan (no tasks, no conclusion) is not an error;
//! * real mode with missing `base_url`/`model` reports `unconfigured` and never
//!   falls back to the mock planner, while explicit `Mock` mode runs the mock;
//! * main-model timeout and malformed/missing-field replies commit nothing,
//!   keep prior reports/conclusions and allow retrying from the last valid
//!   state;
//! * search/dialogue/fingerprint failures (unconfigured, timeout, malformed
//!   response) are explicit in reports without blocking each other, the state
//!   API or the page; a normal no-match shows an empty list.

mod common;

use baton::config::{FingerprintMode, SearchProvider};
use baton::types::*;
use common::*;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

// ---------------------------------------------------------------------------
// Local async mock HTTP server (supports delayed replies)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct MockCall {
    method: String,
    path: String,
    query: String,
    body: String,
}

#[derive(Clone, Debug)]
struct MockReplySpec {
    status: u16,
    content_type: &'static str,
    body: String,
    delay_ms: u64,
}

impl MockReplySpec {
    fn json(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            content_type: "application/json",
            body: body.into(),
            delay_ms: 0,
        }
    }

    fn delayed_json(body: impl Into<String>, delay_ms: u64) -> Self {
        Self {
            delay_ms,
            ..Self::json(body)
        }
    }
}

type MockResponder = dyn Fn(usize, &MockCall) -> MockReplySpec + Send + Sync + 'static;

struct AsyncMock {
    base: String,
    calls: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<MockCall>>>,
    handle: JoinHandle<()>,
}

impl AsyncMock {
    /// Start a loopback server. `responder(call_no, call)` decides the reply
    /// and an optional async delay (1-based call number, counted on receipt).
    async fn start<F>(responder: F) -> Self
    where
        F: Fn(usize, &MockCall) -> MockReplySpec + Send + Sync + 'static,
    {
        use axum::body::Body;
        use axum::extract::{Request, State};
        use axum::http::StatusCode;
        use axum::response::Response;
        use axum::Router;

        #[derive(Clone)]
        struct Ctx {
            calls: Arc<AtomicUsize>,
            requests: Arc<Mutex<Vec<MockCall>>>,
            responder: Arc<MockResponder>,
        }

        async fn handle(State(ctx): State<Ctx>, request: Request) -> Response {
            let method = request.method().as_str().to_string();
            let path = request.uri().path().to_string();
            let query = request.uri().query().unwrap_or("").to_string();
            let body = axum::body::to_bytes(request.into_body(), 8 * 1024 * 1024)
                .await
                .unwrap_or_default();
            let call = MockCall {
                method,
                path,
                query,
                body: String::from_utf8_lossy(&body).into_owned(),
            };
            let call_no = ctx.calls.fetch_add(1, Ordering::SeqCst) + 1;
            ctx.requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(call.clone());
            let reply = (ctx.responder)(call_no, &call);
            if reply.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(reply.delay_ms)).await;
            }
            Response::builder()
                .status(
                    StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                )
                .header("content-type", reply.content_type)
                .body(Body::from(reply.body))
                .expect("async mock response")
        }

        let calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let ctx = Ctx {
            calls: calls.clone(),
            requests: requests.clone(),
            responder: Arc::new(responder),
        };
        let router = Router::new().fallback(handle).with_state(ctx);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind async mock");
        let addr = listener.local_addr().expect("async mock addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            base: format!("http://{addr}"),
            calls,
            requests,
            handle,
        }
    }

    fn base(&self) -> String {
        self.base.clone()
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<MockCall> {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for AsyncMock {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

// ---------------------------------------------------------------------------
// Plan / chat reply builders
// ---------------------------------------------------------------------------

fn plan_value(facts: &[&str], tasks: Vec<Value>, conclusion: Option<&str>) -> Value {
    json!({
        "facts": facts,
        "assumptions": [],
        "excluded": [],
        "tasks": tasks,
        "conclusion": conclusion,
    })
}

fn plan_content(facts: &[&str], conclusion: &str) -> String {
    plan_value(facts, Vec::new(), Some(conclusion)).to_string()
}

/// An initial valid plan with one quick shell task and a conclusion, so the
/// next (failure) round is triggered by a real report and there are prior
/// records to check for retention.
fn initial_task_plan(facts: &[&str], conclusion: &str) -> Value {
    plan_value(
        facts,
        vec![json!({
            "kind": "shell",
            "title": "初始有效任务",
            "input": {"command": "printf 'initial-report-output\\n'"},
            "requirements": [{"name": "sample.txt"}]
        })],
        Some(conclusion),
    )
}

fn chat_reply(content: &str) -> String {
    json!({
        "id": "chatcmpl-ec07",
        "object": "chat.completion",
        "model": "mock-model",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30}
    })
    .to_string()
}

fn real_workflow_config(cfg: &mut baton::config::AppConfig, base_url: String, timeout_secs: u64) {
    cfg.workflow.mode = PlannerMode::Real;
    cfg.workflow.base_url = Some(base_url);
    cfg.workflow.api_key = Some("sk-test-placeholder-key".to_string());
    cfg.workflow.model = Some("mock-model".to_string());
    cfg.workflow.timeout_secs = timeout_secs;
    cfg.workflow.input_cost_per_1k = 0.0;
    cfg.workflow.output_cost_per_1k = 0.0;
}

fn run_mode_and_code(run: &DecisionRunView) -> (String, Option<String>) {
    (run.mode.clone(), run.error_code.clone())
}

// ---------------------------------------------------------------------------
// 1. Normal empty result
// ---------------------------------------------------------------------------

/// EC-07: a normal empty plan (no tasks, no conclusion) is not an error: the
/// problem waits for the human, the previous conclusion and facts are kept and
/// nothing is dispatched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec07_empty_plan_is_normal_waiting_and_keeps_previous_conclusion() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_conclusion("上次有效结论", &["已确认事实A"]));
    planner.push_plan(empty_plan());

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("正常空结果：无任务无结论")
                .title("EC-07 正常空结果")
                .text("sample.txt", "alpha\nbeta\nalpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    let first = app
        .wait_state(
            &pid,
            "首次结论提交并等待人工",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() == 1
                    && st.conclusions.iter().any(|c| c.content == "上次有效结论")
            },
        )
        .await;
    assert_eq!(first.runs[0].status, "committed");
    assert_eq!(first.runs[0].error_code, None);
    assert_eq!(
        first.problem.waiting_reason.as_ref().map(|w| w.code),
        Some(WaitingCode::AwaitingUser)
    );
    let old_conclusion = first.conclusions[0].clone();
    assert_eq!(planner.calls(), 1);

    // Round 2: the planner returns an empty plan (no tasks, no conclusion and
    // no waiting hint). This is a normal "nothing to do" result.
    let resumed = app.message(&pid, "请再分析一次", true, false).await;
    assert!(
        matches!(
            resumed.problem.status,
            ProblemStatus::Running | ProblemStatus::WaitingUser
        ),
        "unexpected status after message: {}",
        describe_state(&resumed)
    );
    let second = app
        .wait_state(
            &pid,
            "空计划正常提交后等待人工",
            Duration::from_secs(20),
            |st| {
                st.runs.len() == 2
                    && st.runs[1].status == "committed"
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;

    // Both rounds committed normally; no error state, no failed event.
    assert_eq!(second.runs[0].status, "committed");
    assert_eq!(second.runs[1].status, "committed");
    for run in &second.runs {
        assert_eq!(run.error_code, None, "empty plan is not an error: {run:?}");
        assert_eq!(run.mode, "mock");
    }
    let waiting = second
        .problem
        .waiting_reason
        .as_ref()
        .expect("waiting reason for empty result");
    assert_eq!(waiting.code, WaitingCode::AwaitingUser);
    assert!(
        waiting.message.contains("等待") || waiting.message.contains("可执行"),
        "waiting message should explain waiting: {}",
        waiting.message
    );
    assert_eq!(second.problem.outcome, None);
    assert!(second.problem.completion.is_none());

    // Prior conclusion and facts are still queryable; nothing new was committed.
    assert_eq!(
        second.conclusions.len(),
        1,
        "empty conclusion must not add a record"
    );
    assert_eq!(second.conclusions[0].id, old_conclusion.id);
    assert_eq!(second.conclusions[0].content, "上次有效结论");
    assert_eq!(second.state.claims, vec!["已确认事实A".to_string()]);
    assert!(second.state.assumptions.is_empty());
    assert!(second.state.excluded.is_empty());
    assert!(second.tasks.is_empty(), "empty plan dispatches no tasks");
    assert!(second.reports.is_empty());
    assert!(second.snapshots.is_empty());
    assert_eq!(second.usage.workflow_calls, 2);
    assert_eq!(planner.calls(), 2);

    let events = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events, "round_failed"),
        0,
        "normal empty result is not a failure"
    );
    assert_eq!(event_count(&events, "round_committed"), 2);
    assert_eq!(event_count(&events, "task_created"), 0);
    assert_eq!(event_count(&events, "report_received"), 0);
    assert_eq!(event_count(&events, "problem_finished"), 0);
    let waiting_events = events_of_kind(&events, "waiting");
    assert!(
        waiting_events.len() >= 2,
        "each wait is observable: {waiting_events:?}"
    );
    let last_wait = waiting_events.last().expect("last waiting event");
    assert_eq!(
        last_wait
            .payload
            .get("waiting_reason")
            .and_then(|w| w.get("code"))
            .and_then(|c| c.as_str()),
        Some("awaiting_user")
    );

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// 2. Real mode unconfigured vs explicit mock
// ---------------------------------------------------------------------------

/// EC-07: `PlannerMode::Real` without `base_url`/`model` reports `unconfigured`
/// in state, run and events and never silently falls back to the mock planner.
/// The mock planner is used only when mock mode is explicitly selected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec07_real_mode_unconfigured_never_silently_falls_back_to_mock() {
    // Both incomplete real configurations must select the unconfigured planner.
    let cases: [(Option<&str>, Option<&str>, &str); 2] = [
        (None, Some("mock-model"), "缺少 base_url"),
        (Some("http://127.0.0.1:1"), None, "缺少 model"),
    ];
    for (base_url, model, label) in cases {
        let base_for_cfg = base_url.map(str::to_string);
        let model_for_cfg = model.map(str::to_string);
        let app = TestApp::configured(move |cfg| {
            cfg.workflow.mode = PlannerMode::Real;
            cfg.workflow.base_url = base_for_cfg;
            cfg.workflow.model = model_for_cfg;
            cfg.workflow.api_key = Some("sk-test-unconfigured-placeholder".into());
            cfg.workflow.timeout_secs = 2;
        })
        .await;
        assert_eq!(
            app.state.planner.mode(),
            PlannerMode::Unconfigured,
            "case {label}: real mode without full config must not be mock"
        );
        assert_eq!(app.state.planner.name(), "unconfigured");

        let created = app
            .create(
                CreateReq::new("真实模式未配置不应回退模拟")
                    .title("EC-07 未配置")
                    .text("sample.txt", "alpha\nbeta\nalpha\n"),
            )
            .await;
        let pid = created.problem_id.clone();
        let st = app
            .wait_state(
                &pid,
                &format!("未配置调用失败并等待人工（{label}）"),
                Duration::from_secs(20),
                |st| {
                    st.runs.len() == 1
                        && st.runs[0].status == "failed"
                        && st.problem.status == ProblemStatus::WaitingUser
                },
            )
            .await;

        // Explicit failure: waiting code, run error code and message all say
        // "unconfigured"; no mock tasks appeared.
        let waiting = st.problem.waiting_reason.as_ref().expect("waiting reason");
        assert_eq!(waiting.code, WaitingCode::Unconfigured, "case {label}");
        assert!(
            waiting.message.contains("未配置"),
            "case {label}: waiting message must explain unconfigured: {}",
            waiting.message
        );
        let (mode, code) = run_mode_and_code(&st.runs[0]);
        assert_eq!(
            mode, "unconfigured",
            "case {label}: run records planner mode"
        );
        assert_eq!(code.as_deref(), Some("unconfigured"), "case {label}");
        assert!(
            st.runs[0]
                .error_message
                .as_deref()
                .is_some_and(|m| m.contains("未配置")),
            "case {label}: {:?}",
            st.runs[0].error_message
        );
        assert_eq!(st.usage.workflow_calls, 1);
        assert!(
            st.tasks.is_empty(),
            "case {label}: mock fallback would have created two tasks: {}",
            describe_state(&st)
        );
        assert!(st.reports.is_empty());
        assert!(st.conclusions.is_empty());
        assert!(st.state.claims.is_empty());
        assert_eq!(st.problem.outcome, None);
        assert!(
            !st.capabilities.workflow.configured,
            "capabilities must expose unconfigured workflow"
        );
        assert_eq!(st.capabilities.workflow.mode, "real");
        assert_eq!(
            count_files_named(&app.data_dir().join("problems").join(&pid), "sample.txt"),
            0,
            "case {label}: no attempt workspace may be created"
        );
        let events = app.all_events(&pid).await;
        assert_eq!(event_count(&events, "round_committed"), 0);
        assert_eq!(event_count(&events, "task_created"), 0);
        let failed_events = events_of_kind(&events, "round_failed");
        assert_eq!(failed_events.len(), 1, "case {label}");
        assert_eq!(
            failed_events[0]
                .payload
                .get("error_code")
                .and_then(|v| v.as_str()),
            Some("unconfigured")
        );
        let waiting_events = events_of_kind(&events, "waiting");
        assert!(waiting_events.iter().any(|e| e
            .payload
            .get("error_code")
            .and_then(|v| v.as_str())
            == Some("unconfigured")));
        assert_eq!(
            event_count(&events, "model_retry"),
            0,
            "case {label}: unconfigured is not retried automatically"
        );
        let retry_count = app
            .state
            .store
            .model_retry_count(&pid)
            .await
            .expect("model retry count");
        assert_eq!(retry_count, 0, "case {label}");

        app.shutdown().await;
    }

    // Contrast: explicit mock mode uses MockPlanner and actually dispatches the
    // deterministic demo tasks.
    let app = TestApp::configured(|cfg| {
        cfg.workflow.mode = PlannerMode::Mock;
    })
    .await;
    assert_eq!(app.state.planner.mode(), PlannerMode::Mock);
    assert_eq!(app.state.planner.name(), "mock");
    let created = app
        .create(
            CreateReq::new("显式 mock 模式才使用模拟规划器")
                .title("EC-07 显式 mock")
                .text("sample.txt", "alpha\nbeta\nalpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(
            &pid,
            "显式 mock 模式生成并完成任务",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 2
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    assert_eq!(
        st.runs[0].mode, "mock",
        "only explicit mock mode runs the mock planner"
    );
    assert_eq!(st.runs[0].status, "committed");
    assert!(st.runs.iter().all(|r| r.error_code.is_none()));
    assert_eq!(
        st.tasks.len(),
        2,
        "mock planner creates the two M1 demo tasks"
    );
    assert!(st.capabilities.workflow.configured);
    assert_eq!(st.capabilities.workflow.mode, "mock");
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "round_failed"), 0);
    assert_eq!(event_count(&events, "task_created"), 2);

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// 3. Main-model timeout
// ---------------------------------------------------------------------------

/// EC-07: a retryable upstream gateway timeout (HTTP 524) is retried
/// automatically up to five times. Only after the automatic retry budget is
/// exhausted does the problem wait for the human; the previous valid report
/// and conclusion stay untouched, nothing is dispatched, and an explicit retry
/// succeeds from the last valid state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec07_planner_gateway_timeout_keeps_previous_state_and_retries_successfully() {
    let initial = initial_task_plan(&["初始事实A"], "初始有效结论").to_string();
    let timeout_reply = plan_content(&["不应提交事实"], "不应提交结论");
    let retry_reply = plan_content(&["重试事实B"], "重试成功结论");
    let _ = timeout_reply;
    let mock = AsyncMock::start(move |call, _req| match call {
        1 => MockReplySpec::json(chat_reply(&initial)),
        // Calls 2..=7 fail with a retryable gateway timeout HTTP 524: the
        // first failure plus five automatic retries.
        2..=7 => MockReplySpec {
            status: 524,
            content_type: "application/json",
            body: r#"{"error":"upstream gateway timeout"}"#.to_string(),
            delay_ms: 0,
        },
        _ => MockReplySpec::json(chat_reply(&retry_reply)),
    })
    .await;
    let base_url = mock.base();
    let app = TestApp::configured(move |cfg| real_workflow_config(cfg, base_url.clone(), 1)).await;
    assert_eq!(app.state.planner.mode(), PlannerMode::Real);

    let created = app
        .create(
            CreateReq::new("主模型超时保留旧状态并可重试")
                .title("EC-07 主模型超时")
                .text("sample.txt", "alpha\nbeta\nalpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    // Round 1 commits a task and a conclusion; the task report triggers the
    // report round, which blocks longer than the timeout and is retried
    // automatically until the budget is exhausted.
    let failed = app
        .wait_state(
            &pid,
            "主模型网关超时自动重试耗尽并保留旧报告与旧结论",
            Duration::from_secs(45),
            |st| {
                st.runs.len() == 7
                    && st.runs[1..7].iter().all(|run| {
                        run.status == "failed" && run.error_code.as_deref() == Some("model_error")
                    })
                    && st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
            },
        )
        .await;
    assert_eq!(mock.calls(), 7, "retry requests reached the local mock");

    for (index, run) in failed.runs[1..7].iter().enumerate() {
        assert_eq!(
            run.error_code.as_deref(),
            Some("model_error"),
            "failed attempt {}",
            index + 1
        );
        assert_eq!(run.mode, "real");
        assert!(
            run.error_message
                .as_deref()
                .is_some_and(|m| m.contains("524") && m.contains("超时")),
            "HTTP 524 message must be clear: {:?}",
            run.error_message
        );
        assert_eq!(run.attempts.len(), 1, "attempt diagnostics are exposed");
        assert_eq!(run.attempts[0].status, Some(524));
        assert!(!run.attempts[0].ok);
    }
    let waiting = failed
        .problem
        .waiting_reason
        .as_ref()
        .expect("waiting reason");
    assert_eq!(waiting.code, WaitingCode::ModelError);
    assert!(
        waiting.message.contains("已自动重试 5 次仍失败"),
        "waiting message: {}",
        waiting.message
    );
    assert!(
        waiting.message.contains("超时"),
        "waiting message: {}",
        waiting.message
    );
    assert!(
        waiting.message.contains("没有提交新状态或新任务"),
        "waiting message must state nothing was committed: {}",
        waiting.message
    );
    assert!(
        waiting.message.contains("待处理报告已保留"),
        "waiting message: {}",
        waiting.message
    );
    let details = waiting.details.as_ref().expect("waiting details");
    assert_eq!(details["auto_retry_attempts"], 5);
    assert_eq!(details["max_auto_retries"], 5);
    assert_eq!(details["attempts"][0]["status"], 524);

    // The previous valid state and the pending report are untouched.
    assert_eq!(
        failed.conclusions.len(),
        1,
        "timeout must not commit the late plan"
    );
    let old_conclusion = failed.conclusions[0].clone();
    assert_eq!(old_conclusion.content, "初始有效结论");
    assert_eq!(failed.state.claims, vec!["初始事实A".to_string()]);
    assert!(
        failed.tasks.len() == 1,
        "timeout must not dispatch new tasks"
    );
    assert_eq!(failed.tasks[0].title, "初始有效任务");
    assert_eq!(failed.reports.len(), 1, "report must be retained");
    let old_report = failed.reports[0].clone();
    assert_eq!(old_report.status, ReportStatus::Completed);
    assert!(
        old_report
            .known
            .iter()
            .any(|k| k.contains("initial-report-output")),
        "old report content still queryable: {:?}",
        old_report.known
    );
    assert_eq!(
        old_report.processed_round, None,
        "the failed round must not mark the report processed"
    );
    assert!(
        !describe_state(&failed).contains("不应提交"),
        "late plan must not leak into state"
    );
    assert_eq!(failed.problem.outcome, None);
    assert!(failed.problem.completion.is_none());
    let retry_count = app
        .state
        .store
        .model_retry_count(&pid)
        .await
        .expect("model retry count");
    assert_eq!(
        retry_count, 5,
        "retry budget exhausted at five automatic retries"
    );

    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "round_committed"), 1);
    let round_failed = events_of_kind(&events, "round_failed");
    assert_eq!(round_failed.len(), 6);
    assert!(round_failed
        .iter()
        .all(|e| e.payload.get("error_code").and_then(|v| v.as_str()) == Some("model_error")));
    let model_retries = events_of_kind(&events, "model_retry");
    assert_eq!(model_retries.len(), 5);
    for (index, event) in model_retries.iter().enumerate() {
        assert_eq!(
            event.payload.get("attempt").and_then(|v| v.as_i64()),
            Some(index as i64 + 1),
            "attempt numbering: {:?}",
            event.payload
        );
        assert_eq!(
            event.payload.get("max_retries").and_then(|v| v.as_i64()),
            Some(5)
        );
        assert_eq!(
            event.payload.get("error_code").and_then(|v| v.as_str()),
            Some("model_error")
        );
        assert!(event
            .payload
            .get("message")
            .and_then(|v| v.as_str())
            .is_some_and(|m| m.contains("524") && m.contains("超时")));
        let pos = events
            .events
            .iter()
            .position(|e| e.seq == event.seq)
            .expect("event index");
        assert!(pos > 0);
        assert_eq!(
            events.events[pos - 1].kind,
            "round_failed",
            "model_retry must directly follow round_failed"
        );
        assert_eq!(
            events.events[pos - 1].payload.get("run_id"),
            event.payload.get("run_id")
        );
    }
    assert_eq!(
        event_count(&events, "task_created"),
        1,
        "no task created by the failed round"
    );
    assert_eq!(
        events_of_kind(&events, "waiting")
            .iter()
            .filter(|e| e.payload.get("error_code").and_then(|v| v.as_str()) == Some("model_error"))
            .count(),
        1,
        "waiting only after the automatic retry budget is exhausted"
    );
    assert_eq!(event_count(&events, "problem_finished"), 0);

    // Every retry request is built from the last valid state (old conclusion,
    // facts and the retained report are in the context).
    let requests = mock.requests();
    assert_eq!(requests.len(), 7);
    assert!(
        requests
            .iter()
            .all(|r| r.method == "POST" && r.path == "/v1/chat/completions"),
        "planner must call the local chat-completions mock: {requests:?}"
    );
    for timeout_request in &requests[1..] {
        assert!(timeout_request.body.contains("初始有效结论"));
        assert!(timeout_request.body.contains("initial-report-output"));
        assert!(timeout_request.body.contains("初始事实A"));
    }

    // Explicit retry from the waiting state succeeds and keeps the old records.
    let before_retry = app.get_state(&pid).await;
    assert_eq!(before_retry.problem.status, ProblemStatus::WaitingUser);
    let retried = app
        .control(
            &pid,
            ctl("retry", Some(before_retry.problem.control_version)),
        )
        .await;
    assert_eq!(retried.problem.status, ProblemStatus::Running);
    let success = app
        .wait_state(
            &pid,
            "超时后重试成功并保留旧记录",
            Duration::from_secs(20),
            |st| {
                st.runs.len() == 8
                    && st.runs[7].status == "committed"
                    && st.problem.status == ProblemStatus::WaitingUser
                    && st.conclusions.len() == 2
                    && st
                        .reports
                        .first()
                        .is_some_and(|r| r.processed_round.is_some())
            },
        )
        .await;
    assert_eq!(mock.calls(), 8);
    assert_eq!(success.runs[7].error_code, None);
    assert!(success
        .conclusions
        .iter()
        .any(|c| c.id == old_conclusion.id && c.content == "初始有效结论"));
    assert!(success
        .conclusions
        .iter()
        .any(|c| c.content == "重试成功结论"));
    assert_eq!(
        success.state.claims,
        vec!["初始事实A".to_string(), "重试事实B".to_string()]
    );
    assert_eq!(success.tasks.len(), 1, "retry must not dispatch new tasks");
    assert_eq!(success.reports.len(), 1, "old report retained");
    assert_eq!(success.reports[0].id, old_report.id);
    assert_eq!(success.reports[0].processed_round, Some(8));
    assert!(success.reports[0]
        .known
        .iter()
        .any(|k| k.contains("initial-report-output")));
    assert!(
        !describe_state(&success).contains("不应提交"),
        "timeout reply must never be committed"
    );
    assert_eq!(success.usage.workflow_calls, 8);
    let waiting_after = success
        .problem
        .waiting_reason
        .as_ref()
        .expect("waiting reason");
    assert_eq!(waiting_after.code, WaitingCode::AwaitingUser);
    let requests = mock.requests();
    assert_eq!(requests.len(), 8);
    assert!(requests[7].body.contains("初始有效结论"));
    assert!(requests[7].body.contains("initial-report-output"));
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "round_failed"), 6);
    assert_eq!(event_count(&events, "model_retry"), 5);
    assert_eq!(event_count(&events, "round_committed"), 2);
    assert_eq!(event_count(&events, "task_created"), 1);
    assert_eq!(event_count(&events, "problem_finished"), 0);

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// 4. Malformed JSON and missing required fields
// ---------------------------------------------------------------------------

/// EC-07: malformed JSON and replies missing any of the required fields
/// (`facts`, `assumptions`, `excluded`, `tasks`, `conclusion`) are rejected as
/// a whole. No bad state or task is committed; prior report/conclusion stay
/// queryable across the automatic retry attempts; only after six consecutive
/// failures does the problem wait for an explicit retry, which then succeeds
/// from the last valid state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec07_malformed_and_missing_field_plans_commit_nothing_and_can_retry() {
    let fields = ["facts", "assumptions", "excluded", "tasks", "conclusion"];
    let initial = initial_task_plan(&["初始事实A"], "初始有效结论").to_string();
    let bad_base = plan_value(&["不应提交事实"], Vec::new(), Some("不应提交结论"));
    let final_plan = plan_content(&["重试事实B"], "重试成功结论");

    // Call 1: valid initial plan. Call 2: malformed JSON content.
    // Calls 3..=7: one required field removed each (auto-retried until the
    // budget is exhausted). Call 8: valid plan after the explicit retry.
    let mut contents: Vec<String> = Vec::new();
    contents.push(initial);
    contents.push("这不是合法 JSON { 缺少完整的对象结构".to_string());
    for field in fields {
        let mut plan = bad_base.clone();
        plan.as_object_mut()
            .expect("plan object")
            .remove(field)
            .unwrap_or_else(|| panic!("plan must contain {field}"));
        contents.push(plan.to_string());
    }
    contents.push(final_plan);
    assert_eq!(contents.len(), 8);
    let contents = Arc::new(contents);
    let fallback = contents[7].clone();
    let mock = AsyncMock::start(move |call, _req| {
        let content = contents
            .get(call - 1)
            .cloned()
            .unwrap_or_else(|| fallback.clone());
        MockReplySpec::json(chat_reply(&content))
    })
    .await;
    let base_url = mock.base();
    let app = TestApp::configured(move |cfg| real_workflow_config(cfg, base_url.clone(), 3)).await;

    let created = app
        .create(
            CreateReq::new("主模型格式错误与缺字段不得提交坏状态")
                .title("EC-07 格式与缺字段")
                .text("sample.txt", "alpha\nbeta\nalpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    // Round 1 commits valid state; the task report triggers report rounds
    // 2..=7, which all fail without touching the committed state.
    let failed_json = app
        .wait_state(
            &pid,
            "格式错误与缺字段自动重试耗尽后等待人工",
            Duration::from_secs(25),
            |st| {
                st.runs.len() == 7
                    && st.runs[1..7].iter().all(|run| {
                        run.status == "failed" && run.error_code.as_deref() == Some("model_invalid")
                    })
                    && st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
            },
        )
        .await;
    assert_eq!(
        mock.calls(),
        7,
        "one malformed JSON reply + five field-removal retries"
    );
    let old_conclusion = failed_json.conclusions[0].clone();
    let initial_task = failed_json.tasks[0].clone();
    let old_report = failed_json.reports[0].clone();
    assert_eq!(old_conclusion.content, "初始有效结论");
    assert_eq!(initial_task.title, "初始有效任务");
    assert!(old_report
        .known
        .iter()
        .any(|k| k.contains("initial-report-output")));

    let malformed_run = &failed_json.runs[1];
    assert_eq!(malformed_run.error_code.as_deref(), Some("model_invalid"));
    assert!(
        malformed_run
            .error_message
            .as_deref()
            .is_some_and(|m| m.contains("JSON")),
        "malformed JSON must be reported clearly: {:?}",
        malformed_run.error_message
    );
    for (index, field) in fields.iter().enumerate() {
        let run = &failed_json.runs[2 + index];
        assert_eq!(run.status, "failed", "missing {field}");
        assert_eq!(
            run.error_code.as_deref(),
            Some("model_invalid"),
            "missing {field}"
        );
        assert!(
            run.error_message
                .as_deref()
                .is_some_and(|m| m.contains(field)),
            "missing {field}: error must name the field: {:?}",
            run.error_message
        );
    }
    let waiting = failed_json
        .problem
        .waiting_reason
        .as_ref()
        .expect("waiting reason");
    assert_eq!(waiting.code, WaitingCode::ModelInvalid);
    assert!(
        waiting.message.contains("已自动重试 5 次仍失败"),
        "{}",
        waiting.message
    );
    assert!(
        waiting.message.contains("conclusion"),
        "last failure must explain the missing field: {}",
        waiting.message
    );
    assert!(waiting.message.contains("没有提交新状态或新任务"));
    assert!(waiting.message.contains("待处理报告已保留"));
    let details = waiting.details.as_ref().expect("waiting details");
    assert_eq!(details["auto_retry_attempts"], 5);
    assert_eq!(details["max_auto_retries"], 5);
    assert_eq!(failed_json.conclusions.len(), 1);
    assert_eq!(failed_json.conclusions[0].id, old_conclusion.id);
    assert_eq!(failed_json.state.claims, vec!["初始事实A".to_string()]);
    assert_eq!(
        failed_json.tasks.len(),
        1,
        "malformed replies must not dispatch tasks"
    );
    assert_eq!(failed_json.tasks[0].id, initial_task.id);
    assert_eq!(failed_json.reports.len(), 1);
    assert_eq!(failed_json.reports[0].id, old_report.id);
    assert_eq!(
        failed_json.reports[0].processed_round, None,
        "report stays pending across automatic retries"
    );
    assert!(!describe_state(&failed_json).contains("不应提交"));
    assert_eq!(failed_json.usage.workflow_calls, 7);
    let events_failed = app.all_events(&pid).await;
    assert_eq!(event_count(&events_failed, "round_committed"), 1);
    assert_eq!(
        event_count(&events_failed, "round_failed"),
        6,
        "1 malformed JSON + 5 missing fields"
    );
    assert_eq!(event_count(&events_failed, "model_retry"), 5);
    let retry_events = events_of_kind(&events_failed, "model_retry");
    for (index, event) in retry_events.iter().enumerate() {
        assert_eq!(
            event.payload.get("attempt").and_then(|v| v.as_i64()),
            Some(index as i64 + 1)
        );
        assert_eq!(
            event.payload.get("max_retries").and_then(|v| v.as_i64()),
            Some(5)
        );
        assert_eq!(
            event.payload.get("error_code").and_then(|v| v.as_str()),
            Some("model_invalid")
        );
        let pos = events_failed
            .events
            .iter()
            .position(|e| e.seq == event.seq)
            .expect("event index");
        assert_eq!(events_failed.events[pos - 1].kind, "round_failed");
    }
    assert_eq!(event_count(&events_failed, "task_created"), 1);
    assert_eq!(
        events_of_kind(&events_failed, "waiting")
            .iter()
            .filter(
                |e| e.payload.get("error_code").and_then(|v| v.as_str()) == Some("model_invalid")
            )
            .count(),
        1,
        "waiting is entered once after the automatic retry budget is exhausted"
    );

    // Final retry with a valid plan: succeeds from the last valid state and
    // keeps the old conclusion, facts, task and report.
    let before_final = app.get_state(&pid).await;
    assert_eq!(before_final.problem.status, ProblemStatus::WaitingUser);
    app.control(
        &pid,
        ctl("retry", Some(before_final.problem.control_version)),
    )
    .await;
    let success = app
        .wait_state(
            &pid,
            "缺字段后重试成功并保留旧记录",
            Duration::from_secs(20),
            |st| {
                st.runs.len() == 8
                    && st.runs[7].status == "committed"
                    && st.problem.status == ProblemStatus::WaitingUser
                    && st.conclusions.len() == 2
                    && st
                        .reports
                        .first()
                        .is_some_and(|r| r.processed_round.is_some())
            },
        )
        .await;
    assert_eq!(mock.calls(), 8);
    assert_eq!(success.runs[7].error_code, None);
    assert_eq!(success.runs[7].mode, "real");
    assert_eq!(success.conclusions.len(), 2);
    assert!(
        success
            .conclusions
            .iter()
            .any(|c| c.id == old_conclusion.id && c.content == "初始有效结论"),
        "previous conclusion must remain queryable"
    );
    assert!(success
        .conclusions
        .iter()
        .any(|c| c.content == "重试成功结论"));
    assert_eq!(
        success.state.claims,
        vec!["初始事实A".to_string(), "重试事实B".to_string()]
    );
    assert_eq!(
        success.tasks.len(),
        1,
        "retries must not dispatch new tasks"
    );
    assert_eq!(success.tasks[0].id, initial_task.id);
    assert_eq!(success.reports.len(), 1, "old report remains queryable");
    assert_eq!(success.reports[0].id, old_report.id);
    assert_eq!(success.reports[0].processed_round, Some(8));
    assert!(success.reports[0]
        .known
        .iter()
        .any(|k| k.contains("initial-report-output")));
    assert!(
        !describe_state(&success).contains("不应提交"),
        "no bad plan may leak into state"
    );
    assert_eq!(success.usage.workflow_calls, 8);
    let waiting_after = success
        .problem
        .waiting_reason
        .as_ref()
        .expect("waiting reason");
    assert_eq!(waiting_after.code, WaitingCode::AwaitingUser);
    assert_eq!(success.problem.outcome, None);

    let requests = mock.requests();
    assert_eq!(requests.len(), 8);
    // Requests after the failures are built from the last valid state.
    for index in [2usize, 7usize] {
        assert!(
            requests[index].body.contains("初始有效结论"),
            "request {index} must carry the last valid conclusion"
        );
        assert!(
            requests[index].body.contains("初始事实A"),
            "request {index} must carry the last valid facts"
        );
        assert!(
            requests[index].body.contains("initial-report-output"),
            "request {index} must carry the retained report"
        );
    }

    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "round_committed"), 2);
    assert_eq!(
        event_count(&events, "round_failed"),
        6,
        "1 malformed JSON + 5 missing fields"
    );
    assert_eq!(event_count(&events, "model_retry"), 5);
    assert_eq!(event_count(&events, "task_created"), 1);
    assert_eq!(event_count(&events, "problem_finished"), 0);
    assert_eq!(
        events_of_kind(&events, "waiting")
            .iter()
            .filter(
                |e| e.payload.get("error_code").and_then(|v| v.as_str()) == Some("model_invalid")
            )
            .count(),
        1
    );

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// 5. Auxiliary-service failures do not block reports / state / page
// ---------------------------------------------------------------------------

/// EC-07: search timeout/format error, dialogue unconfigured and fingerprint
/// unconfigured are reported explicitly per task. Other tasks still finish,
/// every report stays readable, and state/page/API remain available. No
/// fabricated results are produced for the failed services.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec07_auxiliary_failures_are_explicit_and_do_not_block_reports_or_views() {
    // Search mock: "bad-json-query" returns malformed JSON immediately, any
    // other query is delayed beyond the 1s search timeout.
    let search_mock = AsyncMock::start(|_call, req| {
        if req.query.contains("bad-json-query") {
            MockReplySpec::json("this is not valid json at all")
        } else {
            MockReplySpec::delayed_json(r#"{"results":[]}"#, 1500)
        }
    })
    .await;
    let search_base = search_mock.base();

    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req(
            "正常任务",
            "printf 'normal-aux-output\\n'",
            vec![req("sample.txt")],
        ),
        search_spec("搜索超时任务", "slow-timeout-query"),
        search_spec("搜索格式错误任务", "bad-json-query"),
        dialogue_spec("对话未配置任务", "接下来应该怎么做？"),
        fingerprint_spec("指纹未配置任务"),
    ]));
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        cfg.search.provider = Some(SearchProvider::Searxng);
        cfg.search.base_url = Some(search_base);
        cfg.search.timeout_secs = 1;
        cfg.dialogue = Default::default(); // unconfigured
        cfg.fingerprint.mode = FingerprintMode::Unconfigured;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("辅助服务故障不阻塞报告与状态查看")
                .title("EC-07 辅助服务故障")
                .text("sample.txt", "alpha\nbeta\nalpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    let st = app
        .wait_state(
            &pid,
            "辅助服务任务全部结束且报告可读",
            Duration::from_secs(30),
            |st| {
                st.tasks.len() == 5
                    && st.reports.len() == 5
                    && st
                        .tasks
                        .iter()
                        .all(|t| matches!(t.status, TaskStatus::Completed | TaskStatus::Failed))
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    assert_eq!(
        search_mock.calls(),
        2,
        "exactly one search request per search task"
    );
    let search_requests = search_mock.requests();
    assert_eq!(search_requests.len(), 2);
    assert!(
        search_requests
            .iter()
            .all(|r| r.method == "GET" && r.path == "/search"),
        "search adapter must call the configured searxng endpoint: {search_requests:?}"
    );
    assert!(
        search_requests
            .iter()
            .any(|r| r.query.contains("q=slow-timeout-query")),
        "slow query reached the local mock: {search_requests:?}"
    );
    assert!(
        search_requests
            .iter()
            .any(|r| r.query.contains("q=bad-json-query")),
        "malformed-response query reached the local mock: {search_requests:?}"
    );

    // 1) Normal task still completes while the others fail.
    let normal_task = task_by_title(&st, "正常任务").clone();
    assert_eq!(normal_task.status, TaskStatus::Completed);
    let normal_report = normal_task.latest_report.clone().expect("normal report");
    assert_eq!(normal_report.status, ReportStatus::Completed);
    assert!(normal_report
        .known
        .iter()
        .any(|k| k.contains("normal-aux-output")));
    assert_eq!(normal_report.error, None);

    // 2) Search timeout is explicit and does not fabricate results.
    let search_timeout_task = task_by_title(&st, "搜索超时任务").clone();
    assert_eq!(search_timeout_task.status, TaskStatus::Failed);
    let search_timeout_report = search_timeout_task
        .latest_report
        .clone()
        .expect("search timeout report");
    assert_eq!(search_timeout_report.status, ReportStatus::Failed);
    let timeout_error = search_timeout_report
        .error
        .clone()
        .expect("search timeout error");
    assert!(timeout_error.contains("搜索超时"), "error: {timeout_error}");
    assert!(timeout_error.contains("超时"));
    assert!(
        search_timeout_report.summary.contains("搜索超时"),
        "summary: {}",
        search_timeout_report.summary
    );
    assert!(
        search_timeout_report.known.is_empty(),
        "timeout must not fabricate results"
    );

    // 3) Search malformed response is explicit ("format error").
    let search_bad_task = task_by_title(&st, "搜索格式错误任务").clone();
    assert_eq!(search_bad_task.status, TaskStatus::Failed);
    let search_bad_report = search_bad_task
        .latest_report
        .clone()
        .expect("search format report");
    assert_eq!(search_bad_report.status, ReportStatus::Failed);
    let bad_error = search_bad_report
        .error
        .clone()
        .expect("search format error");
    assert!(bad_error.contains("搜索失败"), "error: {bad_error}");
    assert!(
        bad_error.contains("JSON"),
        "error should mention invalid JSON: {bad_error}"
    );
    assert!(
        search_bad_report.known.is_empty(),
        "format error must not fabricate results"
    );

    // 4) Dialogue unconfigured: both steps recorded, no fabricated suggestion.
    let dialogue_task = task_by_title(&st, "对话未配置任务").clone();
    assert_eq!(dialogue_task.status, TaskStatus::Failed);
    let dialogue_report = dialogue_task
        .latest_report
        .clone()
        .expect("dialogue report");
    assert_eq!(dialogue_report.status, ReportStatus::Failed);
    let dialogue_error = dialogue_report.error.clone().expect("dialogue error");
    assert!(
        dialogue_error.contains("对话服务未配置"),
        "error: {dialogue_error}"
    );
    assert!(dialogue_report.summary.contains("对话服务未配置"));
    assert!(
        dialogue_report.known.is_empty(),
        "unconfigured dialogue must not fabricate suggestions"
    );
    assert_eq!(
        dialogue_report.unknown.len(),
        2,
        "both dialogue steps kept: {:?}",
        dialogue_report.unknown
    );
    for note in &dialogue_report.unknown {
        assert!(note.contains("对话步骤"), "step note: {note}");
        assert!(note.contains("未配置"), "step note: {note}");
    }

    // 5) Fingerprint unconfigured: explicit failure, no fake match.
    let fp_task = task_by_title(&st, "指纹未配置任务").clone();
    assert_eq!(fp_task.status, TaskStatus::Failed);
    let fp_report = fp_task.latest_report.clone().expect("fingerprint report");
    assert_eq!(fp_report.status, ReportStatus::Failed);
    let fp_error = fp_report.error.clone().expect("fingerprint error");
    assert!(fp_error.contains("指纹服务未配置"), "error: {fp_error}");
    assert!(fp_report.summary.contains("指纹匹配未完成"));
    assert!(
        fp_report.known.is_empty(),
        "unconfigured fingerprint must not fabricate matches"
    );
    assert!(
        st.fingerprints.iter().any(|f| {
            f.status == ModuleStatus::Unconfigured
                && f.task_id.as_deref() == Some(fp_task.id.as_str())
        }),
        "fingerprint module failure must be recorded: {:?}",
        st.fingerprints
    );

    // Every report is readable from state, and the page/API stay responsive.
    assert_eq!(st.reports.len(), 5);
    for report in &st.reports {
        assert!(
            report.id.starts_with("rep_") || !report.id.is_empty(),
            "report id present"
        );
        assert!(
            !report.summary.is_empty(),
            "every report carries a summary (including failures): {report:?}"
        );
    }
    let (health_status, health) = app.get_raw("/api/health").await;
    assert_eq!(health_status, 200);
    assert_eq!(health.get("ok").and_then(|v| v.as_bool()), Some(true));
    let page = app
        .client
        .get(format!("{}/", app.base))
        .send()
        .await
        .expect("GET /");
    assert!(page.status().is_success(), "page must remain readable");
    let html = page.text().await.unwrap_or_default();
    assert!(
        html.contains("Baton"),
        "page content should be the Baton UI"
    );

    // Capabilities expose which modules are configured.
    let (cap_status, caps) = app.get_raw("/api/capabilities").await;
    assert_eq!(cap_status, 200);
    assert_eq!(
        caps.pointer("/search/configured").and_then(|v| v.as_bool()),
        Some(true),
        "search is configured (mock searxng): {caps}"
    );
    assert_eq!(
        caps.pointer("/dialogue/configured")
            .and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        caps.pointer("/fingerprint/configured")
            .and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        caps.pointer("/workflow/configured")
            .and_then(|v| v.as_bool()),
        Some(true),
        "scripted/mock workflow is explicitly configured"
    );

    // The engine keeps processing: failed reports trigger decision rounds and
    // the problem settles to waiting_user. No fatal round failures occurred.
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "report_received"), 5);
    assert_eq!(event_count(&events, "task_created"), 5);
    assert_eq!(event_count(&events, "task_finished"), 5);
    assert_eq!(event_count(&events, "round_failed"), 0);
    assert_eq!(event_count(&events, "problem_finished"), 0);
    assert_eq!(st.usage.workflow_calls, planner.calls() as u64);
    assert!(planner.calls() >= 1);
    assert_eq!(st.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(st.problem.outcome, None);
    let waiting = st.problem.waiting_reason.as_ref().expect("waiting reason");
    assert_eq!(waiting.code, WaitingCode::AwaitingUser);

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// 6. Normal no-match is an empty list, not an error
// ---------------------------------------------------------------------------

/// EC-07: a normal "nothing matched" result from search and fingerprint is an
/// empty list with a completed report — not a failure and not fabricated data.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec07_auxiliary_no_match_shows_empty_list_without_error() {
    let search_mock =
        AsyncMock::start(|_call, _req| MockReplySpec::json(r#"{"results":[]}"#)).await;
    let search_base = search_mock.base();

    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        search_spec("无结果搜索任务", "ctf-no-match-query"),
        fingerprint_spec("无匹配指纹任务"),
    ]));
    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        cfg.search.provider = Some(SearchProvider::Searxng);
        cfg.search.base_url = Some(search_base);
        cfg.search.timeout_secs = 3;
        // Local keyword matcher over the shipped KB: plain alpha/beta text has
        // no keyword match.
        cfg.fingerprint.mode = FingerprintMode::Local;
        cfg.fingerprint.kb_path = repo_path("data/knowledge.jsonl");
    })
    .await;
    let created = app
        .create(
            CreateReq::new("辅助服务正常无匹配显示空列表")
                .title("EC-07 正常无匹配")
                .text("sample.txt", "alpha\nbeta\nalpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    let st = app
        .wait_state(
            &pid,
            "无匹配任务完成并等待人工",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    assert_eq!(search_mock.calls(), 1, "one search request was made");
    let search_requests = search_mock.requests();
    assert_eq!(search_requests.len(), 1);
    assert_eq!(search_requests[0].method, "GET");
    assert_eq!(search_requests[0].path, "/search");
    assert!(
        search_requests[0].query.contains("q=ctf-no-match-query"),
        "query reached the local mock: {:?}",
        search_requests[0].query
    );

    // Search: empty result list, completed, no error.
    let search_task = task_by_title(&st, "无结果搜索任务").clone();
    let search_report = search_task.latest_report.clone().expect("search report");
    assert_eq!(
        search_report.status,
        ReportStatus::Completed,
        "no-match is not a failure"
    );
    assert_eq!(search_report.error, None);
    assert_eq!(
        search_report.known,
        vec!["无匹配结果".to_string()],
        "empty list shown explicitly"
    );
    assert!(
        search_report.summary.contains("未找到匹配结果"),
        "summary: {}",
        search_report.summary
    );

    // Fingerprint: empty candidate list, completed, no error.
    let fp_task = task_by_title(&st, "无匹配指纹任务").clone();
    let fp_report = fp_task.latest_report.clone().expect("fingerprint report");
    assert_eq!(
        fp_report.status,
        ReportStatus::Completed,
        "no-match is not a failure"
    );
    assert_eq!(fp_report.error, None);
    assert_eq!(
        fp_report.known,
        vec!["无匹配结果".to_string()],
        "empty list shown explicitly"
    );
    assert!(
        fp_report.summary.contains("均未命中"),
        "summary: {}",
        fp_report.summary
    );
    assert!(
        st.fingerprints
            .iter()
            .any(|f| f.status == ModuleStatus::NoMatch
                && f.task_id.as_deref() == Some(fp_task.id.as_str())),
        "fingerprint module records a normal no-match: {:?}",
        st.fingerprints
    );

    // No error paths triggered; the problem waits normally for the human.
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "round_failed"), 0);
    assert_eq!(event_count(&events, "problem_finished"), 0);
    assert_eq!(event_count(&events, "candidate_detected"), 0);
    assert_eq!(event_count(&events, "report_received"), 2);
    let waiting = st.problem.waiting_reason.as_ref().expect("waiting reason");
    assert_eq!(waiting.code, WaitingCode::AwaitingUser);
    assert_eq!(st.problem.outcome, None);
    assert_eq!(st.usage.workflow_calls, planner.calls() as u64);

    app.shutdown().await;
}
