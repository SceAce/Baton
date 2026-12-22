//! M2-3 / M2-4 / M2-5: restart recovery, late old runs and cross-problem
//! snapshot isolation, plus file-level snapshot restore verification.

mod common;

use baton::types::*;
use common::*;
use std::time::Duration;

const SAMPLE: &str = "alpha\nbeta\nalpha\n";

fn starting_names(st: &ProblemState) -> Vec<&str> {
    st.tasks.iter().map(|t| t.title.as_str()).collect()
}

// ---------------------------------------------------------------------------
// M2-3: crash while one attempt is running and another is queued; restart.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_3_restart_marks_running_interrupted_and_starts_queued_task() {
    let gate = Gate::new();
    let planner1 = ScriptedPlanner::new();
    let gated_cmd = gate.gated_command(
        "a",
        "printf 'gated-output\\n'; printf 'gated-done\\n' > gated.txt",
    );
    planner1.push_plan(plan_with_tasks(vec![
        shell_spec_req("挂起中的任务A", &gated_cmd, vec![req("sample.txt")]),
        shell_spec_req(
            "排队中的任务B",
            "printf 'fast-output\\n'; printf 'fast-done\\n' > fast.txt",
            vec![req("sample.txt")],
        ),
    ]));

    let app = TestApp::with_scripted(planner1.clone(), |cfg| {
        cfg.max_workers = 1;
    })
    .await;
    let data_dir = app.data_dir().to_path_buf();
    let created = app
        .create(
            CreateReq::new("重启恢复：一个运行中、一个排队")
                .title("M2-3 重启恢复")
                .text("sample.txt", SAMPLE),
        )
        .await;
    let pid = created.problem_id.clone();
    let original_sha = created.state.materials[0].sha256.clone();

    // A is running and blocked on its gate; B must be queued (max_workers = 1).
    gate.wait_ready("a", Duration::from_secs(20)).await;
    let before = app
        .wait_state(
            &pid,
            "A 运行中、B 排队",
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
    let task_a = task_by_title(&before, "任务A").clone();
    let task_b = task_by_title(&before, "任务B").clone();
    let attempt_a = task_a.attempts[0].clone();
    let attempt_b = task_b.attempts[0].clone();
    assert_eq!(attempt_a.status, AttemptStatus::Running);
    assert_eq!(attempt_b.status, AttemptStatus::Queued);
    assert_eq!(attempt_a.attempt_no, 1);
    assert_eq!(attempt_b.attempt_no, 1);
    assert!(!gate.ready_path("b").exists());
    let before_task_ids: Vec<String> = before.tasks.iter().map(|t| t.id.clone()).collect();
    let before_started = app.all_events(&pid).await;
    assert_eq!(
        event_count(&before_started, "task_started"),
        1,
        "only A started"
    );
    assert_eq!(event_count(&before_started, "task_created"), 2);

    // Simulate a crash: abort workers without graceful drain.
    app.crash().await;

    // Restart against the same data directory. The first planner call is gated
    // so we can inspect exactly what the recovered context contains.
    let planner2 = ScriptedPlanner::new();
    planner2.push_gated_plan(empty_plan());
    let app2 = TestApp::start_in(
        &data_dir,
        |cfg| {
            cfg.max_workers = 1;
        },
        planner2.clone(),
    )
    .await;

    // The recovered planner must see the interrupted report as pending input.
    planner2.wait_entered(1).await;
    let ctx1 = planner2.contexts()[0].clone();
    assert_eq!(ctx1.problem_id, pid);
    assert_eq!(ctx1.target, "重启恢复：一个运行中、一个排队");
    assert!(
        ctx1.new_reports
            .iter()
            .any(|r| r.status == ReportStatus::Interrupted && r.task_id == task_a.id),
        "recovered context must contain the interrupted report: {:?}",
        ctx1.new_reports
            .iter()
            .map(|r| (r.id.clone(), r.status, r.late))
            .collect::<Vec<_>>()
    );
    let ctx_task_a = ctx1
        .tasks
        .iter()
        .find(|t| t.id == task_a.id)
        .expect("task A in context");
    let ctx_task_b = ctx1
        .tasks
        .iter()
        .find(|t| t.id == task_b.id)
        .expect("task B in context");
    assert_eq!(ctx_task_a.status, TaskStatus::Interrupted);
    // The coordinator claims the recovered queued task before/while starting
    // the recovery round, so B may already be running — or have finished very
    // quickly — by the time the context is captured; either way it is the same
    // attempt that continues after restart.
    assert!(
        matches!(
            ctx_task_b.status,
            TaskStatus::Queued | TaskStatus::Running | TaskStatus::Completed
        ),
        "recovered task B should be queued, claimed or already completed, got {:?}",
        ctx_task_b.status
    );
    assert_eq!(ctx_task_b.attempt_count, 1);

    // While the round is gated, the recovered queued task B is claimed with its
    // original attempt id and completes without creating a new task/attempt.
    let b_done = app2
        .wait_state(
            &pid,
            "重启后 B 继续执行并完成",
            Duration::from_secs(20),
            |st| {
                st.tasks
                    .iter()
                    .any(|t| t.id == task_b.id && t.status == TaskStatus::Completed)
            },
        )
        .await;
    let task_b_after = task_by_title(&b_done, "任务B");
    assert_eq!(task_b_after.id, task_b.id, "task id must be preserved");
    assert_eq!(
        task_b_after.attempt_count, 1,
        "queued task must not be re-attempted"
    );
    assert_eq!(task_b_after.attempts.len(), 1);
    assert_eq!(
        task_b_after.attempts[0].id, attempt_b.id,
        "the queued attempt must be the one that runs after restart"
    );
    assert_eq!(task_b_after.attempts[0].status, AttemptStatus::Completed);
    let report_b = task_b_after.latest_report.clone().expect("B report");
    assert_eq!(report_b.status, ReportStatus::Completed);
    assert!(report_b.known.iter().any(|k| k.contains("fast-output")));

    // Release the recovered round (processes the interrupted report).
    planner2.release_one();

    // Wait until everything settles: A interrupted, B completed, both reports
    // processed exactly once, no extra tasks.
    let final_state = app2
        .wait_state(
            &pid,
            "重启后收敛：A 中断、B 完成、报告均被处理",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 2
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;

    let task_a_after = task_by_title(&final_state, "任务A");
    assert_eq!(task_a_after.id, task_a.id, "A task id preserved");
    assert_eq!(task_a_after.status, TaskStatus::Interrupted);
    assert_eq!(task_a_after.attempt_count, 1);
    assert_eq!(task_a_after.attempts.len(), 1);
    assert_eq!(task_a_after.attempts[0].id, attempt_a.id);
    assert_eq!(task_a_after.attempts[0].status, AttemptStatus::Interrupted);
    let report_a = task_a_after
        .latest_report
        .clone()
        .expect("A interrupted report");
    assert_eq!(report_a.status, ReportStatus::Interrupted);
    assert!(
        report_a.summary.contains("中断")
            || report_a.error.as_deref().unwrap_or("").contains("中断"),
        "interrupted report must explain the crash: summary={:?} error={:?}",
        report_a.summary,
        report_a.error
    );
    assert!(!report_a.late, "current attempt interruption is not late");
    assert_eq!(
        report_a.processed_round,
        Some(2),
        "interrupted report processed in round 2"
    );

    let task_b_final = task_by_title(&final_state, "任务B");
    assert_eq!(task_b_final.status, TaskStatus::Completed);
    let report_b_final = task_b_final.latest_report.clone().expect("B report final");
    assert_eq!(report_b_final.id, report_b.id);
    let b_round = report_b_final
        .processed_round
        .expect("B report must be processed after restart");
    assert!(
        matches!(b_round, 2 | 3),
        "B report processed in round 2 (batched with the interrupted report) or round 3, got {b_round}"
    );
    assert!(!report_b_final.late);
    assert!(
        report_b_final.snapshot_id.is_some(),
        "B must have a valid snapshot"
    );

    // Task ids and attempts are exactly as before the crash (no duplication).
    let mut after_ids: Vec<String> = final_state.tasks.iter().map(|t| t.id.clone()).collect();
    after_ids.sort();
    let mut before_ids = before_task_ids.clone();
    before_ids.sort();
    assert_eq!(
        after_ids, before_ids,
        "no tasks created or lost across restart"
    );
    assert_eq!(
        final_state
            .tasks
            .iter()
            .map(|t| t.attempt_count)
            .sum::<i64>(),
        2
    );
    // The crashed attempt never reached snapshot publication; only B has one.
    assert_eq!(
        final_state.snapshots.len(),
        1,
        "only the completed attempt B should have a snapshot"
    );
    assert_eq!(final_state.snapshots[0].task_id, task_b.id);
    assert!(task_a_after.attempts[0].snapshot_id.is_none());
    assert_eq!(final_state.materials.len(), 1);
    assert_eq!(final_state.materials[0].sha256, original_sha);
    let blob = app2.data_dir().join("blobs").join(&original_sha);
    assert_eq!(
        read_bytes(&blob),
        SAMPLE.as_bytes(),
        "original material unchanged"
    );

    // Planner calls: one for the interrupted report, plus one for B's report
    // if B finished after the first recovered context was captured. With report
    // batching B may instead arrive together with the interrupted report.
    let expected_calls = if b_round == 2 { 1 } else { 2 };
    assert_eq!(
        planner2.calls(),
        expected_calls,
        "unexpected extra planner rounds after restart"
    );
    let contexts = planner2.contexts();
    if b_round == 3 {
        let ctx2 = &contexts[1];
        assert!(
            ctx2.new_reports
                .iter()
                .any(|r| r.attempt_id == attempt_b.id && r.status == ReportStatus::Completed),
            "second recovered round must see B's report"
        );
        assert!(
            ctx2.new_reports
                .iter()
                .all(|r| r.attempt_id != attempt_a.id),
            "interrupted report must not be processed twice"
        );
    } else {
        assert!(
            contexts[0]
                .new_reports
                .iter()
                .any(|r| { r.attempt_id == attempt_b.id && r.status == ReportStatus::Completed }),
            "batched recovered round must see both reports: {:?}",
            contexts[0]
                .new_reports
                .iter()
                .map(|r| (r.attempt_id.clone(), r.status))
                .collect::<Vec<_>>()
        );
    }

    // Events: crash recovery + queued dispatch, no duplicate creation.
    let events = app2.all_events(&pid).await;
    assert_eq!(
        event_count(&events, "task_created"),
        2,
        "no new tasks after restart"
    );
    assert_eq!(event_count(&events, "task_interrupted"), 1);
    let interrupted = events_of_kind(&events, "task_interrupted");
    assert_eq!(
        interrupted[0]
            .payload
            .get("attempt_id")
            .and_then(|v| v.as_str()),
        Some(attempt_a.id.as_str())
    );
    assert_eq!(
        event_count(&events, "task_started"),
        2,
        "A started once (before), B once (after)"
    );
    let started_after_restart: Vec<&str> = events_of_kind(&events, "task_started")
        .iter()
        .filter_map(|e| e.payload.get("attempt_id").and_then(|v| v.as_str()))
        .collect();
    assert!(started_after_restart.contains(&attempt_b.id.as_str()));
    assert_eq!(event_count(&events, "task_cancelled"), 0);
    // A was interrupted (not "finished"); only B completed normally.
    assert_eq!(event_count(&events, "task_finished"), 1);
    // Recovery records the interrupted report via `task_interrupted` (not
    // `report_received`); B's normal completion emits `report_received`.
    assert_eq!(event_count(&events, "report_received"), 1);

    // A second restart must not re-run the interrupted task or create anything.
    app2.shutdown().await;
    let planner3 = ScriptedPlanner::new();
    let app3 = TestApp::start_in(&data_dir, |_| {}, planner3.clone()).await;
    let again = app3
        .wait_state(
            &pid,
            "再次重启后状态保持",
            Duration::from_secs(15),
            |st| st.problem.status == ProblemStatus::WaitingUser && st.tasks.len() == 2,
        )
        .await;
    assert_eq!(starting_names(&again).len(), 2);
    assert_eq!(again.tasks.iter().map(|t| t.attempt_count).sum::<i64>(), 2);
    assert_eq!(again.reports.len(), 2);
    assert_eq!(
        planner3.calls(),
        0,
        "nothing pending after a settled restart"
    );
    app3.shutdown().await;
}

// ---------------------------------------------------------------------------
// M2-4: old run finishes late after a restored newer run completed.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_4_late_old_run_does_not_overwrite_new_run() {
    let gate = Gate::new();
    let phase1 = gate.root().join("phase1");
    let phase3 = gate.root().join("phase3");
    let ready = gate.ready_path("slow");
    let release = gate.release_path("slow");
    // Phase 1 (first run): quick v1.
    // Phase 3 (restored run): proves the restored workspace still has v1, then
    // writes a distinct output.
    // Otherwise (retry): block until released, then write v2.
    let cmd = format!(
        "if [ -f {p1} ]; then printf 'v1\\n' > out.txt; printf 'phase1-output\\n'; \
         elif [ -f {p3} ]; then printf 'restored-out:'; cat out.txt; printf 'phase3-output\\n'; \
         else printf ready > {ready}; while [ ! -f {release} ]; do sleep 0.02; done; printf 'v2\\n' > out.txt; printf 'slow-output\\n'; fi",
        p1 = shell_quote(&phase1.to_string_lossy()),
        p3 = shell_quote(&phase3.to_string_lossy()),
        ready = shell_quote(&ready.to_string_lossy()),
        release = shell_quote(&release.to_string_lossy()),
    );

    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "旧运行任务",
        &cmd,
        vec![req("sample.txt")],
    )]));
    planner.push_plan(plan_tasks_conclusion(
        Vec::new(),
        "第一轮结果已经完成",
        &["第一轮事实"],
    ));
    planner.push_plan(plan_tasks_conclusion(
        Vec::new(),
        "新运行结果优先",
        &["新运行事实"],
    ));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("恢复后新运行优先，旧运行迟到")
                .title("M2-4 旧结果不覆盖新结果")
                .text("sample.txt", "base\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    // 1. Phase 1 completes and is processed.
    std::fs::write(&phase1, b"phase1").unwrap();
    let first = app
        .wait_state(
            &pid,
            "第一轮完成并被处理",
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
    let task_id = first.tasks[0].id.clone();
    let attempt1 = first.tasks[0].attempts[0].clone();
    let report1 = first.reports[0].clone();
    let snapshot1 = attempt1.snapshot_id.clone().expect("snapshot S1");
    assert_eq!(report1.attempt_id, attempt1.id);
    assert!(report1.known.iter().any(|k| k.contains("phase1-output")));
    assert_eq!(
        first.conclusions.last().map(|c| c.content.as_str()),
        Some("第一轮结果已经完成")
    );
    assert_eq!(
        planner.calls(),
        2,
        "round 1 creates task, round 2 processes R1"
    );

    // S1 really captured v1 in the workspace.
    let ws1 = app.data_dir().join(&attempt1.workspace_path);
    assert_eq!(read_to_string(&ws1.join("out.txt")), "v1\n");
    let detail1 = app.snapshot_detail(&pid, &snapshot1).await;
    let out_entry = detail1
        .files
        .iter()
        .find(|f| f.path == "out.txt")
        .expect("S1 contains out.txt");
    assert_eq!(out_entry.sha256, sha256_hex(b"v1\n"));

    // 2. Retry: remove phase1 so attempt 2 blocks on the gate.
    std::fs::remove_file(&phase1).unwrap();
    let retried = app.retry_task(&pid, &task_id).await;
    assert_eq!(retried.problem.status, ProblemStatus::Running);
    let task_after_retry = task_by_title(&retried, "旧运行任务");
    assert_eq!(
        task_after_retry.id, task_id,
        "task_id must not change on retry"
    );
    assert_eq!(task_after_retry.attempt_count, 2);
    assert_eq!(task_after_retry.attempts.len(), 2);
    let attempt2 = task_after_retry.attempts[1].clone();
    assert_eq!(attempt2.attempt_no, 2);
    assert_eq!(attempt2.status, AttemptStatus::Queued);
    assert_eq!(
        task_after_retry.current_attempt_id.as_deref(),
        Some(attempt2.id.as_str())
    );
    wait_for_file(&ready, Duration::from_secs(20))
        .await
        .expect("slow attempt 2 must start and block on its gate");
    let slow_state = app
        .wait_state(&pid, "attempt 2 运行中", Duration::from_secs(10), |st| {
            st.tasks[0]
                .attempts
                .iter()
                .any(|a| a.id == attempt2.id && a.status == AttemptStatus::Running)
                && st.tasks[0].latest_report.as_ref().map(|r| r.id.as_str())
                    == Some(report1.id.as_str())
        })
        .await;
    assert_eq!(slow_state.problem.status, ProblemStatus::Running);
    // TaskView.latest_report is the most recent non-late report of the task:
    // while attempt 2 is still running, the previous valid report R1 stays
    // visible (it is traceable, and later R2 will be excluded as late).
    assert_eq!(
        slow_state.tasks[0]
            .latest_report
            .as_ref()
            .map(|r| r.id.as_str()),
        Some(report1.id.as_str())
    );
    assert_eq!(planner.calls(), 2, "no round while attempt 2 is running");

    // 3. Restore S1 while attempt 2 is still blocked -> attempt 3.
    std::fs::write(&phase3, b"phase3").unwrap();
    let restored = app.restore(&pid, &snapshot1).await;
    let task_after_restore = task_by_title(&restored, "旧运行任务");
    assert_eq!(
        task_after_restore.id, task_id,
        "task_id preserved across restore"
    );
    assert_eq!(task_after_restore.attempt_count, 3);
    assert_eq!(task_after_restore.attempts.len(), 3);
    let attempt3 = task_after_restore.attempts[2].clone();
    assert_eq!(attempt3.attempt_no, 3);
    assert_ne!(attempt3.id, attempt2.id);
    assert_eq!(
        attempt3.restored_from_snapshot_id.as_deref(),
        Some(snapshot1.as_str())
    );
    assert_eq!(
        task_after_restore.current_attempt_id.as_deref(),
        Some(attempt3.id.as_str())
    );

    // Attempt 3 runs quickly; its report R3 is processed in round 3.
    let after_new = app
        .wait_state(
            &pid,
            "恢复的新运行完成且 R3 被处理",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].attempts.len() == 3
                    && st
                        .reports
                        .iter()
                        .any(|r| r.attempt_id == attempt3.id && r.processed_round.is_some())
                    && st.tasks[0]
                        .attempts
                        .iter()
                        .any(|a| a.id == attempt3.id && a.status == AttemptStatus::Completed)
            },
        )
        .await;
    assert_eq!(planner.calls(), 3, "three rounds: initial, R1, R3");
    let report3 = report_by_attempt(&after_new, &attempt3.id)
        .expect("R3")
        .clone();
    assert!(!report3.late);
    assert_eq!(report3.status, ReportStatus::Completed);
    assert!(
        report3.known.iter().any(|k| k.contains("restored-out:v1")),
        "restored attempt must see the v1 workspace from S1: {:?}",
        report3.known
    );
    assert!(report3.known.iter().any(|k| k.contains("phase3-output")));
    assert_ne!(report3.id, report1.id);
    assert_eq!(
        after_new.conclusions.last().map(|c| c.content.as_str()),
        Some("新运行结果优先")
    );
    assert!(after_new.state.claims.iter().any(|f| f == "新运行事实"));
    let task_now = task_by_title(&after_new, "旧运行任务");
    assert_eq!(
        task_now.latest_report.as_ref().map(|r| r.id.as_str()),
        Some(report3.id.as_str()),
        "latest report must reference the new run"
    );
    assert_eq!(
        task_now.current_attempt_id.as_deref(),
        Some(attempt3.id.as_str())
    );
    // Attempt 2 is still running and is no longer current.
    let attempt2_now = task_now
        .attempts
        .iter()
        .find(|a| a.id == attempt2.id)
        .unwrap();
    assert_eq!(attempt2_now.status, AttemptStatus::Running);
    assert!(!attempt2_now.is_current);

    // Round 3's fresh context saw only R3, never R1 (processed once each).
    let contexts = planner.contexts();
    assert_eq!(contexts.len(), 3);
    let ctx_r1 = &contexts[1];
    assert!(ctx_r1.new_reports.iter().any(|r| r.id == report1.id));
    let ctx_r3 = &contexts[2];
    assert!(ctx_r3.new_reports.iter().any(|r| r.id == report3.id));
    assert!(ctx_r3.new_reports.iter().all(|r| r.id != report1.id));
    assert!(ctx_r3
        .new_reports
        .iter()
        .all(|r| r.attempt_id != attempt2.id));

    // 4. Release the old run: its late report must stay traceable but never
    //    overwrite the current result, facts or conclusion.
    let conclusions_before = after_new.conclusions.len();
    let facts_before = after_new.state.claims.clone();
    gate.release("slow");
    let after_late = app
        .wait_state(
            &pid,
            "旧运行迟到报告到达",
            Duration::from_secs(20),
            |st| {
                st.reports
                    .iter()
                    .any(|r| r.attempt_id == attempt2.id && r.late)
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    let report2 = report_by_attempt(&after_late, &attempt2.id)
        .expect("R2")
        .clone();
    assert!(report2.late, "attempt 2 report must be marked late");
    assert_eq!(report2.status, ReportStatus::Completed);
    assert!(report2.known.iter().any(|k| k.contains("slow-output")));
    assert_eq!(
        report2.processed_round,
        Some(-1),
        "late reports are not queued for a new decision round"
    );
    assert!(
        report2.snapshot_id.is_some(),
        "late snapshot stays traceable"
    );
    assert_eq!(
        after_late.reports.len(),
        3,
        "R1, R2 and R3 all remain traceable"
    );

    let task_final = task_by_title(&after_late, "旧运行任务");
    assert_eq!(task_final.id, task_id);
    assert_eq!(task_final.attempt_count, 3);
    assert_eq!(task_final.attempts.len(), 3);
    let attempt2_final = task_final
        .attempts
        .iter()
        .find(|a| a.id == attempt2.id)
        .unwrap();
    assert_eq!(attempt2_final.status, AttemptStatus::Completed);
    assert_eq!(
        attempt2_final.report_id.as_deref(),
        Some(report2.id.as_str())
    );
    assert_eq!(attempt2_final.attempt_no, 2);
    assert!(!attempt2_final.is_current);
    assert_eq!(
        task_final.current_attempt_id.as_deref(),
        Some(attempt3.id.as_str())
    );
    assert_eq!(task_final.status, TaskStatus::Completed);
    assert_eq!(
        task_final.latest_report.as_ref().map(|r| r.id.as_str()),
        Some(report3.id.as_str()),
        "late old report must not replace latest_report"
    );
    let attempt3_final = task_final
        .attempts
        .iter()
        .find(|a| a.id == attempt3.id)
        .unwrap();
    assert!(attempt3_final.is_current);
    assert_eq!(attempt3_final.attempt_no, 3);

    // The late report triggered no extra model round and changed no fact/conclusion.
    quiet_ms(700).await;
    let settled = app.get_state(&pid).await;
    assert_eq!(
        planner.calls(),
        3,
        "late report must not trigger a new planner round"
    );
    assert_eq!(
        settled.conclusions.len(),
        conclusions_before,
        "no new conclusion from late run"
    );
    assert_eq!(
        settled.conclusions.last().map(|c| c.content.as_str()),
        Some("新运行结果优先")
    );
    assert_eq!(
        settled.state.claims, facts_before,
        "late report must not alter facts"
    );
    assert_eq!(
        settled.tasks[0]
            .latest_report
            .as_ref()
            .map(|r| r.id.as_str()),
        Some(report3.id.as_str())
    );
    assert_eq!(
        settled.tasks[0].current_attempt_id.as_deref(),
        Some(attempt3.id.as_str())
    );
    assert_eq!(settled.reports.len(), 3);
    assert_eq!(settled.problem.status, ProblemStatus::WaitingUser);

    // Events: no new round after the late report; late flag recorded.
    let events = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events, "round_started"),
        3,
        "no round for the late report"
    );
    assert_eq!(event_count(&events, "round_committed"), 3);
    let late_reports: Vec<&EventView> = events_of_kind(&events, "report_received")
        .into_iter()
        .filter(|e| e.payload.get("late").and_then(|v| v.as_bool()) == Some(true))
        .collect();
    assert_eq!(late_reports.len(), 1, "one late report_received event");
    assert_eq!(
        late_reports[0]
            .payload
            .get("attempt_id")
            .and_then(|v| v.as_str()),
        Some(attempt2.id.as_str())
    );

    // Late snapshot content is still verifiable and distinct from S1.
    let late_snapshot = report2.snapshot_id.clone().unwrap();
    assert_ne!(late_snapshot, snapshot1);
    let late_detail = app.snapshot_detail(&pid, &late_snapshot).await;
    let late_out = late_detail
        .files
        .iter()
        .find(|f| f.path == "out.txt")
        .expect("late snapshot contains out.txt");
    assert_eq!(late_out.sha256, sha256_hex(b"v2\n"));
    // S1 is untouched.
    let detail1_again = app.snapshot_detail(&pid, &snapshot1).await;
    assert_eq!(
        detail1_again
            .files
            .iter()
            .find(|f| f.path == "out.txt")
            .map(|f| f.sha256.as_str()),
        Some(sha256_hex(b"v1\n").as_str())
    );

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// M2-5 / EC-08: cross-problem snapshot reads and restores are rejected.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_5_cross_problem_snapshot_is_rejected() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "题目A的任务",
        "printf 'a-secret-data\\n' > a_secret.txt; printf 'A-output\\n'",
        vec![req("sample.txt")],
    )]));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;

    // Problem A: one completed task with snapshot S_A.
    let a = app
        .create(
            CreateReq::new("题目 A：产生一份含私有内容的快照")
                .title("题目A")
                .text("sample.txt", "A-material\n"),
        )
        .await;
    let pid_a = a.problem_id.clone();
    let a_done = app
        .wait_state(
            &pid_a,
            "题目A任务完成且报告被处理",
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
    let snapshot_a = a_done.tasks[0].attempts[0]
        .snapshot_id
        .clone()
        .expect("snapshot S_A");
    let ws_a = app
        .data_dir()
        .join(&a_done.tasks[0].attempts[0].workspace_path);
    assert_eq!(
        read_to_string(&ws_a.join("a_secret.txt")),
        "a-secret-data\n"
    );

    // Problem B: unrelated, no tasks of its own (request id "problem B").
    let b = app
        .create(
            CreateReq::new("题目 B：独立题目")
                .title("题目B")
                .text("sample.txt", "B-material\n"),
        )
        .await;
    let pid_b = b.problem_id.clone();
    assert_ne!(pid_a, pid_b);
    let b_before = app
        .wait_state(
            &pid_b,
            "题目B进入等待",
            Duration::from_secs(15),
            |st| st.problem.status == ProblemStatus::WaitingUser,
        )
        .await;
    assert_eq!(b_before.tasks.len(), 0);
    assert_eq!(b_before.snapshots.len(), 0);

    // GET snapshot under problem B with A's snapshot id -> 404, no leak.
    let (status, body) = app.snapshot_raw(&pid_b, &snapshot_a).await;
    assert_eq!(
        status, 404,
        "cross-problem snapshot GET must be rejected: {body}"
    );
    assert_eq!(err_code(&body), "snapshot_not_found");
    let body_text = serde_json::to_string(&body).unwrap();
    for needle in ["a_secret.txt", "a-secret-data", "A-output"] {
        assert!(
            !body_text.contains(needle),
            "cross-problem snapshot error leaked {needle:?}: {body_text}"
        );
    }

    // POST restore under problem B with A's snapshot id -> 404, B unchanged.
    let (status, body) = app
        .restore_raw(&pid_b, &snapshot_a, Some(b_before.problem.control_version))
        .await;
    assert_eq!(
        status, 404,
        "cross-problem snapshot restore must be rejected: {body}"
    );
    assert_eq!(err_code(&body), "snapshot_not_found");
    let body_text = serde_json::to_string(&body).unwrap();
    for needle in ["a_secret.txt", "a-secret-data", "A-output"] {
        assert!(
            !body_text.contains(needle),
            "restore error leaked {needle:?}: {body_text}"
        );
    }
    let b_after = app.get_state(&pid_b).await;
    assert_eq!(
        b_after.tasks.len(),
        0,
        "B must not gain tasks from A's snapshot"
    );
    assert_eq!(b_after.snapshots.len(), 0);
    assert_eq!(b_after.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        b_after.problem.control_version,
        b_before.problem.control_version
    );

    // Nonexistent snapshot on the correct problem -> 404 too.
    let (status, body) = app.snapshot_raw(&pid_a, "snap_does_not_exist").await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(err_code(&body), "snapshot_not_found");

    // Same problem: the snapshot remains readable and its files are intact.
    let (status, value) = app.snapshot_raw(&pid_a, &snapshot_a).await;
    assert_eq!(status, 200, "same-problem snapshot GET must work: {value}");
    let detail: SnapshotDetailResponse = serde_json::from_value(value).expect("parse detail");
    let names: Vec<&str> = detail.files.iter().map(|f| f.path.as_str()).collect();
    assert!(names.contains(&"a_secret.txt"), "files: {names:?}");
    assert!(names.contains(&"sample.txt"), "files: {names:?}");
    assert_eq!(detail.snapshot.id, snapshot_a);
    assert_eq!(detail.snapshot.task_id, a_done.tasks[0].id);
    assert_eq!(detail.snapshot.problem_id, pid_a);
    // A is unaffected by the rejected cross-problem restore.
    let a_after = app.get_state(&pid_a).await;
    assert_eq!(a_after.tasks.len(), 1);
    assert_eq!(a_after.tasks[0].attempt_count, 1);
    assert_eq!(a_after.snapshots.len(), 1);
    assert_eq!(a_after.snapshots[0].id, snapshot_a);

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// Snapshot restore content (file level): restore while paused so the new
// attempt stays queued and its restored workspace can be inspected.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_snapshot_restore_restores_workspace_files_while_paused() {
    let planner = ScriptedPlanner::new();
    planner.push_gated_plan(plan_with_tasks(vec![shell_spec_req(
        "快照任务",
        "printf 'fresh\\n' > out.txt; printf 'restored-marker\\n' > keep.txt; printf 'task-output\\n'",
        vec![req("sample.txt")],
    )]));
    planner.push_gated_plan(empty_plan());

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("快照恢复内容校验")
                .title("快照恢复内容")
                .text("sample.txt", "base\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    // Round 1 is gated; pause before the plan commits so nothing starts.
    planner.wait_entered(1).await;
    let paused = app.pause(&pid).await;
    assert_eq!(paused.problem.status, ProblemStatus::Paused);
    planner.release_one();

    let queued = app
        .wait_state(
            &pid,
            "暂停期间任务已创建但不启动",
            Duration::from_secs(15),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Queued
                    && st.problem.status == ProblemStatus::Paused
            },
        )
        .await;
    assert_eq!(queued.tasks[0].attempts[0].status, AttemptStatus::Queued);
    assert_eq!(queued.tasks[0].attempt_count, 1);
    quiet_ms(350).await;
    let still_paused = app.get_state(&pid).await;
    assert_eq!(
        still_paused.tasks[0].status,
        TaskStatus::Queued,
        "paused queue must not start"
    );
    assert_eq!(event_count(&app.all_events(&pid).await, "task_started"), 0);

    // Resume: the task runs, reports, and its report is picked up by round 2
    // (gated so we can pause again with the round in flight).
    app.resume(&pid).await;
    planner.wait_entered(2).await;
    let done = app
        .wait_state(
            &pid,
            "任务完成且报告待处理",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
            },
        )
        .await;
    let task_id = done.tasks[0].id.clone();
    let attempt1 = done.tasks[0].attempts[0].clone();
    let report1 = done.reports[0].clone();
    let snapshot1 = attempt1.snapshot_id.clone().expect("snapshot S1");

    // Pause while round 2 is gated, then let it commit (allowed while paused).
    let p2 = app.pause(&pid).await;
    assert_eq!(p2.problem.status, ProblemStatus::Paused);
    planner.release_one();
    let paused2 = app
        .wait_state(
            &pid,
            "暂停下提交报告处理",
            Duration::from_secs(15),
            |st| {
                st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
                    && st.problem.status == ProblemStatus::Paused
                    && planner.calls() == 2
            },
        )
        .await;
    assert_eq!(paused2.tasks[0].status, TaskStatus::Completed);
    assert_eq!(planner.calls(), 2);
    // Let the coordinator settle while paused.
    quiet_ms(250).await;

    // Inspect S1's workspace content and snapshot manifest.
    let ws1 = app.data_dir().join(&attempt1.workspace_path);
    let original_sample = read_to_string(&ws1.join("sample.txt"));
    let original_out = read_to_string(&ws1.join("out.txt"));
    let original_keep = read_to_string(&ws1.join("keep.txt"));
    assert_eq!(original_sample, "base\n");
    assert_eq!(original_out, "fresh\n");
    assert_eq!(original_keep, "restored-marker\n");
    let detail = app.snapshot_detail(&pid, &snapshot1).await;
    let file_map: std::collections::HashMap<&str, &str> = detail
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.sha256.as_str()))
        .collect();
    assert_eq!(
        file_map.get("sample.txt").copied(),
        Some(sha256_hex(original_sample.as_bytes()).as_str())
    );
    assert_eq!(
        file_map.get("out.txt").copied(),
        Some(sha256_hex(original_out.as_bytes()).as_str())
    );
    assert_eq!(
        file_map.get("keep.txt").copied(),
        Some(sha256_hex(original_keep.as_bytes()).as_str())
    );

    // Restore S1 while paused: new attempt 2 is queued with task_id preserved.
    let restored_state = app.restore(&pid, &snapshot1).await;
    assert_eq!(restored_state.problem.status, ProblemStatus::Paused);
    let task = task_by_title(&restored_state, "快照任务");
    assert_eq!(task.id, task_id, "restore keeps task_id");
    assert_eq!(task.attempt_count, 2);
    assert_eq!(task.attempts.len(), 2);
    let attempt2 = task.attempts[1].clone();
    assert_ne!(attempt2.id, attempt1.id);
    assert_eq!(attempt2.attempt_no, 2);
    assert_eq!(attempt2.status, AttemptStatus::Queued);
    assert_eq!(
        attempt2.restored_from_snapshot_id.as_deref(),
        Some(snapshot1.as_str())
    );
    assert_eq!(
        task.current_attempt_id.as_deref(),
        Some(attempt2.id.as_str())
    );
    assert_eq!(task.status, TaskStatus::Queued);
    assert_eq!(task.attempts[0].id, attempt1.id, "old attempt preserved");

    // The restored workspace already holds exactly the snapshot's files; the
    // attempt is still queued so nothing overwrote them.
    let ws2 = app.data_dir().join(&attempt2.workspace_path);
    assert_eq!(read_to_string(&ws2.join("sample.txt")), original_sample);
    assert_eq!(read_to_string(&ws2.join("out.txt")), original_out);
    assert_eq!(read_to_string(&ws2.join("keep.txt")), original_keep);
    quiet_ms(350).await;
    let still_queued = app.get_state(&pid).await;
    let t = task_by_title(&still_queued, "快照任务");
    assert_eq!(
        t.attempts[1].status,
        AttemptStatus::Queued,
        "paused restore must not run yet"
    );
    assert_eq!(t.attempt_count, 2);
    assert_eq!(
        event_count(&app.all_events(&pid).await, "task_started"),
        1,
        "only the original attempt started so far"
    );

    // Resume: attempt 2 runs from the restored workspace and completes.
    app.resume(&pid).await;
    let final_state = app
        .wait_state(
            &pid,
            "恢复运行完成并收敛",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].attempt_count == 2
                    && st.tasks[0].status == TaskStatus::Completed
                    && st
                        .reports
                        .iter()
                        .filter(|r| r.processed_round.is_some())
                        .count()
                        == 2
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    let task_final = task_by_title(&final_state, "快照任务");
    assert_eq!(task_final.id, task_id);
    assert_eq!(task_final.attempts.len(), 2);
    let attempt2_final = task_final
        .attempts
        .iter()
        .find(|a| a.id == attempt2.id)
        .unwrap();
    assert_eq!(attempt2_final.status, AttemptStatus::Completed);
    assert_eq!(attempt2_final.attempt_no, 2);
    assert!(attempt2_final.is_current);
    assert_eq!(
        task_final.current_attempt_id.as_deref(),
        Some(attempt2.id.as_str())
    );
    assert!(attempt2_final.snapshot_id.is_some());
    assert_ne!(
        attempt2_final.snapshot_id.as_deref(),
        Some(snapshot1.as_str())
    );
    // Both reports remain traceable; the current one is attempt 2's.
    let report2 = task_final.latest_report.clone().expect("report 2");
    assert_eq!(report2.attempt_id, attempt2.id);
    assert_ne!(report2.id, report1.id);
    assert_eq!(
        report_by_attempt(&final_state, &attempt1.id).map(|r| r.id.clone()),
        Some(report1.id)
    );
    assert!(report2.snapshot_id.is_some());
    // Workspace after attempt 2 ran: command rewrote the same values, proving
    // the restored files were usable as the starting point.
    let ws2_final = app.data_dir().join(&attempt2_final.workspace_path);
    assert_eq!(read_to_string(&ws2_final.join("out.txt")), "fresh\n");
    assert_eq!(
        read_to_string(&ws2_final.join("keep.txt")),
        "restored-marker\n"
    );
    assert_eq!(read_to_string(&ws2_final.join("sample.txt")), "base\n");
    // S1 itself is still readable and unchanged.
    let detail_again = app.snapshot_detail(&pid, &snapshot1).await;
    assert_eq!(detail_again.snapshot.id, snapshot1);
    assert_eq!(detail_again.files.len(), detail.files.len());

    // Three planner calls total: initial plan, report 1, report 2.
    assert_eq!(planner.calls(), 3);

    app.shutdown().await;
}
