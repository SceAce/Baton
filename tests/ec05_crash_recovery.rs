//! EC-05: snapshot write failure, crash before/after a decision-round commit,
//! and startup recovery of an interrupted attempt with snapshot restore.
//!
//! The crash simulations use `TestApp::crash()` (abort the server and all
//! background workers without draining) and reuse the same data directory via
//! `TestApp::start_in`. Control is always via scripted planner gates, a paused
//! commit (`Faults::pause_after_round_commit`) or shell ready/release files —
//! never fixed sleeps for positive assertions.

mod common;

use baton::types::*;
use common::*;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

fn snapshot_dir_names(data_dir: &std::path::Path, problem_id: &str) -> Vec<String> {
    let dir = data_dir.join("problems").join(problem_id).join("snapshots");
    match std::fs::read_dir(&dir) {
        Ok(entries) => {
            let mut names: Vec<String> = entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
        Err(_) => Vec::new(),
    }
}

fn assert_clean_snapshot_dirs(data_dir: &std::path::Path, problem_id: &str, expected: &[&str]) {
    let names = snapshot_dir_names(data_dir, problem_id);
    let mut expected: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert_eq!(
        names, expected,
        "snapshot directory contents must exactly match published snapshots (no .tmp/orphans)"
    );
    assert!(
        names.iter().all(|n| !n.contains(".tmp")),
        "failed/cancelled snapshot writes must not leave temp dirs: {names:?}"
    );
}

fn attempt<'a>(task: &'a TaskView, attempt_id: &str) -> &'a AttemptView {
    task.attempts
        .iter()
        .find(|a| a.id == attempt_id)
        .unwrap_or_else(|| panic!("attempt {attempt_id} missing from task {}", task.title))
}

fn snapshot_file_sha(detail: &SnapshotDetailResponse, path: &str) -> Option<String> {
    detail
        .files
        .iter()
        .find(|f| f.path == path)
        .map(|f| f.sha256.clone())
}

