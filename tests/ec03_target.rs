//! EC-03: target correction while the model is reading the old target; a report
//! arrives during the same round. The old reply must be discarded as stale and
//! the next round must see the new target plus every pending report exactly once.

mod common;

use baton::types::*;
use common::*;
use std::time::Duration;

const OLD_TARGET: &str = "旧目标：只统计行数";
const NEW_TARGET: &str = "新目标：找出唯一标记并解释";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec03_target_update_during_round_discards_stale_reply() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();
    // Round 1: one fast task and one gated task.
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req(
            "快速任务T0",
            "printf 'T0-output\\n'",
            vec![req("sample.txt")],
        ),
        gate.gated_spec_req(
            "慢任务T1",
            "slow",
            "printf 'T1-output\\n'",
            vec![req("sample.txt")],
        ),
    ]));
    // Round 2 (in-flight while the target changes): a plan that conflicts with
    // the old target. It must never be applied.
    planner.push_gated_plan(plan_tasks_conclusion(
        vec![shell_spec_req(
            "旧目标冲突任务",
            "printf 'old-plan\\n' > old_plan_ran.txt",
            Vec::new(),
        )],
        "旧目标结论（不得出现）",
        &["旧目标事实（不得出现）"],
    ));
    // Round 3 (after the stale reply): gated so we can assert the pending inputs
    // are still intact before it commits.
    planner.push_gated_plan(plan_tasks_conclusion(
        Vec::new(),
        "新目标完成",
        &["新目标事实"],
    ));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.max_workers = 5;
    })
    .await;
    let created = app
        .create(
            CreateReq::new(OLD_TARGET)
                .title("EC-03 目标更正")
                .text("sample.txt", "alpha\nbeta\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    assert_eq!(created.state.problem.target_revision, 1);

    // T0 completes and delivers R0; T1 is still blocked. Round 2 starts, reads
    // the old target, and waits.
    gate.wait_ready("slow", Duration::from_secs(20)).await;
    let before_round2 = app
        .wait_state(
            &pid,
            "T0 完成且 R0 待处理、T1 运行中",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 2
                    && st
                        .tasks
                        .iter()
                        .any(|t| t.title == "快速任务T0" && t.status == TaskStatus::Completed)
                    && st
                        .tasks
                        .iter()
                        .any(|t| t.title == "慢任务T1" && t.status == TaskStatus::Running)
                    && st.reports.len() == 1
                    && st
                        .reports
                        .iter()
                        .any(|r| r.status == ReportStatus::Completed && r.processed_round.is_none())
            },
        )
        .await;
    let report0 = before_round2.reports[0].clone();
    planner.wait_entered(1).await;
    let ctx_old = planner.contexts()[1].clone();
    assert_eq!(
        ctx_old.target, OLD_TARGET,
        "in-flight round must have read the old target"
    );
    assert_eq!(ctx_old.target_revision, 1);
    assert_eq!(ctx_old.planning_reason, "new_reports");
    assert!(ctx_old.new_reports.iter().any(|r| r.id == report0.id));
    assert!(ctx_old.new_messages.is_empty());

    // User corrects the target while the model is still thinking.
    let patched = app.set_target(&pid, NEW_TARGET).await;
    assert_eq!(patched.problem.target, NEW_TARGET);
    assert_eq!(patched.problem.target_revision, 2);
    assert_eq!(patched.problem.status, ProblemStatus::Running);
    let target_update_msg = patched
        .messages
        .iter()
        .find(|m| m.kind == "target_update")
        .expect("target_update message");
    assert_eq!(target_update_msg.content, NEW_TARGET);
    assert_eq!(target_update_msg.processed_round, None);

    // A second report (T1) arrives while the stale round is still gated.
    gate.release("slow");
    let both_pending = app
        .wait_state(
            &pid,
            "目标更正后 T1 报告到达，两个报告均待处理",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_none())
                    && st.problem.status == ProblemStatus::Running
            },
        )
        .await;
    let report1 = both_pending
        .reports
        .iter()
        .find(|r| r.id != report0.id)
        .expect("R1")
        .clone();
    assert_eq!(
        report1.attempt_id,
        task_by_title(&both_pending, "慢任务T1").attempts[0].id
    );
    assert!(both_pending
        .messages
        .iter()
        .any(|m| m.kind == "target_update" && m.processed_round.is_none()));
    // Still only 2 planner calls: the in-flight round did not start another one.
    assert_eq!(planner.calls(), 2);

    // Let the old reply return. It captured target_revision=1, but the target is
    // now revision 2 -> it must be marked stale and never applied.
    planner.release_one();
    let events = app
        .wait_events(&pid, "round_stale", Duration::from_secs(15), |ev| {
            event_count(ev, "round_stale") == 1
        })
        .await;
    let stale_event = events_of_kind(&events, "round_stale")[0];
    assert_eq!(
        stale_event.payload.get("reason").and_then(|v| v.as_str()),
        Some("target_updated")
    );
    assert_eq!(
        stale_event
            .payload
            .get("target_revision")
            .and_then(|v| v.as_i64()),
        Some(2)
    );

    // The stale run is recorded as such; the next round starts and reads the
    // corrected state, but is gated before committing.
    planner.wait_entered(2).await;
    let after_stale = app
        .wait_state(
            &pid,
            "旧答复标记 stale 且未生效",
            Duration::from_secs(15),
            |st| {
                st.runs.iter().any(|r| r.status == "stale")
                    && st
                        .runs
                        .iter()
                        .any(|r| r.round_no == 3 && r.status == "running")
            },
        )
        .await;
    let run2 = after_stale
        .runs
        .iter()
        .find(|r| r.round_no == 2)
        .expect("round 2 run");
    assert_eq!(run2.status, "stale");
    assert_eq!(run2.error_code.as_deref(), Some("stale_target"));
    assert!(run2.finished_at.is_some());
    assert_eq!(
        stale_event.payload.get("run_id").and_then(|v| v.as_str()),
        Some(run2.id.as_str())
    );
    assert_eq!(
        after_stale.tasks.len(),
        2,
        "stale plan must not create its task"
    );
    assert!(task_by_title_opt(&after_stale, "旧目标冲突任务").is_none());
    assert!(
        !after_stale
            .state
            .claims
            .iter()
            .any(|f| f.contains("旧目标事实")),
        "stale plan facts must not be applied: {:?}",
        after_stale.state.claims
    );
    assert!(
        !after_stale
            .conclusions
            .iter()
            .any(|c| c.content.contains("旧目标结论")),
        "stale conclusion must not be stored: {:?}",
        after_stale
            .conclusions
            .iter()
            .map(|c| c.content.clone())
            .collect::<Vec<_>>()
    );
    // Both reports and the target update are still pending for the next round.
    assert!(after_stale
        .reports
        .iter()
        .all(|r| r.processed_round.is_none()));
    assert!(after_stale
        .messages
        .iter()
        .any(|m| m.kind == "target_update" && m.processed_round.is_none()));
    assert_eq!(
        planner.calls(),
        3,
        "stale reply triggered exactly one follow-up round"
    );

    // Round 3's captured context sees the new target, both reports and the
    // target update (asserted before the gated round is released).
    let contexts = planner.contexts();
    let ctx_new = contexts[2].clone();
    assert_eq!(
        ctx_new.target, NEW_TARGET,
        "new round must see the corrected target"
    );
    assert_eq!(ctx_new.target_revision, 2);
    let new_report_ids: Vec<&str> = ctx_new.new_reports.iter().map(|r| r.id.as_str()).collect();
    assert!(
        new_report_ids.contains(&report0.id.as_str())
            && new_report_ids.contains(&report1.id.as_str()),
        "both reports must be visible in the new round: {new_report_ids:?}"
    );
    assert_eq!(
        ctx_new.new_reports.len(),
        2,
        "no report may be lost or duplicated"
    );
    assert!(
        ctx_new
            .new_messages
            .iter()
            .any(|m| m.kind == "target_update" && m.content == NEW_TARGET),
        "new round must see the target update message: {:?}",
        ctx_new.new_messages
    );
    assert_eq!(ctx_new.planning_reason, "new_messages");
    assert!(!ctx_new.retry_granted);

    // Release round 3: it commits the new target state and processes both reports.
    planner.release_one();
    let final_state = app
        .wait_state(
            &pid,
            "下一轮看到新目标与全部待处理输入并完成",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.messages.iter().all(|m| m.processed_round.is_some())
                    && st.conclusions.iter().any(|c| c.content == "新目标完成")
            },
        )
        .await;

    assert_eq!(
        planner.calls(),
        3,
        "exactly three model calls: initial, stale, new target"
    );

    // Reports are processed exactly once, in round 3 only.
    for report in &final_state.reports {
        assert_eq!(
            report.processed_round,
            Some(3),
            "report {} must be processed exactly once by round 3",
            report.id
        );
        assert!(!report.late);
    }
    let msg = final_state
        .messages
        .iter()
        .find(|m| m.kind == "target_update")
        .unwrap();
    assert_eq!(msg.processed_round, Some(3));
    // New state is in effect; old state never was.
    assert_eq!(final_state.problem.target, NEW_TARGET);
    assert_eq!(final_state.problem.target_revision, 2);
    assert!(final_state.state.claims.iter().any(|f| f == "新目标事实"));
    assert!(!final_state
        .state
        .claims
        .iter()
        .any(|f| f.contains("旧目标")));
    assert_eq!(
        final_state.conclusions.last().map(|c| c.content.as_str()),
        Some("新目标完成")
    );
    assert!(!final_state
        .conclusions
        .iter()
        .any(|c| c.content.contains("旧目标结论")));

    // No old-target task, no extra attempts, no extra rounds; old plan never ran.
    assert_eq!(final_state.tasks.len(), 2);
    assert!(task_by_title_opt(&final_state, "旧目标冲突任务").is_none());
    assert_eq!(
        final_state
            .tasks
            .iter()
            .map(|t| t.attempt_count)
            .sum::<i64>(),
        2
    );
    assert_eq!(
        count_files_named(app.data_dir(), "old_plan_ran.txt"),
        0,
        "stale plan's shell command must never run"
    );
    let final_events = app.all_events(&pid).await;
    assert_eq!(event_count(&final_events, "round_started"), 3);
    assert_eq!(
        event_count(&final_events, "round_committed"),
        2,
        "rounds 1 and 3 committed"
    );
    assert_eq!(event_count(&final_events, "round_stale"), 1);
    assert_eq!(event_count(&final_events, "task_created"), 2);
    assert_eq!(event_count(&final_events, "task_started"), 2);
    assert_eq!(event_count(&final_events, "report_received"), 2);
    quiet_ms(700).await;
    let settled = app.get_state(&pid).await;
    assert_eq!(planner.calls(), 3, "no extra meaningless model rounds");
    assert_eq!(settled.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(settled.reports.len(), 2);
    assert!(settled.reports.iter().all(|r| r.processed_round == Some(3)));
    assert_eq!(settled.conclusions.len(), 1);

    app.shutdown().await;
}

