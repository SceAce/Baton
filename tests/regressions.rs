//! Regression tests for decision-round races audited in the backend:
//! * `force_redo` arriving while a retry round is in flight must survive that
//!   round's commit and grant retry to the next round.
//! * New material arriving after a round captured its context must trigger a
//!   subsequent round instead of being marked as already decided.

mod common;

use baton::types::*;
use common::*;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn force_redo_during_inflight_retry_round_is_not_lost() {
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
            CreateReq::new("强制重做竞态")
                .title("force_redo 竞态")
                .text("sample.txt", "alpha\nbeta\nalpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    let _ = app
        .wait_state(
            &pid,
            "首轮任务完成并处理",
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
    assert_eq!(planner.calls(), 2, "initial round + report round");

    // Round 2 is a retry round (grant_retry=true) and will be held in flight.
    planner.push_gated_plan(empty_plan());
    app.message(&pid, "请基于报告继续", false, true).await;
    planner.wait_entered(1).await;
    assert_eq!(planner.calls(), 3);
    {
        let contexts = planner.contexts();
        assert!(
            contexts[2].retry_granted,
            "grant_retry message must produce retry_granted in round 2"
        );
        assert_eq!(contexts[2].planning_reason, "retry");
    }

    // A force_redo message arrives while the retry round is still running.
    let during = app.message(&pid, "强制重做全部分析", true, false).await;
    assert!(during.problem.status == ProblemStatus::Running);

    // Release the old retry round. Its commit must not swallow the pending
    // force_redo retry grant.
    planner.release_one();
    let settled = app
        .wait_state(
            &pid,
            "force_redo 触发下一轮",
            Duration::from_secs(20),
            |st| {
                st.usage.workflow_calls >= 4
                    && st.messages.iter().all(|m| m.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    assert!(settled
        .messages
        .iter()
        .any(|m| m.force_redo && m.processed_round.is_some()));
    let contexts = planner.contexts();
    assert!(contexts.len() >= 3, "expected a follow-up round");
    let next = &contexts[3];
    assert!(
        next.retry_granted,
        "next round must still carry retry_granted for an in-flight force_redo: {:?}",
        next.new_messages
    );
    assert_eq!(next.planning_reason, "retry");
    assert!(
        next.new_messages
            .iter()
            .any(|m| m.force_redo && m.content.contains("强制重做")),
        "next round must include the force_redo message: {:?}",
        next.new_messages
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn material_uploaded_after_context_snapshot_is_not_marked_decided() {
    let planner = ScriptedPlanner::new();
    // First round captures a context with only one material, then blocks.
    planner.push_gated_plan(empty_plan());
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("上下文快照与新输入窗口")
                .title("新输入竞态")
                .text("sample.txt", "alpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    planner.wait_entered(1).await;
    {
        let contexts = planner.contexts();
        assert_eq!(contexts.len(), 1);
        assert_eq!(contexts[0].materials.len(), 1);
    }

    // Upload a new material after the round snapshot/context was built but
    // before the round committed.
    let uploaded = app
        .upload(
            &pid,
            UploadReq::new()
                .text("extra.txt", "beta\n")
                .request_id("regression-upload-race"),
        )
        .await;
    assert_eq!(uploaded.materials.len(), 2);
    assert_eq!(uploaded.usage.workflow_calls, 1);

    // Let the old round commit its empty plan.
    planner.release_one();
    let settled = app
        .wait_state(
            &pid,
            "新材料在下一轮被处理",
            Duration::from_secs(20),
            |st| {
                st.materials.len() == 2
                    && st.usage.workflow_calls >= 2
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    assert_eq!(settled.materials.len(), 2);
    let contexts = planner.contexts();
    assert!(
        contexts.len() >= 2,
        "upload after snapshot must trigger a new round, calls={}",
        contexts.len()
    );
    assert_eq!(
        contexts[1].planning_reason, "initial_or_resume",
        "new material revision must not be swallowed by the old round"
    );
    assert_eq!(
        contexts[1].materials.len(),
        2,
        "next round context must include both material versions"
    );
    assert!(contexts[1]
        .materials
        .iter()
        .any(|m| m.filename == "extra.txt"));

    app.shutdown().await;
}