// ---------------------------------------------------------------------------
// 1. Injected snapshot write failure
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec05_snapshot_write_failure_marks_report_failed_without_publishing_snapshot() {
    let planner = ScriptedPlanner::new();
    // Round 1: the attempt whose snapshot write will fail.
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "快照失败任务",
        "printf 'snapshot-fail-output\\n' > evidence.txt; printf 'snapshot-fail-output\\n'",
        vec![req("sample.txt")],
    )]));
    // Round 2 (gated): inspects the failed report before follow-up work starts,
    // then creates a second task to prove the fault was a one-shot injection.
    planner.push_gated_plan(plan_with_tasks(vec![shell_spec_req(
        "故障后任务",
        "printf 'after-fault-output\\n' > after.txt; printf 'after-fault-output\\n'",
        vec![req("sample.txt")],
    )]));
    planner.push_plan(plan_tasks_conclusion(
        Vec::new(),
        "后续任务完成",
        &["故障后事实"],
    ));
    planner.push_plan(plan_tasks_conclusion(Vec::new(), "重试成功", &["重试事实"]));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.faults.fail_next_snapshot_writes(1);
    })
    .await;
    let created = app
        .create(
            CreateReq::new("快照写入失败一次")
                .title("EC-05 快照写入失败")
                .text("sample.txt", "base\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    // T1 executes fully, its snapshot write fails, and the report becomes an
    // explicit failure. Round 2 is gated so we can inspect this exact state.
    planner.wait_entered(1).await;
    let failed_state = app
        .wait_state(
            &pid,
            "快照失败报告待处理",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Failed
                    && st.reports.len() == 1
                    && st.reports[0].status == ReportStatus::Failed
                    && st.reports[0].processed_round.is_none()
                    && st.runs.len() == 2
                    && st.runs[1].status == "running"
            },
        )
        .await;
    let task_failed = task_by_title(&failed_state, "快照失败任务").clone();
    let attempt1 = task_failed.attempts[0].clone();
    let report1 = failed_state.reports[0].clone();
    let task_id1 = task_failed.id.clone();
    assert_eq!(task_failed.attempt_count, 1);
    assert_eq!(attempt1.status, AttemptStatus::Failed);
    assert_eq!(
        attempt1.snapshot_id, None,
        "failed snapshot must not be linked to the attempt"
    );
    assert_eq!(attempt1.report_id.as_deref(), Some(report1.id.as_str()));
    assert_eq!(report1.attempt_id, attempt1.id);
    assert!(!report1.late);
    assert_eq!(report1.snapshot_id, None, "no snapshot may be published");
    let error = report1.error.clone().unwrap_or_default();
    assert!(
        error.starts_with("快照写入失败: "),
        "report error must explicitly start with the snapshot failure: {error}"
    );
    assert!(
        error.contains("注入故障"),
        "report error should carry the injected cause: {error}"
    );
    assert!(
        report1.summary.contains("快照写入失败"),
        "summary must state the snapshot failure: {}",
        report1.summary
    );
    assert!(
        report1
            .known
            .iter()
            .any(|k| k.contains("snapshot-fail-output")),
        "task results must be preserved despite the snapshot failure: {:?}",
        report1.known
    );
    // The compute result is still on disk and in the attempt log.
    let ws1 = app.data_dir().join(&attempt1.workspace_path);
    assert_eq!(
        read_to_string(&ws1.join("evidence.txt")),
        "snapshot-fail-output\n",
        "workspace must be kept even though no snapshot was published"
    );
    let log_path = app.data_dir().join(&attempt1.log_path);
    let log_text = read_to_string(&log_path);
    assert!(log_text.contains("快照写入失败"));
    assert!(log_text.contains("snapshot-fail-output"));
    assert!(log_text.contains("报告状态改为 failed"));

    // Nothing recoverable was published: no snapshot row, no directory (not
    // even a temp/partial one), no snapshot_created event.
    assert_eq!(failed_state.snapshots.len(), 0);
    assert_clean_snapshot_dirs(app.data_dir(), &pid, &[]);
    let events_failed = app.all_events(&pid).await;
    assert_eq!(event_count(&events_failed, "snapshot_created"), 0);
    assert_eq!(event_count(&events_failed, "task_finished"), 1);
    assert_eq!(event_count(&events_failed, "report_received"), 1);
    assert_eq!(event_count(&events_failed, "task_created"), 1);
    assert_eq!(event_count(&events_failed, "round_started"), 2);
    assert_eq!(event_count(&events_failed, "round_committed"), 1);
    assert_eq!(planner.calls(), 2, "round 1 + gated round 2");
    assert_eq!(failed_state.usage.workflow_calls, 2);

    // Release round 2: it processes the failed report and creates the next
    // task, which must succeed (the failure injection was consumed once).
    planner.release_one();
    let after_followup = app
        .wait_state(
            &pid,
            "后续任务正常完成",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 2
                    && st
                        .tasks
                        .iter()
                        .any(|t| t.title == "快照失败任务" && t.status == TaskStatus::Failed)
                    && st
                        .tasks
                        .iter()
                        .any(|t| t.title == "故障后任务" && t.status == TaskStatus::Completed)
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.conclusions.iter().any(|c| c.content == "后续任务完成")
            },
        )
        .await;
    let task_ok = task_by_title(&after_followup, "故障后任务").clone();
    let attempt_ok = task_ok.attempts[0].clone();
    let report_ok = report_by_attempt(&after_followup, &attempt_ok.id)
        .expect("follow-up report")
        .clone();
    assert_eq!(task_ok.status, TaskStatus::Completed);
    assert_eq!(task_ok.attempt_count, 1);
    assert_eq!(attempt_ok.status, AttemptStatus::Completed);
    let snapshot_ok = attempt_ok
        .snapshot_id
        .clone()
        .expect("the follow-up task must publish a snapshot");
    assert_eq!(report_ok.status, ReportStatus::Completed);
    assert!(!report_ok.late);
    assert_eq!(report_ok.snapshot_id.as_deref(), Some(snapshot_ok.as_str()));
    assert_eq!(report_ok.processed_round, Some(3));
    assert!(report_ok
        .known
        .iter()
        .any(|k| k.contains("after-fault-output")));
    assert_eq!(after_followup.snapshots.len(), 1);
    assert_eq!(after_followup.snapshots[0].id, snapshot_ok);
    assert_eq!(after_followup.snapshots[0].task_id, task_ok.id);
    assert!(after_followup.snapshots[0].recoverable);
    assert_clean_snapshot_dirs(app.data_dir(), &pid, &[snapshot_ok.as_str()]);
    let detail_ok = app.snapshot_detail(&pid, &snapshot_ok).await;
    assert_eq!(
        snapshot_file_sha(&detail_ok, "after.txt").as_deref(),
        Some(sha256_hex(b"after-fault-output\n").as_str())
    );
    // The earlier failed report is still failed/processed once and untouched.
    let report_failed_final = report_by_attempt(&after_followup, &attempt1.id)
        .expect("failed report retained")
        .clone();
    assert_eq!(report_failed_final.id, report1.id);
    assert_eq!(report_failed_final.status, ReportStatus::Failed);
    assert_eq!(report_failed_final.snapshot_id, None);
    assert_eq!(
        report_failed_final.processed_round,
        Some(2),
        "the failed report was processed once by round 2"
    );
    assert!(report_failed_final
        .known
        .iter()
        .any(|k| k.contains("snapshot-fail-output")));
    let events_followup = app.all_events(&pid).await;
    assert_eq!(event_count(&events_followup, "snapshot_created"), 1);
    assert_eq!(event_count(&events_followup, "task_finished"), 2);
    assert_eq!(event_count(&events_followup, "report_received"), 2);
    assert_eq!(event_count(&events_followup, "task_created"), 2);
    assert_eq!(event_count(&events_followup, "task_retried"), 0);
    assert_eq!(event_count(&events_followup, "round_started"), 3);
    assert_eq!(event_count(&events_followup, "round_committed"), 3);
    assert_eq!(planner.calls(), 3);

    // Retrying the failed task must work: later attempts are not poisoned by
    // the earlier one-shot snapshot failure.
    let retried = app.retry_task(&pid, &task_id1).await;
    let task_retried_now = task_by_title(&retried, "快照失败任务").clone();
    assert_eq!(task_retried_now.id, task_id1, "retry keeps task_id");
    assert_eq!(task_retried_now.attempt_count, 2);
    let attempt2 = task_retried_now.attempts[1].clone();
    assert_eq!(attempt2.attempt_no, 2);
    assert_ne!(attempt2.id, attempt1.id);

    let final_state = app
        .wait_state(
            &pid,
            "快照失败任务重试成功",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 2
                    && st.tasks.iter().any(|t| {
                        t.title == "快照失败任务"
                            && t.status == TaskStatus::Completed
                            && t.attempt_count == 2
                    })
                    && st.reports.len() == 3
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.conclusions.iter().any(|c| c.content == "重试成功")
            },
        )
        .await;
    let task_retried = task_by_title(&final_state, "快照失败任务").clone();
    assert_eq!(task_retried.id, task_id1);
    assert_eq!(task_retried.status, TaskStatus::Completed);
    assert_eq!(task_retried.attempt_count, 2);
    assert_eq!(task_retried.attempts.len(), 2);
    let attempt2_final = attempt(&task_retried, &attempt2.id);
    assert_eq!(attempt2_final.status, AttemptStatus::Completed);
    assert_eq!(attempt2_final.attempt_no, 2);
    assert!(attempt2_final.is_current);
    let snapshot_retry = attempt2_final
        .snapshot_id
        .clone()
        .expect("retry must publish a recoverable snapshot");
    assert_ne!(snapshot_retry, snapshot_ok);
    let report_retry = report_by_attempt(&final_state, &attempt2.id)
        .expect("retry report")
        .clone();
    assert_eq!(report_retry.status, ReportStatus::Completed);
    assert!(!report_retry.late);
    assert_eq!(
        report_retry.snapshot_id.as_deref(),
        Some(snapshot_retry.as_str())
    );
    assert_eq!(report_retry.processed_round, Some(4));
    assert!(report_retry
        .known
        .iter()
        .any(|k| k.contains("snapshot-fail-output")));
    let report_retry_snapshot = report_retry.snapshot_id.clone().unwrap();
    assert_eq!(report_retry_snapshot, snapshot_retry);

    // Old failed report/attempt and follow-up task remain traceable.
    let report_failed_retry = report_by_attempt(&final_state, &attempt1.id)
        .expect("failed report stays traceable after retry")
        .clone();
    assert_eq!(report_failed_retry.id, report1.id);
    assert_eq!(report_failed_retry.status, ReportStatus::Failed);
    assert_eq!(report_failed_retry.snapshot_id, None);
    assert_eq!(report_failed_retry.processed_round, Some(2));
    let task_ok_final = task_by_title(&final_state, "故障后任务");
    assert_eq!(task_ok_final.id, task_ok.id);
    assert_eq!(task_ok_final.status, TaskStatus::Completed);
    assert_eq!(task_ok_final.attempt_count, 1);
    assert_eq!(
        task_ok_final.latest_report.as_ref().map(|r| r.id.as_str()),
        Some(report_ok.id.as_str())
    );

    // Both published snapshots are clean and recoverable; nothing partial is
    // left behind for the failed attempt.
    assert_eq!(final_state.snapshots.len(), 2);
    assert!(final_state.snapshots.iter().all(|s| s.recoverable));
    let mut snapshot_ids: Vec<&str> = final_state
        .snapshots
        .iter()
        .map(|s| s.id.as_str())
        .collect();
    snapshot_ids.sort();
    let mut expected_ids = vec![snapshot_ok.as_str(), snapshot_retry.as_str()];
    expected_ids.sort();
    assert_eq!(snapshot_ids, expected_ids);
    assert_clean_snapshot_dirs(
        app.data_dir(),
        &pid,
        &[snapshot_ok.as_str(), snapshot_retry.as_str()],
    );
    let detail_retry = app.snapshot_detail(&pid, &snapshot_retry).await;
    assert_eq!(
        snapshot_file_sha(&detail_retry, "evidence.txt").as_deref(),
        Some(sha256_hex(b"snapshot-fail-output\n").as_str())
    );
    assert_eq!(
        snapshot_file_sha(&detail_retry, "sample.txt").as_deref(),
        Some(sha256_hex(b"base\n").as_str())
    );
    // The follow-up snapshot is untouched by the retry.
    let detail_ok_again = app.snapshot_detail(&pid, &snapshot_ok).await;
    assert_eq!(detail_ok_again.files.len(), detail_ok.files.len());

    let events_final = app.all_events(&pid).await;
    assert_eq!(event_count(&events_final, "task_created"), 2);
    assert_eq!(event_count(&events_final, "task_retried"), 1);
    assert_eq!(event_count(&events_final, "task_started"), 3);
    assert_eq!(event_count(&events_final, "task_finished"), 3);
    assert_eq!(event_count(&events_final, "report_received"), 3);
    assert_eq!(event_count(&events_final, "snapshot_created"), 2);
    assert_eq!(event_count(&events_final, "round_started"), 4);
    assert_eq!(event_count(&events_final, "round_committed"), 4);
    assert_eq!(event_count(&events_final, "task_suppressed"), 0);
    assert_eq!(event_count(&events_final, "round_stale"), 0);
    assert_eq!(planner.calls(), 4);
    assert_eq!(final_state.usage.workflow_calls, 4);

    quiet_ms(500).await;
    assert_eq!(
        planner.calls(),
        4,
        "no extra planner round after convergence"
    );
    assert_eq!(app.get_state(&pid).await.reports.len(), 3);

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// 2. Crash before the pending report's decision round commits
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec05_crash_before_round_commit_keeps_report_pending_and_reprocesses_once() {
    let t1 = shell_spec_req(
        "已提交任务",
        "printf 'precommit-output\\n' > precommit.txt; printf 'precommit-output\\n'",
        vec![req("sample.txt")],
    );
    let uncommitted = shell_spec_req(
        "未提交的崩溃任务",
        "printf 'should-not-run\\n' > should_not_exist_precommit.txt; printf 'should-not-run\\n'",
        vec![req("sample.txt")],
    );

    let planner1 = ScriptedPlanner::new();
    planner1.push_plan(plan_with_tasks(vec![t1.clone()]));
    // Round 2 would create a second task, but we crash while the planner is
    // still gated, before this round can commit.
    planner1.push_gated_plan(plan_with_tasks(vec![uncommitted]));

    let app = TestApp::with_scripted(planner1.clone(), |_| {}).await;
    let create_request = CreateReq::new("提交前崩溃，报告不丢")
        .title("EC-05 提交前崩溃")
        .request_id("ec05-precommit-create-1")
        .text("sample.txt", "base\n");
    let created = app.create(create_request.clone()).await;
    let pid = created.problem_id.clone();

    // Task 1 completed and its report is pending; round 2 is in flight (gated)
    // and therefore has not committed anything.
    planner1.wait_entered(1).await;
    let before_crash = app
        .wait_state(
            &pid,
            "报告待处理且旧轮次未提交",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
                    && st.runs.len() == 2
                    && st.runs[0].status == "committed"
                    && st.runs[1].status == "running"
            },
        )
        .await;
    let task1 = task_by_title(&before_crash, "已提交任务").clone();
    let attempt1 = task1.attempts[0].clone();
    let report1 = before_crash.reports[0].clone();
    let snapshot1 = attempt1
        .snapshot_id
        .clone()
        .expect("S1 from the completed task");
    let run1_id = before_crash.runs[0].id.clone();
    let run2_id = before_crash.runs[1].id.clone();
    assert_eq!(report1.attempt_id, attempt1.id);
    assert_eq!(report1.status, ReportStatus::Completed);
    assert!(!report1.late);
    assert!(report1.known.iter().any(|k| k.contains("precommit-output")));
    assert_eq!(before_crash.snapshots.len(), 1);
    assert_eq!(before_crash.snapshots[0].id, snapshot1);
    assert_eq!(planner1.calls(), 2, "initial round + uncommitted round 2");
    assert_eq!(before_crash.usage.workflow_calls, 2);
    assert_eq!(
        before_crash.tasks.len(),
        1,
        "round 2's task must not exist before commit"
    );
    let events_before = app.all_events(&pid).await;
    assert_eq!(event_count(&events_before, "round_started"), 2);
    assert_eq!(event_count(&events_before, "round_committed"), 1);
    assert_eq!(event_count(&events_before, "task_created"), 1);
    assert_eq!(event_count(&events_before, "task_started"), 1);
    assert_eq!(event_count(&events_before, "task_finished"), 1);
    assert_eq!(event_count(&events_before, "report_received"), 1);
    assert_eq!(event_count(&events_before, "snapshot_created"), 1);

    let data_dir = app.data_dir().to_path_buf();

    // Pause while round 2 is in flight. A paused problem is never picked up by
    // the coordinator for a new round, so even if the crashed app's coordinator
    // is slow to observe its abort (see the AppState::shutdown race reported
    // with this test), it cannot start a stray round for this problem. The
    // pending report must survive the crash and wait until the user resumes.
    let paused = app.pause(&pid).await;
    assert_eq!(paused.problem.status, ProblemStatus::Paused);
    assert_eq!(paused.reports.len(), 1);
    assert_eq!(paused.reports[0].processed_round, None);
    assert_eq!(paused.runs.len(), 2);
    assert_eq!(
        paused.runs[1].status, "running",
        "pause must not discard the in-flight round"
    );
    assert_eq!(planner1.calls(), 2);

    // Crash while the planner is still gated (no commit happened).
    app.crash().await;

    // Restart on the same data directory. While paused, boot recovery marks the
    // uncommitted round interrupted and keeps the pending report; no recovery
    // round may start until the user resumes.
    let planner2 = ScriptedPlanner::new();
    planner2.push_gated_plan(plan_tasks_conclusion(
        vec![t1.clone()],
        "崩溃恢复后处理报告",
        &["恢复事实"],
    ));
    let app2 = TestApp::start_in(&data_dir, |_| {}, planner2.clone()).await;
    let recovered_paused = app2
        .wait_state(
            &pid,
            "重启后暂停、旧轮次中断且报告仍待处理",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::Paused
                    && st.runs.len() == 2
                    && st.runs[0].status == "committed"
                    && st.runs[1].status == "interrupted"
                    && st.tasks.len() == 1
                    && st.tasks[0].id == task1.id
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.tasks[0].attempt_count == 1
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
            },
        )
        .await;
    assert_eq!(
        planner2.calls(),
        0,
        "a paused problem must not start a recovery round before resume"
    );
    assert_eq!(
        planner1.calls(),
        2,
        "旧进程在 crash() 返回后不应再调用 planner（旧 coordinator/round 在 shutdown 后仍提交，疑似 AppState::shutdown 竞态）"
    );
    let report_pending = report_by_attempt(&recovered_paused, &attempt1.id)
        .expect("pending report must survive the crash")
        .clone();
    assert_eq!(
        report_pending.id, report1.id,
        "the pending report is the same report"
    );
    assert_eq!(report_pending.status, ReportStatus::Completed);
    assert!(!report_pending.late);
    assert!(report_pending
        .known
        .iter()
        .any(|k| k.contains("precommit-output")));
    assert_eq!(recovered_paused.runs[0].id, run1_id);
    assert_eq!(recovered_paused.runs[1].id, run2_id);
    assert_eq!(recovered_paused.runs[1].round_no, 2);
    assert_eq!(recovered_paused.runs[1].status, "interrupted");
    assert_eq!(
        recovered_paused.runs[1].error_code.as_deref(),
        Some("interrupted")
    );
    assert!(
        recovered_paused
            .tasks
            .iter()
            .all(|t| t.title != "未提交的崩溃任务"),
        "tasks from the uncommitted round must not exist after the crash"
    );
    assert_eq!(
        recovered_paused.tasks.len(),
        1,
        "only the committed task exists"
    );
    assert!(
        recovered_paused.state.claims.is_empty(),
        "uncommitted plan facts must not exist"
    );
    assert!(
        recovered_paused.conclusions.is_empty(),
        "uncommitted plan conclusion must not exist"
    );
    assert_eq!(
        recovered_paused.tasks[0]
            .latest_report
            .as_ref()
            .map(|r| r.id.as_str()),
        Some(report1.id.as_str())
    );
    assert_eq!(recovered_paused.snapshots.len(), 1);
    assert_eq!(recovered_paused.snapshots[0].id, snapshot1);
    let events_paused = app2.all_events(&pid).await;
    assert_eq!(event_count(&events_paused, "round_started"), 2);
    assert_eq!(event_count(&events_paused, "round_committed"), 1);
    assert_eq!(event_count(&events_paused, "run_interrupted"), 1);
    assert_eq!(event_count(&events_paused, "task_created"), 1);
    assert_eq!(event_count(&events_paused, "task_suppressed"), 0);

    // Give any surviving old-app task a moment to surface: the paused state must
    // stay stable, the report stays pending and no old planner call may appear.
    quiet_ms(400).await;
    let still_paused = app2.get_state(&pid).await;
    assert_eq!(still_paused.problem.status, ProblemStatus::Paused);
    assert_eq!(still_paused.runs.len(), 2);
    assert_eq!(still_paused.reports.len(), 1);
    assert_eq!(still_paused.reports[0].processed_round, None);
    assert_eq!(planner1.calls(), 2, "crashed app's planner must stay idle");
    assert_eq!(
        planner2.calls(),
        0,
        "paused problem must not call the planner"
    );

    // User resumes: the retained report now triggers exactly one recovery round.
    let resumed = app2.resume(&pid).await;
    assert_eq!(resumed.problem.status, ProblemStatus::Running);
    assert_eq!(resumed.reports.len(), 1);
    assert_eq!(resumed.reports[0].processed_round, None);
    // A crashed process must never call its planner again. If the old app's
    // coordinator survived `crash()`, it could still call planner1 and commit a
    // stray round; pause blocked that for 400ms. Check again after resume, and
    // fail fast with a diagnosis instead of timing out on a round that never
    // starts.
    wait_until(
        "恢复轮次进入门控或旧进程幽灵调用",
        Duration::from_secs(20),
        || async { planner2.entered_count() >= 1 || planner1.calls() > 2 },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        planner1.calls(),
        2,
        "旧进程在 crash() 返回后不应再调用 planner（旧 coordinator/round 在 shutdown 后仍提交，疑似 AppState::shutdown 竞态）"
    );
    planner2.wait_entered(1).await;
    let recovered = app2
        .wait_state(
            &pid,
            "恢复轮次已启动且报告待处理",
            Duration::from_secs(20),
            |st| {
                st.runs.len() == 3
                    && st.runs[0].status == "committed"
                    && st.runs[1].status == "interrupted"
                    && st.runs[2].status == "running"
                    && st.tasks.len() == 1
                    && st.tasks[0].id == task1.id
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.tasks[0].attempt_count == 1
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
            },
        )
        .await;
    let report_recovered = report_by_attempt(&recovered, &attempt1.id)
        .expect("pending report must survive the crash")
        .clone();
    assert_eq!(
        report_recovered.id, report1.id,
        "the pending report is the same report"
    );
    assert_eq!(report_recovered.status, ReportStatus::Completed);
    assert!(!report_recovered.late);
    assert!(report_recovered
        .known
        .iter()
        .any(|k| k.contains("precommit-output")));
    assert_eq!(recovered.runs[0].id, run1_id);
    assert_eq!(recovered.runs[1].id, run2_id);
    assert_eq!(recovered.runs[1].round_no, 2);
    assert_eq!(recovered.runs[1].status, "interrupted");
    assert_eq!(recovered.runs[1].error_code.as_deref(), Some("interrupted"));
    assert_eq!(recovered.runs[2].round_no, 3);
    assert_eq!(recovered.runs[2].status, "running");
    assert!(
        recovered
            .tasks
            .iter()
            .all(|t| t.title != "未提交的崩溃任务"),
        "tasks from the uncommitted round must not exist after the crash"
    );
    assert_eq!(recovered.tasks.len(), 1, "only the committed task exists");
    assert!(
        recovered.state.claims.is_empty(),
        "uncommitted plan facts must not exist"
    );
    assert!(
        recovered.conclusions.is_empty(),
        "uncommitted plan conclusion must not exist"
    );
    assert_eq!(
        recovered.tasks[0]
            .latest_report
            .as_ref()
            .map(|r| r.id.as_str()),
        Some(report1.id.as_str())
    );
    assert_eq!(recovered.snapshots.len(), 1);
    assert_eq!(recovered.snapshots[0].id, snapshot1);

    // The recovery context sees exactly the pending report, once.
    let ctx = planner2.contexts()[0].clone();
    assert_eq!(ctx.problem_id, pid);
    assert_eq!(ctx.planning_reason, "new_reports");
    assert_eq!(ctx.new_reports.len(), 1);
    assert_eq!(ctx.new_reports[0].id, report1.id);
    assert_eq!(ctx.new_reports[0].status, ReportStatus::Completed);
    assert_eq!(ctx.new_reports[0].task_id, task1.id);
    assert_eq!(ctx.new_reports[0].attempt_id, attempt1.id);
    assert!(!ctx.new_reports[0].late);
    assert!(ctx.new_messages.is_empty());
    assert_eq!(ctx.tasks.len(), 1);
    assert_eq!(ctx.tasks[0].id, task1.id);
    assert_eq!(ctx.tasks[0].status, TaskStatus::Completed);

    assert_eq!(planner1.calls(), 2, "aborted round 2 is not resumed");
    assert_eq!(
        planner2.calls(),
        1,
        "only the pending report triggers one recovery round"
    );
    assert_eq!(
        recovered.usage.workflow_calls, 3,
        "round 1, interrupted round 2, recovered round 3"
    );
    let events_recovered = app2.all_events(&pid).await;
    assert_eq!(event_count(&events_recovered, "round_started"), 3);
    assert_eq!(event_count(&events_recovered, "round_committed"), 1);
    assert_eq!(event_count(&events_recovered, "run_interrupted"), 1);
    let run_interrupted = events_of_kind(&events_recovered, "run_interrupted");
    assert_eq!(
        run_interrupted[0]
            .payload
            .get("run_id")
            .and_then(Value::as_str),
        Some(run2_id.as_str())
    );
    assert_eq!(event_count(&events_recovered, "round_discarded"), 0);
    assert_eq!(event_count(&events_recovered, "task_created"), 1);
    assert_eq!(event_count(&events_recovered, "task_started"), 1);
    assert_eq!(event_count(&events_recovered, "task_finished"), 1);
    assert_eq!(event_count(&events_recovered, "task_interrupted"), 0);
    assert_eq!(event_count(&events_recovered, "report_received"), 1);
    assert_eq!(event_count(&events_recovered, "snapshot_created"), 1);

    // Release the recovery round: it processes R1 exactly once and suppresses
    // the repeated proposal of the same task.
    planner2.release_one();
    let final_state = app2
        .wait_state(
            &pid,
            "恢复轮次处理报告并去重",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.reports.len() == 1
                    && st.reports[0].processed_round == Some(3)
                    && st.tasks.len() == 1
                    && st
                        .conclusions
                        .iter()
                        .any(|c| c.content == "崩溃恢复后处理报告")
            },
        )
        .await;
    let report_final = report_by_attempt(&final_state, &attempt1.id)
        .expect("report retained")
        .clone();
    assert_eq!(report_final.id, report1.id);
    assert_eq!(report_final.status, ReportStatus::Completed);
    assert!(!report_final.late);
    assert_eq!(
        report_final.processed_round,
        Some(3),
        "processed once after recovery"
    );
    assert_eq!(
        report_final.snapshot_id.as_deref(),
        Some(snapshot1.as_str())
    );
    assert_eq!(final_state.reports.len(), 1, "no duplicate report");
    let task_final = task_by_title(&final_state, "已提交任务").clone();
    assert_eq!(task_final.id, task1.id);
    assert_eq!(task_final.status, TaskStatus::Completed);
    assert_eq!(task_final.attempt_count, 1, "no duplicate attempt");
    assert_eq!(task_final.attempts.len(), 1);
    assert_eq!(task_final.attempts[0].id, attempt1.id);
    assert_eq!(
        task_final.latest_report.as_ref().map(|r| r.id.as_str()),
        Some(report1.id.as_str())
    );
    assert_eq!(
        task_final.suppressed_count, 1,
        "the re-proposed task must be suppressed, not re-dispatched"
    );
    assert!(
        task_final.last_suppressed_at.is_some(),
        "suppression must be recorded"
    );
    assert_eq!(
        final_state.conclusions.last().map(|c| c.content.as_str()),
        Some("崩溃恢复后处理报告")
    );
    assert!(final_state.state.claims.iter().any(|f| f == "恢复事实"));
    assert_eq!(final_state.usage.workflow_calls, 3);
    assert_eq!(planner1.calls(), 2);
    assert_eq!(planner2.calls(), 1, "no second recovery round");
    let events_final = app2.all_events(&pid).await;
    assert_eq!(event_count(&events_final, "round_started"), 3);
    assert_eq!(event_count(&events_final, "round_committed"), 2);
    assert_eq!(event_count(&events_final, "round_discarded"), 0);
    assert_eq!(event_count(&events_final, "run_interrupted"), 1);
    assert_eq!(
        event_count(&events_final, "task_created"),
        1,
        "uncommitted task never created"
    );
    assert_eq!(event_count(&events_final, "task_suppressed"), 1);
    assert_eq!(event_count(&events_final, "task_retried"), 0);
    assert_eq!(event_count(&events_final, "task_started"), 1);
    assert_eq!(event_count(&events_final, "task_finished"), 1);
    assert_eq!(event_count(&events_final, "task_interrupted"), 0);
    assert_eq!(event_count(&events_final, "report_received"), 1);
    assert_eq!(event_count(&events_final, "snapshot_created"), 1);
    assert_eq!(final_state.snapshots.len(), 1);
    assert_eq!(final_state.snapshots[0].id, snapshot1);
    let detail_after = app2.snapshot_detail(&pid, &snapshot1).await;
    assert_eq!(detail_after.snapshot.id, snapshot1);
    assert_eq!(
        snapshot_file_sha(&detail_after, "precommit.txt").as_deref(),
        Some(sha256_hex(b"precommit-output\n").as_str())
    );
    assert_clean_snapshot_dirs(app2.data_dir(), &pid, &[snapshot1.as_str()]);

    // Replaying the create request after the crash finds the same single problem.
    let replay_create = app2.create(create_request.clone()).await;
    assert!(replay_create.replayed);
    assert_eq!(replay_create.problem_id, pid);
    assert_eq!(replay_create.state.tasks.len(), 1);
    assert_eq!(replay_create.state.tasks[0].id, task1.id);
    assert_eq!(app2.list_problems().await.problems.len(), 1);
    assert_eq!(planner2.calls(), 1);
    assert_eq!(
        app2.all_events(&pid).await.events.len(),
        events_final.events.len()
    );

    quiet_ms(600).await;
    assert_eq!(
        planner2.calls(),
        1,
        "nothing pending after the recovery round"
    );
    assert_eq!(app2.get_state(&pid).await.reports.len(), 1);
    assert_eq!(app2.get_state(&pid).await.tasks.len(), 1);

    app2.shutdown().await;
}

