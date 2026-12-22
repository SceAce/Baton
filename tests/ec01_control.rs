//! EC-01: stop while the decision model has not replied; queued/running tasks
//! under stop; pause keeps in-flight reports and holds the queue.

mod common;

use baton::types::*;
use common::*;
use std::time::Duration;

/// EC-01: a stop confirmed before the old model reply arrives must permanently
/// discard that reply — no tasks, no restart, no extra rounds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec01_stop_while_planner_pending_discards_old_reply() {
    let planner = ScriptedPlanner::new();
    // The model is about to return a plan that would create a task.
    planner.push_gated_plan(plan_with_tasks(vec![shell_spec(
        "旧答复中的任务",
        "printf 'should-not-run\\n' > should_not_exist.txt; printf 'task-output\\n'",
    )]));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("停止时模型尚未返回")
                .title("EC-01 停止旧答复")
                .text("sample.txt", "alpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    // Model has read the old target and is waiting.
    planner.wait_entered(1).await;
    let before = app.get_state(&pid).await;
    assert_eq!(before.problem.status, ProblemStatus::Running);
    assert_eq!(before.tasks.len(), 0);
    assert_eq!(before.usage.workflow_calls, 1);
    let old_context = planner.contexts()[0].clone();
    assert_eq!(old_context.target, "停止时模型尚未返回");
    assert_eq!(old_context.target_revision, 1);
    let old_run_id = before.runs[0].id.clone();

    // User clicks stop using the current control version.
    let stop_version = before.problem.control_version;
    let stopped = app.control(&pid, ctl("stop", Some(stop_version))).await;
    assert_eq!(
        stopped.problem.status,
        ProblemStatus::Stopped,
        "with nothing running, stop must take effect immediately: {}",
        describe_state(&stopped)
    );
    assert_eq!(stopped.problem.control_version, stop_version + 1);
    assert_eq!(stopped.tasks.len(), 0);
    assert_eq!(stopped.problem.waiting_reason, None);

    // Now the old reply arrives with a task that conflicts with the stop.
    planner.release_one();

    // The old reply is discarded: run aborted, round_discarded event, nothing created.
    let events = app
        .wait_events(&pid, "round_discarded", Duration::from_secs(10), |ev| {
            event_count(ev, "round_discarded") == 1
        })
        .await;
    assert_eq!(event_count(&events, "round_discarded"), 1);
    let discarded = events_of_kind(&events, "round_discarded");
    assert_eq!(
        discarded[0].payload.get("run_id").and_then(|v| v.as_str()),
        Some(old_run_id.as_str())
    );
    assert_eq!(
        discarded[0].payload.get("reason").and_then(|v| v.as_str()),
        Some("control_changed")
    );
    assert_eq!(
        event_count(&events, "round_committed"),
        0,
        "old plan must not commit"
    );
    assert_eq!(event_count(&events, "task_created"), 0);
    assert_eq!(event_count(&events, "task_started"), 0);
    assert_eq!(event_count(&events, "round_started"), 1);

    // Give any late side effect a chance to show up, then verify final state.
    quiet_ms(500).await;
    let after = app.get_state(&pid).await;
    assert_eq!(
        after.problem.status,
        ProblemStatus::Stopped,
        "must stay stopped"
    );
    assert_eq!(
        after.problem.control_version, stopped.problem.control_version,
        "discarding the old reply must not change control state"
    );
    assert_eq!(after.tasks.len(), 0, "old reply must not create tasks");
    assert_eq!(after.reports.len(), 0);
    assert_eq!(after.snapshots.len(), 0);
    assert_eq!(after.conclusions.len(), 0);
    assert!(
        after.state.claims.is_empty(),
        "old reply must not commit facts"
    );
    assert_eq!(after.runs.len(), 1);
    assert_eq!(after.runs[0].status, "aborted");
    assert_eq!(after.runs[0].error_code.as_deref(), Some("aborted"));
    assert!(after.runs[0].finished_at.is_some());
    assert_eq!(
        after.usage.workflow_calls, 1,
        "no new model call after stop"
    );
    assert_eq!(planner.calls(), 1, "old reply is not retried");
    assert_eq!(
        count_files_named(app.data_dir(), "should_not_exist.txt"),
        0,
        "old plan's shell command must never run"
    );
    // Workspace for the discarded task must not exist either.
    assert_eq!(
        count_files_named(&app.data_dir().join("problems").join(&pid), "sample.txt"),
        0,
        "no attempt workspace may be created by the discarded plan"
    );

    // Refresh: still stopped, and every mutation path is either rejected or a no-op.
    let refreshed = app.get_state(&pid).await;
    assert_eq!(refreshed.problem.status, ProblemStatus::Stopped);
    let (status, body) = app
        .post_message_raw(
            &pid,
            &MessageRequest {
                request_id: None,
                content: "停止后还能发消息吗".into(),
                force_redo: false,
                grant_retry: false,
            },
        )
        .await;
    assert_eq!(
        status, 409,
        "posting a message to a stopped problem: {body}"
    );
    assert_eq!(err_code(&body), "problem_stopped");
    let (status, body) = app
        .control_raw(
            &pid,
            &ctl("resume", Some(refreshed.problem.control_version)),
        )
        .await;
    assert_eq!(status, 409, "resume on a stopped problem: {body}");
    assert_eq!(err_code(&body), "invalid_state");

    // Stopping again with a fresh request id is an idempotent no-op.
    let again = app.stop(&pid).await;
    assert_eq!(again.problem.status, ProblemStatus::Stopped);
    assert_eq!(again.tasks.len(), 0);
    assert_eq!(planner.calls(), 1);

    app.shutdown().await;
}