/// EC-03 control: adding an independent candidate while a decision round is in
/// flight must neither cancel/stale the round nor trigger an extra model call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec03_candidate_added_during_round_does_not_cancel_or_rerun() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "快速任务",
        "printf 'quick-output\\n'",
        vec![req("sample.txt")],
    )]));
    planner.push_gated_plan(plan_tasks_conclusion(
        Vec::new(),
        "候选不打断决策",
        &["进度事实"],
    ));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("决策进行中新增候选")
                .title("EC-03 候选不打断")
                .text("sample.txt", "alpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    // Wait for the report and the gated round 2.
    let with_report = app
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
    planner.wait_entered(1).await;
    let report = with_report.reports[0].clone();
    let task = with_report.tasks[0].clone();
    let attempt = task.attempts[0].clone();
    let ctx_before = planner.contexts()[1].clone();
    assert_eq!(ctx_before.planning_reason, "new_reports");
    assert_eq!(ctx_before.new_reports.len(), 1);

    // Independent progress information arrives while the round is gated: an
    // explicit candidate event (also emitted as a candidate_detected event).
    let candidate_value = "flag{progress_only_candidate}";
    let event = CandidateEvent {
        event_id: "ec03-progress-candidate-1".into(),
        problem_id: pid.clone(),
        value: candidate_value.into(),
        task_id: Some(task.id.clone()),
        attempt_id: Some(attempt.id.clone()),
        report_id: Some(report.id.clone()),
        log_path: Some(attempt.log_path.clone()),
        line: Some(1),
        excerpt: Some("progress log while decision in flight".into()),
        material_version_ids: attempt.material_versions.clone(),
        source_kind: "event".into(),
    };
    let ingested = app
        .state
        .observer
        .ingest_candidate_event(event)
        .await
        .expect("ingest candidate event");
    assert!(ingested.created, "explicit candidate should be new");
    // Candidate is visible while the round is still in flight; round is still active.
    let during = app
        .wait_state(
            &pid,
            "候选可见且 round 2 仍在运行",
            Duration::from_secs(10),
            |st| {
                st.candidates.len() == 1
                    && st.candidates[0].value == candidate_value
                    && st.candidates[0].status == CandidateStatus::Pending
                    && st
                        .runs
                        .iter()
                        .any(|r| r.round_no == 2 && r.status == "running")
            },
        )
        .await;
    assert_eq!(
        during.problem.target_revision, 1,
        "candidate must not touch the target"
    );
    assert_eq!(during.problem.status, ProblemStatus::Running);
    let events_during = app.all_events(&pid).await;
    assert_eq!(event_count(&events_during, "candidate_detected"), 1);
    assert_eq!(event_count(&events_during, "round_stale"), 0);
    assert_eq!(event_count(&events_during, "round_discarded"), 0);

    // Let the round finish: it must commit normally.
    planner.release_one();
    let final_state = app
        .wait_state(
            &pid,
            "候选不打断决策：提交并收敛",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
                    && st.conclusions.iter().any(|c| c.content == "候选不打断决策")
            },
        )
        .await;

    let events = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events, "round_stale"),
        0,
        "candidate must not stale the round"
    );
    assert_eq!(event_count(&events, "round_discarded"), 0);
    assert_eq!(
        event_count(&events, "round_started"),
        2,
        "no extra round for the candidate"
    );
    assert_eq!(event_count(&events, "round_committed"), 2);
    assert_eq!(
        event_count(&events, "task_created"),
        1,
        "candidate must not create tasks"
    );
    assert_eq!(event_count(&events, "candidate_detected"), 1);
    assert_eq!(final_state.reports[0].processed_round, Some(2));
    assert_eq!(final_state.state.claims, vec!["进度事实".to_string()]);
    assert_eq!(final_state.conclusions.len(), 1);
    assert_eq!(final_state.candidates.len(), 1);
    assert_eq!(final_state.candidates[0].status, CandidateStatus::Pending);
    assert_eq!(final_state.candidates[0].task_ids, vec![task.id.clone()]);
    assert_eq!(
        planner.calls(),
        2,
        "candidate must not trigger an extra model call"
    );

    // Wait a little: the candidate remains a notification, not a new trigger.
    quiet_ms(800).await;
    let settled = app.get_state(&pid).await;
    assert_eq!(planner.calls(), 2);
    assert_eq!(settled.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(settled.reports[0].processed_round, Some(2));
    assert_eq!(settled.candidates.len(), 1);

    app.shutdown().await;
}

fn task_by_title_opt<'a>(st: &'a ProblemState, needle: &str) -> Option<&'a TaskView> {
    st.tasks
        .iter()
        .find(|t| t.title == needle || t.title.contains(needle))
}