// ---------------------------------------------------------------------------
// 3. Crash after the decision round committed (and task was created)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec05_crash_after_round_commit_keeps_committed_task_without_duplicate_round() {
    let t1 = shell_spec_req(
        "提交后崩溃任务",
        "printf 'postcommit-output\\n' > postcommit.txt; printf 'postcommit-output\\n'",
        vec![req("sample.txt")],
    );

    let entered = Arc::new(Notify::new());
    let faults = faults_with_commit_pause(entered.clone(), Arc::new(Notify::new()));
    let planner1 = ScriptedPlanner::new();
    planner1.push_plan(plan_with_tasks(vec![t1.clone()]));

    let app = TestApp::with_scripted(planner1.clone(), move |cfg| {
        cfg.faults = faults;
    })
    .await;
    let create_request = CreateReq::new("提交后崩溃恢复")
        .title("EC-05 提交后崩溃")
        .request_id("ec05-postcommit-create-1")
        .text("sample.txt", "base\n");
    let created = app.create(create_request.clone()).await;
    let pid = created.problem_id.clone();
    let data_dir = app.data_dir().to_path_buf();

    // The round commits (task created, round_committed recorded), then pauses
    // before the round worker returns. The task still runs and reports; round 2
    // cannot start while round 1 is paused, so the report stays pending.
    expect_notified(&entered, "round 1 提交后暂停", Duration::from_secs(15)).await;
    let committed = app
        .wait_state(
            &pid,
            "round 已提交、任务完成、报告待处理",
            Duration::from_secs(20),
            |st| {
                st.runs.len() == 1
                    && st.runs[0].status == "committed"
                    && st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
                    && st.problem.status == ProblemStatus::Running
            },
        )
        .await;
    let task1 = task_by_title(&committed, "提交后崩溃任务").clone();
    let attempt1 = task1.attempts[0].clone();
    let report1 = committed.reports[0].clone();
    let snapshot1 = attempt1
        .snapshot_id
        .clone()
        .expect("S1 from the committed task");
    let run1_id = committed.runs[0].id.clone();
    assert_eq!(task1.attempt_count, 1);
    assert_eq!(report1.status, ReportStatus::Completed);
    assert!(!report1.late);
    assert_eq!(report1.snapshot_id.as_deref(), Some(snapshot1.as_str()));
    assert!(report1
        .known
        .iter()
        .any(|k| k.contains("postcommit-output")));
    assert_eq!(
        planner1.calls(),
        1,
        "only the committed round called the planner"
    );
    assert_eq!(committed.usage.workflow_calls, 1);
    assert_eq!(committed.snapshots.len(), 1);
    assert_eq!(committed.snapshots[0].id, snapshot1);
    let detail1 = app.snapshot_detail(&pid, &snapshot1).await;
    assert_eq!(
        snapshot_file_sha(&detail1, "postcommit.txt").as_deref(),
        Some(sha256_hex(b"postcommit-output\n").as_str())
    );
    assert_clean_snapshot_dirs(app.data_dir(), &pid, &[snapshot1.as_str()]);
    let events_before_crash = app.all_events(&pid).await;
    assert_eq!(event_count(&events_before_crash, "round_started"), 1);
    assert_eq!(event_count(&events_before_crash, "round_committed"), 1);
    assert_eq!(event_count(&events_before_crash, "task_created"), 1);
    assert_eq!(event_count(&events_before_crash, "task_started"), 1);
    assert_eq!(event_count(&events_before_crash, "task_finished"), 1);
    assert_eq!(event_count(&events_before_crash, "report_received"), 1);
    assert_eq!(event_count(&events_before_crash, "snapshot_created"), 1);
    assert_eq!(event_count(&events_before_crash, "task_interrupted"), 0);
    assert_eq!(event_count(&events_before_crash, "run_interrupted"), 0);

    // Crash after the commit, before the paused round ever returns. The
    // release notification is never sent.
    app.crash().await;

    // Restart: the committed task must be found, the committed round must not
    // be called again, and the pending report must be processed exactly once.
    let planner2 = ScriptedPlanner::new();
    planner2.push_gated_plan(plan_tasks_conclusion(
        vec![t1.clone()],
        "提交后崩溃恢复完成",
        &["提交后恢复事实"],
    ));
    let app2 = TestApp::start_in(&data_dir, |_| {}, planner2.clone()).await;
    planner2.wait_entered(1).await;
    let recovered = app2
        .wait_state(
            &pid,
            "重启后找回已提交任务与待处理报告",
            Duration::from_secs(20),
            |st| {
                st.runs.len() == 2
                    && st.runs[0].status == "committed"
                    && st.runs[1].status == "running"
                    && st.tasks.len() == 1
                    && st.tasks[0].id == task1.id
                    && st.tasks[0].attempt_count == 1
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
            },
        )
        .await;
    let ctx = planner2.contexts()[0].clone();
    assert_eq!(ctx.problem_id, pid);
    assert_eq!(ctx.planning_reason, "new_reports");
    assert_eq!(ctx.new_reports.len(), 1);
    assert_eq!(ctx.new_reports[0].id, report1.id);
    assert_eq!(ctx.new_reports[0].attempt_id, attempt1.id);
    assert_eq!(ctx.new_reports[0].status, ReportStatus::Completed);
    assert!(!ctx.new_reports[0].late);
    assert_eq!(ctx.tasks.len(), 1);
    assert_eq!(ctx.tasks[0].id, task1.id);
    assert_eq!(ctx.tasks[0].status, TaskStatus::Completed);
    assert_eq!(recovered.runs[0].id, run1_id, "committed run id preserved");
    assert_eq!(recovered.runs[1].round_no, 2);
    assert_eq!(recovered.tasks.len(), 1);
    assert_eq!(recovered.tasks[0].id, task1.id);
    assert_eq!(recovered.tasks[0].attempt_count, 1);
    assert_eq!(recovered.tasks[0].attempts.len(), 1);
    assert_eq!(recovered.tasks[0].attempts[0].id, attempt1.id);
    assert_eq!(
        recovered.tasks[0].attempts[0].snapshot_id.as_deref(),
        Some(snapshot1.as_str())
    );
    assert_eq!(recovered.reports[0].id, report1.id);
    assert_eq!(recovered.snapshots.len(), 1);
    assert_eq!(recovered.snapshots[0].id, snapshot1);
    assert_eq!(
        planner1.calls(),
        1,
        "committed round 1 was never called again"
    );
    assert_eq!(
        planner2.calls(),
        1,
        "only the pending report round calls the model"
    );
    assert_eq!(recovered.usage.workflow_calls, 2);
    let events_recovered = app2.all_events(&pid).await;
    assert_eq!(event_count(&events_recovered, "round_started"), 2);
    assert_eq!(event_count(&events_recovered, "round_committed"), 1);
    assert_eq!(event_count(&events_recovered, "task_created"), 1);
    assert_eq!(event_count(&events_recovered, "task_started"), 1);
    assert_eq!(event_count(&events_recovered, "task_finished"), 1);
    assert_eq!(event_count(&events_recovered, "report_received"), 1);
    assert_eq!(event_count(&events_recovered, "snapshot_created"), 1);
    assert_eq!(event_count(&events_recovered, "task_interrupted"), 0);
    assert_eq!(event_count(&events_recovered, "run_interrupted"), 0);
    assert_eq!(event_count(&events_recovered, "round_discarded"), 0);

    // Release the recovery round: it processes the report and suppresses the
    // repeated task proposal instead of creating a duplicate.
    planner2.release_one();
    let final_state = app2
        .wait_state(
            &pid,
            "提交后崩溃恢复收敛",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 1
                    && st.tasks[0].attempt_count == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round == Some(2)
                    && st
                        .conclusions
                        .iter()
                        .any(|c| c.content == "提交后崩溃恢复完成")
            },
        )
        .await;
    let task_final = task_by_title(&final_state, "提交后崩溃任务").clone();
    assert_eq!(
        task_final.id, task1.id,
        "committed task id must be preserved"
    );
    assert_eq!(
        task_final.attempt_count, 1,
        "no duplicate attempt may be created"
    );
    assert_eq!(task_final.attempts.len(), 1);
    assert_eq!(task_final.attempts[0].id, attempt1.id);
    assert_eq!(task_final.attempts[0].status, AttemptStatus::Completed);
    assert_eq!(
        task_final.attempts[0].snapshot_id.as_deref(),
        Some(snapshot1.as_str()),
        "the committed snapshot id must be found again after restart"
    );
    assert_eq!(
        task_final.latest_report.as_ref().map(|r| r.id.as_str()),
        Some(report1.id.as_str())
    );
    let report_final = report_by_attempt(&final_state, &attempt1.id)
        .expect("report retained")
        .clone();
    assert_eq!(
        report_final.id, report1.id,
        "no duplicate report may be created"
    );
    assert_eq!(report_final.status, ReportStatus::Completed);
    assert!(!report_final.late);
    assert_eq!(
        report_final.processed_round,
        Some(2),
        "report processed once after recovery"
    );
    assert_eq!(
        report_final.snapshot_id.as_deref(),
        Some(snapshot1.as_str())
    );
    assert!(report_final
        .known
        .iter()
        .any(|k| k.contains("postcommit-output")));
    assert_eq!(
        final_state.conclusions.last().map(|c| c.content.as_str()),
        Some("提交后崩溃恢复完成")
    );
    assert!(final_state
        .state
        .claims
        .iter()
        .any(|f| f == "提交后恢复事实"));
    assert_eq!(final_state.runs.len(), 2);
    assert_eq!(final_state.runs[0].id, run1_id);
    assert_eq!(final_state.runs[0].status, "committed");
    assert_eq!(final_state.runs[1].status, "committed");
    assert_eq!(final_state.runs[1].round_no, 2);
    assert_eq!(final_state.snapshots.len(), 1);
    assert_eq!(final_state.snapshots[0].id, snapshot1);
    assert_eq!(final_state.usage.workflow_calls, 2);
    assert_eq!(planner1.calls(), 1, "the committed round is not replayed");
    assert_eq!(
        planner2.calls(),
        1,
        "only one recovery round for the pending report"
    );
    let events_final = app2.all_events(&pid).await;
    assert_eq!(event_count(&events_final, "round_started"), 2);
    assert_eq!(event_count(&events_final, "round_committed"), 2);
    assert_eq!(event_count(&events_final, "round_discarded"), 0);
    assert_eq!(
        event_count(&events_final, "task_created"),
        1,
        "no duplicate task"
    );
    assert_eq!(
        event_count(&events_final, "task_suppressed"),
        1,
        "repeated proposal suppressed"
    );
    assert_eq!(event_count(&events_final, "task_retried"), 0);
    assert_eq!(
        event_count(&events_final, "task_started"),
        1,
        "no duplicate attempt started"
    );
    assert_eq!(event_count(&events_final, "task_finished"), 1);
    assert_eq!(event_count(&events_final, "report_received"), 1);
    assert_eq!(event_count(&events_final, "snapshot_created"), 1);
    assert_eq!(event_count(&events_final, "task_interrupted"), 0);

    // The snapshot and its files survived the crash unchanged.
    let detail_after = app2.snapshot_detail(&pid, &snapshot1).await;
    assert_eq!(detail_after.snapshot.id, snapshot1);
    assert_eq!(detail_after.files.len(), detail1.files.len());
    assert_eq!(
        snapshot_file_sha(&detail_after, "postcommit.txt").as_deref(),
        Some(sha256_hex(b"postcommit-output\n").as_str())
    );
    assert_clean_snapshot_dirs(app2.data_dir(), &pid, &[snapshot1.as_str()]);

    // Replaying the original create request after restart finds the same
    // problem/task instead of creating another one.
    let events_before_replay = app2.all_events(&pid).await;
    let replay_create = app2.create(create_request.clone()).await;
    assert!(
        replay_create.replayed,
        "create retry after crash must be a replay"
    );
    assert_eq!(replay_create.problem_id, pid);
    assert_eq!(replay_create.state.tasks.len(), 1);
    assert_eq!(replay_create.state.tasks[0].id, task1.id);
    assert_eq!(replay_create.state.materials.len(), 1);
    assert_eq!(app2.list_problems().await.problems.len(), 1);
    assert_eq!(
        planner2.calls(),
        1,
        "create replay and recovery must not call the planner again"
    );
    assert_eq!(
        app2.all_events(&pid).await.events.len(),
        events_before_replay.events.len(),
        "create replay must not append events"
    );

    quiet_ms(600).await;
    assert_eq!(planner2.calls(), 1);
    assert_eq!(app2.get_state(&pid).await.tasks.len(), 1);
    assert_eq!(app2.get_state(&pid).await.reports.len(), 1);

    app2.shutdown().await;
}

