//! M2-2 / EC-04: duplicate reports, duplicate finalize, duplicate create
//! requests and request-id conflicts.

mod common;

use baton::store::AttemptFinalization;
use baton::types::*;
use common::*;
use std::collections::HashSet;
use std::time::Duration;

/// M2-2: finalizing the same attempt again is a pure replay: no new report,
/// no new event, no extra dispatch, no processed-count changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_2_duplicate_finalize_is_idempotent() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![text_spec(
        "统计行数",
        "lines",
        "sample.txt",
        vec![req("sample.txt")],
    )]));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("统计样例文本行数")
                .title("M2-2 重复上报")
                .text("sample.txt", "a\nb\na\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    let st = app
        .wait_state(
            &pid,
            "任务完成、报告被处理并进入等待",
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
    let task = st.tasks[0].clone();
    let report = st.reports[0].clone();
    let attempt_id = task.attempts[0].id.clone();
    let calls_before = planner.calls();
    let events_before = app.all_events(&pid).await;
    let results_before = st.conclusions.len();

    assert_eq!(report.status, ReportStatus::Completed);
    assert!(report.known.iter().any(|k| k.contains("line_count=3")));
    assert_eq!(task.attempt_count, 1);

    // Duplicate report with deliberately different content and status: it must
    // be ignored entirely because one report per attempt already exists.
    let fin = AttemptFinalization {
        problem_id: pid.clone(),
        task_id: task.id.clone(),
        attempt_id: attempt_id.clone(),
        status: ReportStatus::Failed,
        summary: "重复上报不应覆盖原报告".into(),
        known: vec!["dup_known=1".into()],
        unknown: vec!["dup_unknown=1".into()],
        blockers: Vec::new(),
        candidates: Vec::new(),
        error: Some("duplicate finalize".into()),
        snapshot: None,
        report_id: Some("rep_duplicate_should_be_ignored".into()),
        usage: Some(ModelUsage {
            cost_usd: 123.0,
            calls: 9,
            ..ModelUsage::default()
        }),
        external_calls: 7,
    };
    let result = app
        .state
        .store
        .finalize_attempt(fin)
        .await
        .expect("duplicate finalize must be a replay, not an error");
    assert!(
        result.replayed,
        "duplicate finalize must report replayed=true"
    );
    assert_eq!(result.report_id, report.id);
    assert_eq!(result.attempt_id, attempt_id);
    assert_eq!(result.task_id, task.id);
    assert_eq!(result.late, report.late);
    assert_eq!(result.snapshot_id, report.snapshot_id);
    assert_eq!(result.task_status, TaskStatus::Completed);
    assert_eq!(result.problem_status, ProblemStatus::WaitingUser);

    // State, events, usage and dispatch are unchanged.
    let after = app.get_state(&pid).await;
    assert_eq!(after.reports.len(), 1, "no second report may be stored");
    let stored = report_by_attempt(&after, &attempt_id).expect("original report");
    assert_eq!(stored.id, report.id);
    assert_eq!(stored.status, ReportStatus::Completed);
    assert_eq!(stored.summary, report.summary);
    assert_eq!(stored.known, report.known);
    assert_eq!(stored.error, None);
    assert_eq!(stored.processed_round, report.processed_round);
    assert_eq!(stored.snapshot_id, report.snapshot_id);
    assert_eq!(after.tasks.len(), 1);
    assert_eq!(after.tasks[0].attempt_count, 1);
    assert_eq!(after.tasks[0].attempts.len(), 1);
    assert_eq!(after.tasks[0].status, TaskStatus::Completed);
    assert_eq!(after.snapshots.len(), 1);
    assert_eq!(after.usage.workflow_calls, st.usage.workflow_calls);
    assert_eq!(after.usage.cost_spent_usd, st.usage.cost_spent_usd);
    assert_eq!(after.conclusions.len(), results_before);

    let events_after = app.all_events(&pid).await;
    assert_eq!(
        events_after.events.len(),
        events_before.events.len(),
        "duplicate finalize must not append events"
    );
    assert_eq!(event_count(&events_after, "report_received"), 1);
    assert_eq!(event_count(&events_after, "task_finished"), 1);
    assert_eq!(event_count(&events_after, "snapshot_created"), 1);
    assert_eq!(event_count(&events_after, "task_started"), 1);
    assert_eq!(
        event_count(&events_after, "task_created"),
        1,
        "duplicate report must not dispatch tasks"
    );

    // Nothing else happens afterwards either.
    quiet_ms(500).await;
    let settled = app.get_state(&pid).await;
    assert_eq!(planner.calls(), calls_before, "no extra planner call");
    assert_eq!(settled.reports.len(), 1);
    assert_eq!(settled.tasks.len(), 1);
    assert_eq!(settled.tasks[0].attempts.len(), 1);
    assert_eq!(settled.problem.status, ProblemStatus::WaitingUser);
    let events_settled = app.all_events(&pid).await;
    assert_eq!(events_settled.events.len(), events_after.events.len());

    app.shutdown().await;
}

/// M2-2 / EC-04: identical create requests are idempotent; the same request id
/// with different content (target or attachment) is a 409 conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_2_duplicate_create_is_idempotent_and_conflicting_request_id_is_409() {
    let app = TestApp::new().await;

    let req = CreateReq::new("幂等创建：统计文本")
        .title("M2-2 幂等创建")
        .request_id("req-idem-1")
        .text("sample.txt", "alpha\nbeta\nalpha\n");

    let first = app.create(req.clone()).await;
    assert!(!first.replayed, "first create must not be marked replayed");
    let pid = first.problem_id.clone();
    assert_eq!(first.state.materials.len(), 1);
    assert_eq!(first.state.tasks.len(), 0);

    // Replay the exact same request (same request id + same content).
    let second = app.create(req.clone()).await;
    assert!(second.replayed, "second identical create must be replayed");
    assert_eq!(second.problem_id, pid);
    assert_eq!(
        second.state.materials.len(),
        1,
        "materials must not duplicate"
    );

    let listed = app.list_problems().await;
    assert_eq!(listed.problems.len(), 1, "only one problem may exist");
    assert_eq!(listed.problems[0].id, pid);

    // Same request id with a different target -> 409, no new problem.
    let mut conflict_target = req.clone();
    conflict_target.target = "完全不同的目标".to_string();
    let (status, body) = app.create_raw(conflict_target).await;
    assert_eq!(status, 409, "different target with same request id: {body}");
    assert_eq!(err_code(&body), "request_id_conflict");

    // Same request id with different attachment content -> 409.
    let mut conflict_file = req.clone();
    conflict_file.files = vec![("sample.txt".into(), b"different bytes\n".to_vec())];
    let (status, body) = app.create_raw(conflict_file).await;
    assert_eq!(status, 409, "different file with same request id: {body}");
    assert_eq!(err_code(&body), "request_id_conflict");

    // The existing problem is untouched.
    let after = app.get_state(&pid).await;
    assert_eq!(after.problem.target, "幂等创建：统计文本");
    assert_eq!(after.materials.len(), 1);
    assert_eq!(
        after.materials[0].sha256,
        sha256_hex(b"alpha\nbeta\nalpha\n")
    );
    assert_eq!(app.list_problems().await.problems.len(), 1);

    // Two concurrent identical creates still yield a single problem.
    let concurrent = CreateReq::new("并发幂等创建")
        .request_id("req-idem-concurrent")
        .text("sample.txt", "hello\n");
    let (a, b) = tokio::join!(
        app.create_raw(concurrent.clone()),
        app.create_raw(concurrent.clone())
    );
    let (sa, va) = a;
    let (sb, vb) = b;
    assert!(
        matches!((sa, sb), (201, 200) | (200, 201)),
        "one concurrent create should create and the other replay: {sa}/{sb}: {va} / {vb}"
    );
    let ra: CreateProblemResponse = serde_json::from_value(va).expect("parse a");
    let rb: CreateProblemResponse = serde_json::from_value(vb).expect("parse b");
    assert_eq!(
        ra.problem_id, rb.problem_id,
        "both must resolve to one problem"
    );
    assert_ne!(
        ra.replayed, rb.replayed,
        "exactly one concurrent create must be marked replayed"
    );
    let listed = app.list_problems().await;
    assert_eq!(listed.problems.len(), 2, "two distinct problems total");
    let ids: HashSet<&str> = listed.problems.iter().map(|p| p.id.as_str()).collect();
    assert!(ids.contains(pid.as_str()));
    assert!(ids.contains(ra.problem_id.as_str()));

    app.shutdown().await;
}
