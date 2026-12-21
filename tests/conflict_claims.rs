//! Regression tests for contradictory report claim extraction.
//!
//! HTTP response headers (`content-length`, `content-type`, ...) and multiple
//! responses in one shell report must never be mistaken for conflicting
//! structured conclusions, while real `key=value` answer conflicts still reach
//! the pending conflict view with both sides' evidence.

mod common;

use baton::types::*;
use common::*;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_header_differences_do_not_create_report_conflicts() {
    let planner = ScriptedPlanner::new();
    let http_script = |length: u32, extra: &str| {
        format!(
            "printf 'HTTP/1.1 200 OK\\r\\nContent-Length: {length}\\r\\nContent-Type: text/plain\\r\\nX-Trace: {extra}\\r\\n\\r\\nok-body\\nHTTP/1.1 404 Not Found\\r\\nContent-Length: {other}\\r\\nConnection: close\\r\\n\\r\\n'",
            other = length + 7
        )
    };
    planner.push_plan(plan_with_tasks(vec![
        shell_spec("HTTP 探测 A", &http_script(10, "one")),
        shell_spec("HTTP 探测 B", &http_script(283, "two")),
    ]));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(CreateReq::new("对照两次 HTTP 响应头与正文").title("HTTP 头不误报冲突"))
        .await;
    let pid = created.problem_id.clone();

    let st = app
        .wait_state(
            &pid,
            "两个 HTTP 探测任务完成",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    assert!(
        st.conflicts.is_empty(),
        "HTTP content-length/header differences must not be treated as contradictory conclusions: {:?}",
        st.conflicts
    );
    assert_eq!(st.reports.len(), 2);
    for report in &st.reports {
        assert!(report
            .known
            .iter()
            .any(|entry| entry.contains("Content-Length:")));
    }

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn structured_answer_conflict_still_reported_as_pending() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        shell_spec(
            "答案甲",
            "printf 'HTTP/1.1 200 OK\\ncontent-length: 10\\n\\nanswer=left\\n'",
        ),
        shell_spec(
            "答案乙",
            "printf 'HTTP/1.1 200 OK\\ncontent-length: 283\\n\\nanswer=right\\n'",
        ),
    ]));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(CreateReq::new("两份报告给出不同的 answer 结论").title("结构化结论冲突"))
        .await;
    let pid = created.problem_id.clone();

    let st = app
        .wait_state(
            &pid,
            "出现 pending answer 冲突",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.conflicts.len() == 1
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    let conflict = &st.conflicts[0];
    assert_eq!(conflict.key, "answer");
    assert_eq!(conflict.status, "pending");
    assert!(conflict.message.contains("人工确认"));
    assert_eq!(conflict.sides.len(), 2, "both sides: {:?}", conflict.sides);
    let values: Vec<&str> = conflict.sides.iter().map(|s| s.value.as_str()).collect();
    assert!(values.contains(&"left"), "values: {values:?}");
    assert!(values.contains(&"right"), "values: {values:?}");
    assert!(conflict.sides.iter().all(|s| !s.evidence.is_empty()));

    app.shutdown().await;
}