// ---------------------------------------------------------------------------
// 4. Startup recovery of a running attempt, restore from the last valid
//    snapshot, and cross-problem snapshot rejection
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec05_startup_interrupts_running_attempt_then_restore_keeps_snapshot_and_reports() {
    let gate = Gate::new();
    let phase1 = gate.root().join("recover-phase1");
    let phase3 = gate.root().join("recover-phase3");
    let ready = gate.ready_path("slow");
    let release = gate.release_path("slow");
    // Phase 1 (attempt 1): quick v1. Phase 3 (attempt 3, restored): prove the
    // restored workspace holds v1, emit the new result and write v2. Otherwise
    // (attempt 2): block until the crash.
    let cmd = format!(
        "if [ -f {p1} ]; then printf 'v1\\n' > out.txt; printf 'first-run-output\\n'; \
         elif [ -f {p3} ]; then printf 'restored-saw:'; cat out.txt; printf 'restored-run-output\\n'; printf 'v2\\n' > out.txt; \
         else printf ready > {ready}; while [ ! -f {release} ]; do sleep 0.02; done; printf 'late-old-output\\n'; fi",
        p1 = shell_quote(&phase1.to_string_lossy()),
        p3 = shell_quote(&phase3.to_string_lossy()),
        ready = shell_quote(&ready.to_string_lossy()),
        release = shell_quote(&release.to_string_lossy()),
    );

    let planner1 = ScriptedPlanner::new();
    planner1.push_plan(plan_with_tasks(vec![shell_spec_req(
        "可恢复任务",
        &cmd,
        vec![req("sample.txt")],
    )]));
    planner1.push_plan(plan_tasks_conclusion(
        Vec::new(),
        "第一轮完成",
        &["第一轮事实"],
    ));

    let app = TestApp::with_scripted(planner1.clone(), |_| {}).await;
    let data_dir = app.data_dir().to_path_buf();
    std::fs::write(&phase1, b"phase1").unwrap();
    let created = app
        .create(
            CreateReq::new("启动恢复：保留最后有效快照并恢复")
                .title("EC-05 启动恢复")
                .text("sample.txt", "base\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    // Attempt 1 completes quickly; report R1 is processed and snapshot S1 is
    // the last valid snapshot.
    let first = app
        .wait_state(
            &pid,
            "第一轮完成并处理",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round == Some(2)
                    && st.conclusions.iter().any(|c| c.content == "第一轮完成")
            },
        )
        .await;
    let task_id = first.tasks[0].id.clone();
    let attempt1 = first.tasks[0].attempts[0].clone();
    let report1 = first.reports[0].clone();
    let snapshot1 = attempt1.snapshot_id.clone().expect("S1 from attempt 1");
    assert_eq!(report1.snapshot_id.as_deref(), Some(snapshot1.as_str()));
    assert!(report1.known.iter().any(|k| k.contains("first-run-output")));
    assert_eq!(planner1.calls(), 2);
    assert_eq!(first.snapshots.len(), 1);
    assert_eq!(first.snapshots[0].id, snapshot1);
    let detail1 = app.snapshot_detail(&pid, &snapshot1).await;
    assert_eq!(
        snapshot_file_sha(&detail1, "out.txt").as_deref(),
        Some(sha256_hex(b"v1\n").as_str())
    );
    assert_eq!(
        snapshot_file_sha(&detail1, "sample.txt").as_deref(),
        Some(sha256_hex(b"base\n").as_str())
    );

    // Retry: attempt 2 starts and blocks on the gate. This is the running
    // attempt that the crash will interrupt.
    std::fs::remove_file(&phase1).unwrap();
    let retried = app.retry_task(&pid, &task_id).await;
    let task_after_retry = task_by_title(&retried, "可恢复任务");
    assert_eq!(task_after_retry.id, task_id);
    assert_eq!(task_after_retry.attempt_count, 2);
    assert_eq!(task_after_retry.attempts.len(), 2);
    let attempt2 = task_after_retry.attempts[1].clone();
    assert_eq!(attempt2.attempt_no, 2);
    assert_ne!(attempt2.id, attempt1.id);
    gate.wait_ready("slow", Duration::from_secs(20)).await;
    let running = app
        .wait_state(
            &pid,
            "重试 attempt 2 运行中",
            Duration::from_secs(15),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].attempt_count == 2
                    && st.tasks[0].attempts.len() == 2
                    && st.tasks[0]
                        .attempts
                        .iter()
                        .any(|a| a.id == attempt2.id && a.status == AttemptStatus::Running)
                    && st.tasks[0].current_attempt_id.as_deref() == Some(attempt2.id.as_str())
                    && st.reports.len() == 1
            },
        )
        .await;
    assert_eq!(running.problem.status, ProblemStatus::Running);
    assert_eq!(planner1.calls(), 2, "no round while attempt 2 is running");
    assert_eq!(running.runs.len(), 2);
    assert!(running.runs.iter().all(|r| r.status == "committed"));
    assert_eq!(running.snapshots.len(), 1);
    assert_eq!(running.usage.workflow_calls, 2);

    // Crash while attempt 2 is running. Attempt 2 never reported.
    app.crash().await;
    // Let any surviving old shell process exit; it can no longer touch state.
    gate.release("slow");

    // Restart on the same data dir. The recovery round is gated so we can
    // inspect what the restarted app recovered.
    let planner2 = ScriptedPlanner::new();
    planner2.push_gated_plan(plan_tasks_conclusion(
        Vec::new(),
        "中断后处理",
        &["中断已处理"],
    ));
    planner2.push_plan(plan_tasks_conclusion(
        Vec::new(),
        "新运行完成",
        &["新运行事实"],
    ));
    let app2 = TestApp::start_in(&data_dir, |_| {}, planner2.clone()).await;
    planner2.wait_entered(1).await;
    let recovered = app2
        .wait_state(
            &pid,
            "重启标记中断并开始恢复轮次",
            Duration::from_secs(20),
            |st| {
                st.runs.len() == 3
                    && st.runs[0].status == "committed"
                    && st.runs[1].status == "committed"
                    && st.runs[2].status == "running"
                    && st.tasks.len() == 1
                    && st.tasks[0].attempt_count == 2
                    && st.reports.len() == 2
            },
        )
        .await;
    let task_recovered = task_by_title(&recovered, "可恢复任务").clone();
    assert_eq!(task_recovered.id, task_id);
    assert_eq!(task_recovered.status, TaskStatus::Interrupted);
    assert_eq!(task_recovered.attempt_count, 2);
    assert_eq!(task_recovered.attempts.len(), 2);
    let attempt1_mid = attempt(&task_recovered, &attempt1.id);
    assert_eq!(attempt1_mid.status, AttemptStatus::Completed);
    assert_eq!(
        attempt1_mid.snapshot_id.as_deref(),
        Some(snapshot1.as_str())
    );
    assert!(!attempt1_mid.is_current);
    let attempt2_mid = attempt(&task_recovered, &attempt2.id);
    assert_eq!(attempt2_mid.status, AttemptStatus::Interrupted);
    assert_eq!(attempt2_mid.snapshot_id, None);
    assert!(attempt2_mid.is_current);
    assert_eq!(
        task_recovered.current_attempt_id.as_deref(),
        Some(attempt2.id.as_str())
    );

    // The interrupted report is pending, non-late and explains the crash.
    let report2 = report_by_attempt(&recovered, &attempt2.id)
        .expect("interrupted report must be pending")
        .clone();
    assert_eq!(report2.status, ReportStatus::Interrupted);
    assert!(!report2.late);
    assert_eq!(report2.processed_round, None);
    assert_eq!(report2.snapshot_id, None);
    let explain = format!(
        "{} {}",
        report2.summary,
        report2.error.clone().unwrap_or_default()
    );
    assert!(
        explain.contains("中断"),
        "interrupted report must explain the crash: {explain}"
    );
    assert_eq!(
        task_recovered.latest_report.as_ref().map(|r| r.id.as_str()),
        Some(report2.id.as_str()),
        "the interrupted report is the current report until a new one arrives"
    );

    // R1 and S1 are preserved; only S1 exists (attempt 2 wrote no snapshot).
    let report1_mid = report_by_attempt(&recovered, &attempt1.id).expect("R1 retained");
    assert_eq!(report1_mid.id, report1.id);
    assert_eq!(report1_mid.status, ReportStatus::Completed);
    assert_eq!(report1_mid.processed_round, Some(2));
    assert_eq!(report1_mid.snapshot_id.as_deref(), Some(snapshot1.as_str()));
    assert_eq!(recovered.snapshots.len(), 1);
    assert_eq!(recovered.snapshots[0].id, snapshot1);
    assert!(recovered.snapshots[0].recoverable);
    assert_clean_snapshot_dirs(app2.data_dir(), &pid, &[snapshot1.as_str()]);
    let detail_still = app2.snapshot_detail(&pid, &snapshot1).await;
    assert_eq!(
        snapshot_file_sha(&detail_still, "out.txt").as_deref(),
        Some(sha256_hex(b"v1\n").as_str()),
        "the last valid snapshot must survive the crash"
    );

    // Planner context and events show a clean single recovery.
    let ctx = planner2.contexts()[0].clone();
    assert_eq!(ctx.problem_id, pid);
    assert_eq!(ctx.planning_reason, "new_reports");
    assert_eq!(ctx.new_reports.len(), 1);
    assert_eq!(ctx.new_reports[0].id, report2.id);
    assert_eq!(ctx.new_reports[0].status, ReportStatus::Interrupted);
    assert_eq!(ctx.new_reports[0].task_id, task_id);
    assert_eq!(ctx.new_reports[0].attempt_id, attempt2.id);
    assert!(!ctx.new_reports[0].late);
    assert!(ctx.new_messages.is_empty());
    assert_eq!(ctx.tasks.len(), 1);
    assert_eq!(ctx.tasks[0].id, task_id);
    assert_eq!(ctx.tasks[0].status, TaskStatus::Interrupted);
    assert_eq!(ctx.tasks[0].attempt_count, 2);
    assert_eq!(planner1.calls(), 2);
    assert_eq!(planner2.calls(), 1);
    assert_eq!(recovered.usage.workflow_calls, 3);
    let events_recovered = app2.all_events(&pid).await;
    assert_eq!(event_count(&events_recovered, "task_interrupted"), 1);
    let interrupted_events = events_of_kind(&events_recovered, "task_interrupted");
    assert_eq!(
        interrupted_events[0]
            .payload
            .get("attempt_id")
            .and_then(Value::as_str),
        Some(attempt2.id.as_str())
    );
    assert_eq!(event_count(&events_recovered, "task_created"), 1);
    assert_eq!(event_count(&events_recovered, "task_retried"), 1);
    assert_eq!(event_count(&events_recovered, "task_started"), 2);
    assert_eq!(event_count(&events_recovered, "task_finished"), 1);
    assert_eq!(event_count(&events_recovered, "report_received"), 1);
    assert_eq!(event_count(&events_recovered, "round_started"), 3);
    assert_eq!(event_count(&events_recovered, "round_committed"), 2);
    assert_eq!(event_count(&events_recovered, "run_interrupted"), 0);
    assert_eq!(event_count(&events_recovered, "snapshot_created"), 1);

    // Release the recovery round: the interrupted report is processed once.
    planner2.release_one();
    let after_interrupt = app2
        .wait_state(
            &pid,
            "中断报告处理后等待",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.conclusions.iter().any(|c| c.content == "中断后处理")
            },
        )
        .await;
    let report2_processed = report_by_attempt(&after_interrupt, &attempt2.id)
        .expect("interrupted report")
        .clone();
    assert_eq!(report2_processed.id, report2.id);
    assert_eq!(
        report2_processed.processed_round,
        Some(3),
        "interrupted report processed once"
    );
    assert_eq!(
        report_by_attempt(&after_interrupt, &attempt1.id).map(|r| r.processed_round),
        Some(Some(2)),
        "R1 stays processed once"
    );
    assert!(after_interrupt
        .state
        .claims
        .iter()
        .any(|f| f == "中断已处理"));
    assert_eq!(after_interrupt.tasks[0].status, TaskStatus::Interrupted);
    assert_eq!(after_interrupt.tasks[0].attempt_count, 2);
    assert_eq!(planner2.calls(), 1);
    assert_eq!(
        event_count(&app2.all_events(&pid).await, "round_committed"),
        3
    );

    // Stale expected_control_version on restore is rejected with no new attempt.
    let v_before_restore = after_interrupt.problem.control_version;
    let (status, body) = app2
        .restore_raw(&pid, &snapshot1, Some(v_before_restore - 1))
        .await;
    assert_eq!(status, 409, "stale restore expected version: {body}");
    assert_eq!(err_code(&body), "stale_control_version");
    let after_stale = app2.get_state(&pid).await;
    assert_eq!(after_stale.tasks.len(), 1);
    assert_eq!(after_stale.tasks[0].attempt_count, 2);
    assert_eq!(after_stale.tasks[0].attempts.len(), 2);
    assert_eq!(after_stale.snapshots.len(), 1);
    assert_eq!(after_stale.problem.control_version, v_before_restore);
    assert_eq!(planner2.calls(), 1);

    // User restores S1 (phase3 makes the restored attempt finish quickly).
    std::fs::write(&phase3, b"phase3").unwrap();
    let restored = app2.restore(&pid, &snapshot1).await;
    let restored_task = task_by_title(&restored, "可恢复任务").clone();
    assert_eq!(restored_task.id, task_id, "restore must keep task_id");
    assert_eq!(restored_task.attempt_count, 3);
    assert_eq!(restored_task.attempts.len(), 3);
    let attempt3 = restored_task.attempts[2].clone();
    assert_eq!(attempt3.attempt_no, 3);
    assert_ne!(attempt3.id, attempt2.id);
    assert_ne!(attempt3.id, attempt1.id);
    assert_eq!(
        attempt3.restored_from_snapshot_id.as_deref(),
        Some(snapshot1.as_str()),
        "new attempt must reference the restored snapshot"
    );
    assert_eq!(
        restored_task.current_attempt_id.as_deref(),
        Some(attempt3.id.as_str()),
        "the new attempt must become current"
    );
    // Old attempts and reports remain traceable in the restore response.
    assert_eq!(restored_task.attempts[0].id, attempt1.id);
    assert_eq!(restored_task.attempts[1].id, attempt2.id);
    assert_eq!(
        report_by_attempt(&restored, &attempt1.id).map(|r| r.id.clone()),
        Some(report1.id.clone())
    );
    assert_eq!(
        report_by_attempt(&restored, &attempt2.id).map(|r| r.id.clone()),
        Some(report2.id.clone())
    );
    assert!(
        restored.snapshots.iter().any(|s| s.id == snapshot1),
        "old snapshot must stay listed after restore"
    );

    // Attempt 3 runs from S1's workspace, reports R3, and R3 is processed once
    // by round 4.
    let final_state = app2
        .wait_state(
            &pid,
            "恢复运行完成并收敛",
            Duration::from_secs(30),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 1
                    && st.tasks[0].attempt_count == 3
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 3
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.conclusions.iter().any(|c| c.content == "新运行完成")
            },
        )
        .await;
    let task_final = task_by_title(&final_state, "可恢复任务").clone();
    assert_eq!(task_final.id, task_id);
    assert_eq!(task_final.status, TaskStatus::Completed);
    assert_eq!(task_final.attempt_count, 3);
    assert_eq!(task_final.attempts.len(), 3);
    let attempt1_final = attempt(&task_final, &attempt1.id);
    assert_eq!(attempt1_final.status, AttemptStatus::Completed);
    assert_eq!(
        attempt1_final.snapshot_id.as_deref(),
        Some(snapshot1.as_str())
    );
    assert!(!attempt1_final.is_current);
    let attempt2_final = attempt(&task_final, &attempt2.id);
    assert_eq!(attempt2_final.status, AttemptStatus::Interrupted);
    assert_eq!(attempt2_final.snapshot_id, None);
    assert!(!attempt2_final.is_current);
    let attempt3_final = attempt(&task_final, &attempt3.id);
    assert_eq!(attempt3_final.status, AttemptStatus::Completed);
    assert_eq!(attempt3_final.attempt_no, 3);
    assert!(attempt3_final.is_current);
    assert_eq!(
        attempt3_final.restored_from_snapshot_id.as_deref(),
        Some(snapshot1.as_str())
    );
    let snapshot3 = attempt3_final
        .snapshot_id
        .clone()
        .expect("S3 from the restored run");
    assert_ne!(snapshot3, snapshot1);
    assert_eq!(
        task_final.current_attempt_id.as_deref(),
        Some(attempt3.id.as_str())
    );

    // R1, R2 and R3 are all retained and each was processed exactly once.
    let report1_final = report_by_attempt(&final_state, &attempt1.id)
        .expect("R1 retained")
        .clone();
    assert_eq!(report1_final.id, report1.id);
    assert_eq!(report1_final.status, ReportStatus::Completed);
    assert_eq!(report1_final.processed_round, Some(2));
    assert_eq!(
        report1_final.snapshot_id.as_deref(),
        Some(snapshot1.as_str())
    );
    let report2_final = report_by_attempt(&final_state, &attempt2.id)
        .expect("R2 retained")
        .clone();
    assert_eq!(report2_final.id, report2.id);
    assert_eq!(report2_final.status, ReportStatus::Interrupted);
    assert!(!report2_final.late);
    assert_eq!(report2_final.processed_round, Some(3));
    assert_eq!(report2_final.snapshot_id, None);
    let report3 = report_by_attempt(&final_state, &attempt3.id)
        .expect("R3")
        .clone();
    assert_eq!(report3.status, ReportStatus::Completed);
    assert!(!report3.late);
    assert_eq!(report3.processed_round, Some(4));
    assert_eq!(report3.snapshot_id.as_deref(), Some(snapshot3.as_str()));
    assert!(
        report3.known.iter().any(|k| k.contains("restored-saw:v1")),
        "restored run must begin from S1's v1 out.txt: {:?}",
        report3.known
    );
    assert!(report3
        .known
        .iter()
        .any(|k| k.contains("restored-run-output")));
    assert_ne!(report3.id, report1.id);
    assert_ne!(report3.id, report2.id);
    assert_eq!(
        task_final.latest_report.as_ref().map(|r| r.id.as_str()),
        Some(report3.id.as_str()),
        "latest_report must point at the restored run's report"
    );
    assert_eq!(
        reports_for_task(&final_state, &task_id).len(),
        3,
        "all reports remain traceable"
    );

    // Facts/conclusions: new run result present, old records retained.
    assert_eq!(
        final_state.conclusions.last().map(|c| c.content.as_str()),
        Some("新运行完成")
    );
    for expected in ["第一轮完成", "中断后处理", "新运行完成"] {
        assert!(
            final_state
                .conclusions
                .iter()
                .any(|c| c.content == expected),
            "missing conclusion {expected:?}"
        );
    }
    for expected in ["第一轮事实", "中断已处理", "新运行事实"] {
        assert!(
            final_state.state.claims.iter().any(|f| f == expected),
            "missing fact {expected:?}: {:?}",
            final_state.state.claims
        );
    }

    // Snapshots: S1 untouched, S3 new; both recoverable and cleanly published.
    assert_eq!(final_state.snapshots.len(), 2);
    assert!(final_state.snapshots.iter().all(|s| s.recoverable));
    let mut snapshot_ids: Vec<&str> = final_state
        .snapshots
        .iter()
        .map(|s| s.id.as_str())
        .collect();
    snapshot_ids.sort();
    let mut expected_ids = vec![snapshot1.as_str(), snapshot3.as_str()];
    expected_ids.sort();
    assert_eq!(snapshot_ids, expected_ids);
    assert_clean_snapshot_dirs(
        app2.data_dir(),
        &pid,
        &[snapshot1.as_str(), snapshot3.as_str()],
    );
    let detail1_final = app2.snapshot_detail(&pid, &snapshot1).await;
    assert_eq!(detail1_final.snapshot.id, snapshot1);
    assert_eq!(
        snapshot_file_sha(&detail1_final, "out.txt").as_deref(),
        Some(sha256_hex(b"v1\n").as_str()),
        "old snapshot S1 must remain unchanged after restoring it"
    );
    let detail3 = app2.snapshot_detail(&pid, &snapshot3).await;
    assert_eq!(
        snapshot_file_sha(&detail3, "out.txt").as_deref(),
        Some(sha256_hex(b"v2\n").as_str())
    );
    assert_eq!(
        snapshot_file_sha(&detail3, "sample.txt").as_deref(),
        Some(sha256_hex(b"base\n").as_str())
    );

    // Planner calls: initial, R1, interrupted R2, R3 — exactly four rounds.
    assert_eq!(planner1.calls(), 2);
    assert_eq!(planner2.calls(), 2);
    assert_eq!(final_state.usage.workflow_calls, 4);
    assert_eq!(final_state.runs.len(), 4);
    assert!(final_state.runs.iter().all(|r| r.status == "committed"));
    assert_eq!(
        final_state
            .runs
            .iter()
            .map(|r| r.round_no)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
    let events_final = app2.all_events(&pid).await;
    assert_eq!(event_count(&events_final, "round_started"), 4);
    assert_eq!(event_count(&events_final, "round_committed"), 4);
    assert_eq!(event_count(&events_final, "round_discarded"), 0);
    assert_eq!(
        event_count(&events_final, "task_created"),
        1,
        "no task duplicated"
    );
    assert_eq!(event_count(&events_final, "task_started"), 3);
    assert_eq!(event_count(&events_final, "task_finished"), 2);
    assert_eq!(event_count(&events_final, "task_interrupted"), 1);
    assert_eq!(event_count(&events_final, "task_retried"), 1);
    assert_eq!(event_count(&events_final, "task_restored"), 1);
    assert_eq!(event_count(&events_final, "report_received"), 2);
    assert_eq!(event_count(&events_final, "snapshot_created"), 2);
    assert_eq!(event_count(&events_final, "attempt_superseded"), 0);
    assert_eq!(event_count(&events_final, "task_cancelled"), 0);

    // Cross-problem snapshot access is rejected and leaks nothing.
    let events_a_before = events_final.events.len();
    let b_created = app2
        .create(
            CreateReq::new("题目B：跨题快照必须被拒绝")
                .title("EC-05 题目B")
                .text("other.txt", "other\n"),
        )
        .await;
    let pid_b = b_created.problem_id.clone();
    let b_state = app2
        .wait_state(
            &pid_b,
            "题目B进入等待",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.is_empty()
                    && st.snapshots.is_empty()
                    && st.runs.len() == 1
            },
        )
        .await;
    assert_ne!(pid_b, pid);
    assert_eq!(
        planner2.calls(),
        3,
        "problem B initial round uses the default empty plan"
    );

    let (status, body) = app2.snapshot_raw(&pid_b, &snapshot1).await;
    assert_eq!(
        status, 404,
        "cross-problem snapshot GET must be rejected: {body}"
    );
    assert_eq!(err_code(&body), "snapshot_not_found");
    let body_text = serde_json::to_string(&body).unwrap();
    for needle in ["out.txt", "restored-saw", "first-run-output", "v1"] {
        assert!(
            !body_text.contains(needle),
            "cross-problem error leaked {needle:?}: {body_text}"
        );
    }

    let (status, body) = app2
        .restore_raw(&pid_b, &snapshot1, Some(b_state.problem.control_version))
        .await;
    assert_eq!(
        status, 404,
        "cross-problem snapshot restore must be rejected: {body}"
    );
    assert_eq!(err_code(&body), "snapshot_not_found");
    let body_text = serde_json::to_string(&body).unwrap();
    for needle in ["out.txt", "restored-saw", "first-run-output"] {
        assert!(
            !body_text.contains(needle),
            "cross-problem restore error leaked {needle:?}: {body_text}"
        );
    }
    let b_after = app2.get_state(&pid_b).await;
    assert_eq!(
        b_after.tasks.len(),
        0,
        "B must not gain tasks from A's snapshot"
    );
    assert_eq!(b_after.snapshots.len(), 0);
    assert_eq!(b_after.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        b_after.problem.control_version,
        b_state.problem.control_version
    );

    // Problem A is unaffected by the rejected cross-problem access.
    let a_after = app2.get_state(&pid).await;
    assert_eq!(a_after.tasks.len(), 1);
    assert_eq!(a_after.tasks[0].attempt_count, 3);
    assert_eq!(a_after.snapshots.len(), 2);
    assert_eq!(a_after.reports.len(), 3);
    assert_eq!(
        app2.all_events(&pid).await.events.len(),
        events_a_before,
        "cross-problem rejection must not touch problem A's events"
    );
    assert_eq!(planner2.calls(), 3);

    quiet_ms(500).await;
    assert_eq!(
        planner2.calls(),
        3,
        "no extra planner round after convergence"
    );
    assert_eq!(app2.get_state(&pid).await.tasks[0].attempt_count, 3);

    app2.shutdown().await;
}
