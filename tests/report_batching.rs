//! Report batching: sibling reports finishing close together should reach the
//! planner in one decision round, while the wait stays bounded and never blocks
//! messages, retries, pauses or budget/control state changes.

mod common;

use baton::types::*;
use common::*;
use serde_json::json;
use std::time::Duration;

fn gated_tasks(gate: &Gate) -> PlanOutput {
    plan_with_tasks(vec![
        gate.gated_spec("批量任务甲", "batch-a", "printf 'batch-a-output\\n'"),
        gate.gated_spec("批量任务乙", "batch-b", "printf 'batch-b-output\\n'"),
    ])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sibling_reports_are_batched_into_one_round() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();
    planner.push_plan(gated_tasks(&gate));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 3_000;
    })
    .await;
    let created = app
        .create(CreateReq::new("报告合批：三个并发探测中的两个"))
        .await;
    let pid = created.problem_id.clone();

    gate.wait_ready("batch-a", Duration::from_secs(20)).await;
    gate.wait_ready("batch-b", Duration::from_secs(20)).await;
    let running = app
        .wait_state(
            &pid,
            "两个任务都在运行",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 2
                    && st
                        .tasks
                        .iter()
                        .all(|t| t.status == TaskStatus::Running && t.attempts.len() == 1)
            },
        )
        .await;
    assert_eq!(running.problem.status, ProblemStatus::Running);

    // First sibling finishes while the second is still running.
    gate.release("batch-a");
    let one = app
        .wait_state(
            &pid,
            "第一份报告已到达且兄弟任务仍在运行",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
                    && task_by_title(st, "批量任务甲").status == TaskStatus::Completed
                    && task_by_title(st, "批量任务乙").status == TaskStatus::Running
            },
        )
        .await;
    let first_report_id = one.reports[0].id.clone();

    // Negative assertion window well inside the 3s batch wait: no second
    // planner call yet (coordinator ticks every 500ms).
    quiet_ms(900).await;
    assert_eq!(
        planner.calls(),
        1,
        "round 2 must wait briefly for the sibling report"
    );
    assert_eq!(one.runs.len(), 1, "no run row created while batching");

    // Release the sibling: both reports should enter the same next context.
    gate.release("batch-b");
    let settled = app
        .wait_state(
            &pid,
            "两份报告合批处理完成",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    assert_eq!(planner.calls(), 2, "exactly one batched second round");
    assert_eq!(settled.runs.len(), 2);
    let contexts = planner.contexts();
    assert_eq!(contexts.len(), 2);
    assert_eq!(contexts[1].planning_reason, "new_reports");
    assert_eq!(
        contexts[1].new_reports.len(),
        2,
        "both sibling reports must be in the same DecisionContext: {:?}",
        contexts[1]
            .new_reports
            .iter()
            .map(|r| r.id.clone())
            .collect::<Vec<_>>()
    );
    let mut ids: Vec<&str> = contexts[1]
        .new_reports
        .iter()
        .map(|r| r.id.as_str())
        .collect();
    ids.sort();
    let mut expected: Vec<&str> = settled.reports.iter().map(|r| r.id.as_str()).collect();
    expected.sort();
    assert_eq!(ids, expected);
    assert!(ids.contains(&first_report_id.as_str()));
    assert_eq!(
        contexts[1].new_reports[0].processed_round, None,
        "context carries the pending reports as captured"
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn zero_batch_wait_disables_batching() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();
    planner.push_plan(gated_tasks(&gate));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = app
        .create(CreateReq::new("report_batch_wait_ms=0 关闭合批"))
        .await;
    let pid = created.problem_id.clone();
    gate.wait_ready("batch-a", Duration::from_secs(20)).await;
    gate.wait_ready("batch-b", Duration::from_secs(20)).await;
    let _ = app
        .wait_state(
            &pid,
            "两个任务运行中",
            Duration::from_secs(20),
            |st| st.tasks.len() == 2 && st.tasks.iter().all(|t| t.status == TaskStatus::Running),
        )
        .await;

    gate.release("batch-a");
    wait_until_ok(
        "关闭合批后立即启动下一轮",
        Duration::from_secs(2),
        || async { planner.calls() >= 2 },
    )
    .await;
    let contexts = planner.contexts();
    assert_eq!(contexts[1].new_reports.len(), 1);
    gate.release("batch-b");
    let _ = app
        .wait_state(
            &pid,
            "两份报告分别处理完成",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    assert_eq!(
        planner.calls(),
        3,
        "each report triggers its own round when batching is disabled"
    );
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_batch_wait_ms_hot_update_takes_effect() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();
    planner.push_plan(gated_tasks(&gate));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 5_000;
    })
    .await;
    let created = app.create(CreateReq::new("报告合批等待可热更新")).await;
    let pid = created.problem_id.clone();
    gate.wait_ready("batch-a", Duration::from_secs(20)).await;
    gate.wait_ready("batch-b", Duration::from_secs(20)).await;
    let _ = app
        .wait_state(
            &pid,
            "两个任务运行中",
            Duration::from_secs(20),
            |st| st.tasks.len() == 2 && st.tasks.iter().all(|t| t.status == TaskStatus::Running),
        )
        .await;

    gate.release("batch-a");
    let _ = app
        .wait_state(
            &pid,
            "第一份报告到达且兄弟任务仍运行",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
                    && task_by_title(st, "批量任务乙").status == TaskStatus::Running
            },
        )
        .await;
    quiet_ms(300).await;
    assert_eq!(
        planner.calls(),
        1,
        "configured 5s batch wait must hold the next round"
    );

    let response = app
        .client
        .put(format!("{}/api/config", app.base))
        .json(&json!({"limits": {"report_batch_wait_ms": 0}}))
        .send()
        .await
        .expect("PUT /api/config");
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    assert_eq!(status, 200, "PUT config failed: {body}");
    let body_value: serde_json::Value =
        serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
    assert_eq!(body_value["config"]["limits"]["report_batch_wait_ms"], 0);
    assert_eq!(
        body_value["restart_required"], false,
        "report_batch_wait_ms is hot-applied"
    );

    wait_until_ok(
        "热更新 report_batch_wait_ms=0 后立即启动下一轮",
        Duration::from_secs(2),
        || async { planner.calls() >= 2 },
    )
    .await;
    let contexts = planner.contexts();
    assert_eq!(contexts.len(), 2);
    assert_eq!(contexts[1].new_reports.len(), 1);

    gate.release("batch-b");
    let _ = app
        .wait_state(
            &pid,
            "两份报告处理完成",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    assert_eq!(
        planner.calls(),
        3,
        "batching disabled by hot update processes each report separately"
    );
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_batch_wait_times_out_bounded_without_starvation() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();
    planner.push_plan(gated_tasks(&gate));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 250;
    })
    .await;
    let created = app
        .create(CreateReq::new("报告合批超时后仍启动第二轮"))
        .await;
    let pid = created.problem_id.clone();
    gate.wait_ready("batch-a", Duration::from_secs(20)).await;
    gate.wait_ready("batch-b", Duration::from_secs(20)).await;
    let _ = app
        .wait_state(
            &pid,
            "两个任务运行中",
            Duration::from_secs(20),
            |st| st.tasks.len() == 2 && st.tasks.iter().all(|t| t.status == TaskStatus::Running),
        )
        .await;

    gate.release("batch-a");
    wait_until_ok(
        "合批等待超时后启动第二轮",
        Duration::from_secs(5),
        || async { planner.calls() >= 2 },
    )
    .await;
    assert_eq!(planner.calls(), 2);
    let state = app.get_state(&pid).await;
    assert_eq!(
        task_by_title(&state, "批量任务乙").status,
        TaskStatus::Running,
        "sibling is still gated when the batch wait times out"
    );
    let contexts = planner.contexts();
    assert_eq!(contexts[1].new_reports.len(), 1);
    assert_eq!(
        contexts[1].new_reports[0].id, state.reports[0].id,
        "timed-out round processes the arrived report"
    );

    gate.release("batch-b");
    let settled = app
        .wait_state(
            &pid,
            "兄弟报告随后单独处理",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    let contexts = planner.contexts();
    assert_eq!(contexts.len(), 3, "timed-out first report + second report");
    assert_eq!(contexts[2].planning_reason, "new_reports");
    assert_eq!(contexts[2].new_reports.len(), 1);
    assert_eq!(
        contexts[2].new_reports[0].attempt_id,
        settled.reports[1].attempt_id
    );
    assert!(settled.reports[0].processed_round.is_some());

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn message_or_retry_bypasses_report_batch_wait() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();
    planner.push_plan(gated_tasks(&gate));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 5_000;
    })
    .await;
    let created = app
        .create(CreateReq::new("消息/重试不被报告合批阻塞"))
        .await;
    let pid = created.problem_id.clone();
    gate.wait_ready("batch-a", Duration::from_secs(20)).await;
    gate.wait_ready("batch-b", Duration::from_secs(20)).await;
    let _ = app
        .wait_state(
            &pid,
            "两个任务运行中",
            Duration::from_secs(20),
            |st| st.tasks.len() == 2 && st.tasks.iter().all(|t| t.status == TaskStatus::Running),
        )
        .await;

    gate.release("batch-a");
    let one = app
        .wait_state(
            &pid,
            "第一份报告到达并进入合批等待",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 1
                    && task_by_title(st, "批量任务甲").status == TaskStatus::Completed
                    && task_by_title(st, "批量任务乙").status == TaskStatus::Running
            },
        )
        .await;
    quiet_ms(700).await;
    assert_eq!(
        planner.calls(),
        1,
        "batch wait is active before the message"
    );

    // Explicit retry message must start a round immediately, before the 5s wait.
    let retry_text = "请立即基于当前报告重试";
    let _ = app.message(&pid, retry_text, false, true).await;
    wait_until_ok(
        "retry 消息立即绕过合批等待",
        Duration::from_secs(2),
        || async { planner.calls() >= 2 },
    )
    .await;
    let contexts = planner.contexts();
    assert_eq!(contexts.len(), 2);
    assert_eq!(contexts[1].planning_reason, "retry");
    assert!(contexts[1].retry_granted);
    assert!(contexts[1]
        .new_messages
        .iter()
        .any(|m| m.content == retry_text && m.grant_retry));
    assert_eq!(contexts[1].new_reports.len(), 1);
    assert_eq!(contexts[1].new_reports[0].id, one.reports[0].id);
    assert_eq!(
        task_by_title(&app.get_state(&pid).await, "批量任务乙").status,
        TaskStatus::Running,
        "round started while the sibling is still running"
    );

    gate.release("batch-b");
    let _ = app
        .wait_state(
            &pid,
            "重试后兄弟报告也完成并处理",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_clears_batch_wait_and_never_starts_a_round() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();
    planner.push_plan(gated_tasks(&gate));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 5_000;
    })
    .await;
    let created = app.create(CreateReq::new("暂停清理报告合批等待")).await;
    let pid = created.problem_id.clone();
    gate.wait_ready("batch-a", Duration::from_secs(20)).await;
    gate.wait_ready("batch-b", Duration::from_secs(20)).await;
    let _ = app
        .wait_state(
            &pid,
            "两个任务运行中",
            Duration::from_secs(20),
            |st| st.tasks.len() == 2 && st.tasks.iter().all(|t| t.status == TaskStatus::Running),
        )
        .await;

    gate.release("batch-a");
    let _ = app
        .wait_state(
            &pid,
            "第一份报告到达并进入合批等待",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 1
                    && task_by_title(st, "批量任务甲").status == TaskStatus::Completed
            },
        )
        .await;
    quiet_ms(700).await;
    assert_eq!(planner.calls(), 1);

    let paused = app.pause(&pid).await;
    assert_eq!(paused.problem.status, ProblemStatus::Paused);
    // Release the sibling while paused: its report is stored, but no round
    // may start and the batch timer must be gone.
    gate.release("batch-b");
    let paused_with_reports = app
        .wait_state(
            &pid,
            "暂停期间兄弟报告也完成",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::Paused
                    && st.reports.len() == 2
                    && task_by_title(st, "批量任务乙").status == TaskStatus::Completed
            },
        )
        .await;
    assert!(paused_with_reports
        .reports
        .iter()
        .all(|r| r.processed_round.is_none()));
    quiet_ms(700).await;
    assert_eq!(
        planner.calls(),
        1,
        "paused problem must not start a decision round"
    );

    // Resuming with no running tasks starts immediately (no stale batch wait).
    let _ = app.resume(&pid).await;
    wait_until_ok(
        "恢复后立即启动决策轮",
        Duration::from_secs(2),
        || async { planner.calls() >= 2 },
    )
    .await;
    let settled = app
        .wait_state(
            &pid,
            "恢复后两份报告一起处理",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    let contexts = planner.contexts();
    assert_eq!(contexts.len(), 2);
    assert_eq!(
        contexts[1].new_reports.len(),
        2,
        "resumed round sees both pending reports: {:?}",
        settled.reports
    );

    app.shutdown().await;
}