/// EC-01: stop cancels queued work immediately and terminates the running
/// attempt; the problem settles to `stopped` without starting anything new.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec01_stop_cancels_queued_and_terminates_running() {
    let gate = Gate::new();
    let slow_cmd = format!(
        "printf ready > {ready}; while true; do sleep 0.05; done; printf 'finished\\n' > slow_finished.txt",
        ready = shell_quote(&gate.ready_path("slow").to_string_lossy())
    );
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req("运行中的慢任务", &slow_cmd, vec![req("sample.txt")]),
        shell_spec_req(
            "排队中的任务",
            "printf 'queued-ran\\n' > queued_ran.txt; printf 'queued-output\\n'",
            vec![req("sample.txt")],
        ),
    ]));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.max_workers = 1;
        cfg.shell_timeout_secs = 60;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("停止时仍有任务运行与排队")
                .title("EC-01 停止运行中任务")
                .text("sample.txt", "alpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    gate.wait_ready("slow", Duration::from_secs(20)).await;

    let before = app
        .wait_state(
            &pid,
            "一个运行、一个排队",
            Duration::from_secs(15),
            |st| {
                st.tasks.len() == 2
                    && st
                        .tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Running)
                        .count()
                        == 1
                    && st
                        .tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Queued)
                        .count()
                        == 1
            },
        )
        .await;
    assert_eq!(before.reports.len(), 0);
    let running_task = before
        .tasks
        .iter()
        .find(|t| t.status == TaskStatus::Running)
        .unwrap()
        .clone();
    let queued_task = before
        .tasks
        .iter()
        .find(|t| t.status == TaskStatus::Queued)
        .unwrap()
        .clone();
    let running_attempt_id = running_task.attempts[0].id.clone();
    let queued_attempt_id = queued_task.attempts[0].id.clone();

    // Stop: running attempt is signalled, queued attempt is cancelled at once.
    let stop_version = before.problem.control_version;
    let stopping = app.control(&pid, ctl("stop", Some(stop_version))).await;
    assert!(
        matches!(
            stopping.problem.status,
            ProblemStatus::Stopping | ProblemStatus::Stopped
        ),
        "stop response should be stopping or already stopped: {}",
        describe_state(&stopping)
    );
    assert_eq!(stopping.problem.control_version, stop_version + 1);

    // The system must settle in `stopped` after the running task terminates.
    let settled = app
        .wait_state(
            &pid,
            "停止生效并收敛为 stopped",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::Stopped
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Cancelled)
                    && st.reports.len() == 2
            },
        )
        .await;

    // Running attempt: cancelled report, terminated process, no post-loop side effect.
    let task_run = task_by_title(&settled, "运行中的慢任务");
    assert_eq!(task_run.id, running_task.id);
    assert_eq!(task_run.status, TaskStatus::Cancelled);
    assert_eq!(task_run.attempt_count, 1);
    assert_eq!(task_run.attempts.len(), 1);
    assert_eq!(task_run.attempts[0].id, running_attempt_id);
    assert_eq!(task_run.attempts[0].status, AttemptStatus::Cancelled);
    let report_run = report_by_attempt(&settled, &running_attempt_id).expect("running report");
    assert_eq!(report_run.status, ReportStatus::Cancelled);
    assert!(
        report_run.snapshot_id.is_none(),
        "cancelled attempt needs no snapshot"
    );
    let ws_run = app.data_dir().join(&task_run.attempts[0].workspace_path);
    assert!(
        !ws_run.join("slow_finished.txt").exists(),
        "running command must have been terminated, not allowed to finish"
    );
    assert_eq!(
        count_files_named(app.data_dir(), "slow_finished.txt"),
        0,
        "terminated command must not write its post-loop marker"
    );
    let stderr_or_err = format!(
        "{} {}",
        report_run.summary,
        report_run.error.clone().unwrap_or_default()
    );
    assert!(
        stderr_or_err.contains("取消") || stderr_or_err.contains("停止"),
        "cancelled report should explain the stop: {stderr_or_err}"
    );

    // Queued attempt: cancelled without ever being started, with a cancellation report.
    let task_q = task_by_title(&settled, "排队中的任务");
    assert_eq!(task_q.id, queued_task.id);
    assert_eq!(task_q.status, TaskStatus::Cancelled);
    assert_eq!(task_q.attempt_count, 1);
    assert_eq!(task_q.attempts[0].id, queued_attempt_id);
    assert_eq!(task_q.attempts[0].status, AttemptStatus::Cancelled);
    assert_eq!(
        task_q.attempts[0].started_at, None,
        "queued task never started"
    );
    let report_q = report_by_attempt(&settled, &queued_attempt_id).expect("queued report");
    assert_eq!(report_q.status, ReportStatus::Cancelled);
    assert!(!report_q.late);
    assert_eq!(
        report_q.processed_round,
        Some(0),
        "queued cancellation must not trigger a decision round"
    );
    assert_eq!(
        count_files_named(app.data_dir(), "queued_ran.txt"),
        0,
        "queued task must never execute"
    );
    // The queued task never started, so its attempt workspace must not exist.
    let ws_q = app.data_dir().join(&task_q.attempts[0].workspace_path);
    assert!(!ws_q.exists(), "queued task workspace must not be created");

    // Events: the queued attempt is cancelled explicitly; the running attempt
    // is terminated by the cancel token and finishes as a cancelled report.
    let events = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events, "task_started"),
        1,
        "only the slow task started"
    );
    assert_eq!(
        event_count(&events, "task_cancelled"),
        1,
        "queued attempt cancelled by the stop transaction"
    );
    assert_eq!(
        event_count(&events, "task_finished"),
        1,
        "only the terminated running attempt finalized"
    );
    let cancel_events = events_of_kind(&events, "task_cancelled");
    assert!(cancel_events.iter().all(|e| e
        .payload
        .get("reason")
        .and_then(|v| v.as_str())
        .map(|r| r.contains("停止"))
        .unwrap_or(false)));
    let control_actions: Vec<String> = events_of_kind(&events, "control_changed")
        .iter()
        .filter_map(|e| {
            e.payload
                .get("action")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .collect();
    assert!(
        control_actions.contains(&"stop".to_string()),
        "actions: {control_actions:?}"
    );
    assert!(
        control_actions.contains(&"stopped".to_string()),
        "final stopped transition expected: {control_actions:?}"
    );
    assert_eq!(
        event_count(&events, "round_started"),
        1,
        "cancellation triggers no new round"
    );
    assert_eq!(event_count(&events, "round_committed"), 1);

    // No new tasks/attempts were created; state remains stopped after a refresh.
    assert_eq!(settled.tasks.len(), 2);
    assert_eq!(
        settled.tasks.iter().map(|t| t.attempt_count).sum::<i64>(),
        2
    );
    assert_eq!(settled.usage.workflow_calls, 1);
    quiet_ms(500).await;
    let refreshed = app.get_state(&pid).await;
    assert_eq!(refreshed.problem.status, ProblemStatus::Stopped);
    assert_eq!(
        refreshed.tasks.iter().map(|t| t.attempt_count).sum::<i64>(),
        2
    );
    assert_eq!(planner.calls(), 1);
    assert_eq!(refreshed.reports.len(), 2);

    app.shutdown().await;
}

/// EC-01 control: pause lets the in-flight task finish and deliver its report,
/// holds the queued task and model calls, then resume processes the retained
/// report and starts the queue — no report is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec01_pause_keeps_inflight_report_and_holds_queue() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        gate.gated_spec_req(
            "暂停时仍在运行的任务",
            "inflight",
            "printf 'pause-task-output\\n' > inflight.txt; printf 'inflight-output\\n'",
            vec![req("sample.txt")],
        ),
        shell_spec_req(
            "暂停期间排队的任务",
            "printf 'queued-after-resume\\n' > queued.txt; printf 'queued-output\\n'",
            vec![req("sample.txt")],
        ),
    ]));
    // Round 2 (processing the in-flight report) is gated so we can inspect the
    // retained report after resume.
    planner.push_gated_plan(empty_plan());

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.max_workers = 1;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("暂停保留在途报告并暂停队列")
                .title("EC-01 暂停对照")
                .text("sample.txt", "alpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    gate.wait_ready("inflight", Duration::from_secs(20)).await;

    let before = app
        .wait_state(
            &pid,
            "一个运行、一个排队",
            Duration::from_secs(15),
            |st| {
                st.tasks.len() == 2
                    && st
                        .tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Running)
                        .count()
                        == 1
                    && st
                        .tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Queued)
                        .count()
                        == 1
            },
        )
        .await;
    let running_task = before
        .tasks
        .iter()
        .find(|t| t.status == TaskStatus::Running)
        .unwrap()
        .clone();
    let queued_task = before
        .tasks
        .iter()
        .find(|t| t.status == TaskStatus::Queued)
        .unwrap()
        .clone();

    // Pause while one task runs and one is queued.
    let paused = app.pause(&pid).await;
    assert_eq!(paused.problem.status, ProblemStatus::Paused);
    let paused_version = paused.problem.control_version;

    // Release the in-flight task: it may finish and deliver its report.
    gate.release("inflight");
    let report_while_paused = app
        .wait_state(
            &pid,
            "暂停期间在途任务完成并交回报告",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 2
                    && st
                        .tasks
                        .iter()
                        .any(|t| t.id == running_task.id && t.status == TaskStatus::Completed)
                    && st.reports.len() == 1
                    && st.problem.status == ProblemStatus::Paused
            },
        )
        .await;
    let report1 = report_by_attempt(&report_while_paused, &running_task.attempts[0].id)
        .expect("in-flight report must be retained")
        .clone();
    assert_eq!(report1.status, ReportStatus::Completed);
    assert_eq!(
        report1.processed_round, None,
        "paused report must wait for resume"
    );
    assert!(report1.snapshot_id.is_some());
    assert!(
        report1.known.iter().any(|k| k.contains("inflight-output")),
        "report content: {:?}",
        report1.known
    );

    // The queued task must NOT start while paused, and no model round may run.
    quiet_ms(900).await;
    let held = app.get_state(&pid).await;
    assert_eq!(held.problem.status, ProblemStatus::Paused);
    assert_eq!(
        held.problem.control_version, paused_version,
        "pause state must be stable"
    );
    let held_queue = task_by_title(&held, &queued_task.title);
    assert_eq!(
        held_queue.status,
        TaskStatus::Queued,
        "queued task must stay queued"
    );
    assert_eq!(held_queue.attempts[0].status, AttemptStatus::Queued);
    let held_run = task_by_title(&held, &running_task.title);
    assert_eq!(held_run.status, TaskStatus::Completed);
    assert_eq!(
        held_run.attempt_count, 1,
        "in-flight task must not be re-attempted"
    );
    assert_eq!(held.reports.len(), 1, "report retained, not dropped");
    assert_eq!(held.reports[0].id, report1.id);
    assert_eq!(held.reports[0].processed_round, None);
    assert_eq!(planner.calls(), 1, "no model round while paused");
    assert_eq!(held.usage.workflow_calls, 1);
    let events_paused = app.all_events(&pid).await;
    assert_eq!(event_count(&events_paused, "round_started"), 1);
    assert_eq!(
        event_count(&events_paused, "task_started"),
        1,
        "only the in-flight task started"
    );
    assert_eq!(event_count(&events_paused, "report_received"), 1);
    assert_eq!(
        count_files_named(app.data_dir(), "queued.txt"),
        0,
        "queued task side effect must not exist while paused"
    );
    let q_ws = app.data_dir().join(&held_queue.attempts[0].workspace_path);
    assert!(!q_ws.exists(), "queued task must not have a workspace yet");

    // Resume: the retained report is processed by round 2 and the queue starts.
    let resumed = app.resume(&pid).await;
    assert_eq!(resumed.problem.status, ProblemStatus::Running);
    // Only the second planner call is gated (the first call was immediate).
    planner.wait_entered(1).await;
    let ctx2 = planner.contexts()[1].clone();
    assert!(
        ctx2.new_reports.iter().any(|r| r.id == report1.id),
        "resumed round must see the retained report: {:?}",
        ctx2.new_reports
            .iter()
            .map(|r| r.id.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(ctx2.planning_reason, "new_reports");
    planner.release_one();

    let final_state = app
        .wait_state(
            &pid,
            "继续后报告被处理、队列任务完成",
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
    let report1_final = report_by_attempt(&final_state, &running_task.attempts[0].id)
        .expect("report 1 retained")
        .clone();
    assert_eq!(
        report1_final.id, report1.id,
        "the retained report is not replaced"
    );
    assert_eq!(
        report1_final.processed_round,
        Some(2),
        "retained report processed once after resume"
    );
    assert_eq!(report1_final.status, ReportStatus::Completed);

    let done_q = task_by_title(&final_state, &queued_task.title);
    assert_eq!(done_q.id, queued_task.id);
    assert_eq!(done_q.status, TaskStatus::Completed);
    assert_eq!(done_q.attempt_count, 1);
    let report_q = done_q.latest_report.clone().expect("queued task report");
    assert_eq!(report_q.status, ReportStatus::Completed);
    assert_eq!(
        report_q.processed_round,
        Some(3),
        "queued report processed in round 3"
    );
    assert!(report_q.known.iter().any(|k| k.contains("queued-output")));
    assert!(
        app.data_dir()
            .join(&done_q.attempts[0].workspace_path)
            .join("queued.txt")
            .exists(),
        "queued task ran after resume"
    );
    // Both reports delivered exactly once; planner rounds: initial, R1, R2.
    assert_eq!(final_state.reports.len(), 2);
    assert_eq!(planner.calls(), 3);
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "round_started"), 3);
    assert_eq!(event_count(&events, "report_received"), 2);
    assert_eq!(event_count(&events, "task_started"), 2);
    assert_eq!(event_count(&events, "task_finished"), 2);
    assert_eq!(event_count(&events, "task_cancelled"), 0);

    app.shutdown().await;
}
