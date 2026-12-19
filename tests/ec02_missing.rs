//! EC-02: five workers hit the same missing attachment; merge, release slots,
//! wait without model calls, then re-run only the affected tasks after one
//! upload. Also checks grouping is scoped by problem and pinned hash.

mod common;

use baton::types::*;
use common::*;
use std::time::Duration;

fn all_tasks_waiting(st: &ProblemState, count: usize) -> bool {
    st.tasks.len() == count
        && st
            .tasks
            .iter()
            .all(|t| t.status == TaskStatus::WaitingMaterial)
        && st.reports.len() == count
        && st
            .reports
            .iter()
            .all(|r| r.status == ReportStatus::WaitingMaterial)
        && st.problem.status == ProblemStatus::WaitingUser
        && st
            .problem
            .waiting_reason
            .as_ref()
            .map(|w| w.code == WaitingCode::MissingMaterial)
            .unwrap_or(false)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec02_five_tasks_missing_same_material_merge_and_requeue() {
    let mut specs = Vec::new();
    for n in 1..=5 {
        let cmd = format!(
            "cat missing.txt; printf 'task-{n}-done\\n' > result-{n}.txt; printf 'output-{n}\\n'"
        );
        specs.push(shell_spec_req(
            &format!("缺件任务-{n}"),
            &cmd,
            vec![req("missing.txt")],
        ));
    }
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(specs));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.max_workers = 5;
    })
    .await;
    let created = app
        .create(CreateReq::new("五个任务都缺同一个附件").title("EC-02 缺件合并"))
        .await;
    let pid = created.problem_id.clone();
    assert_eq!(
        created.state.materials.len(),
        0,
        "no materials uploaded yet"
    );

    // All five tasks fail preparation with the same missing material.
    let waiting = app
        .wait_state(
            &pid,
            "5 个任务因缺件等待、报告合并",
            Duration::from_secs(25),
            |st| all_tasks_waiting(st, 5),
        )
        .await;

    // Five independent reports + five valid snapshots.
    assert_eq!(waiting.reports.len(), 5);
    assert_eq!(
        waiting.snapshots.len(),
        5,
        "every waiting attempt keeps a snapshot"
    );
    for snapshot in &waiting.snapshots {
        assert!(
            snapshot.recoverable,
            "snapshot {} must be recoverable",
            snapshot.id
        );
    }
    let mut report_ids = std::collections::HashSet::new();
    let mut attempt_ids = std::collections::HashSet::new();
    let mut snapshot_ids = std::collections::HashSet::new();
    for task in &waiting.tasks {
        assert_eq!(task.status, TaskStatus::WaitingMaterial);
        assert_eq!(task.attempt_count, 1);
        assert_eq!(task.attempts.len(), 1);
        assert_eq!(task.attempts[0].attempt_no, 1);
        assert_eq!(task.attempts[0].status, AttemptStatus::WaitingMaterial);
        let report = task.latest_report.as_ref().expect("waiting report");
        assert_eq!(report.status, ReportStatus::WaitingMaterial);
        assert!(!report.late);
        assert!(
            report.blockers.iter().any(|b| b.code == "missing_material"
                && b.name.as_deref() == Some("missing.txt")
                && b.sha256.is_none()),
            "blocker should describe the missing name: {:?}",
            report.blockers
        );
        assert!(
            report.snapshot_id.is_some(),
            "waiting report has a snapshot"
        );
        assert!(report_ids.insert(report.id.clone()));
        assert!(attempt_ids.insert(task.attempts[0].id.clone()));
        if let Some(sid) = &report.snapshot_id {
            assert!(snapshot_ids.insert(sid.clone()));
        }
    }
    assert_eq!(report_ids.len(), 5);
    assert_eq!(attempt_ids.len(), 5);
    assert_eq!(snapshot_ids.len(), 5);

    // The five worker slots are released and the missing prompts are merged
    // into one group listing all five tasks and reports.
    assert_eq!(waiting.progress.tasks_waiting, 5);
    assert_eq!(waiting.progress.tasks_running, 0);
    assert_eq!(waiting.progress.tasks_queued, 0);
    assert_eq!(
        app.state.store.count_running_attempts().await.unwrap(),
        0,
        "no attempt may stay running while waiting for material"
    );
    assert_eq!(
        waiting.missing_materials.len(),
        1,
        "one merged group expected"
    );
    let group = &waiting.missing_materials[0];
    assert_eq!(group.name, "missing.txt");
    assert_eq!(group.expected_sha256, None);
    assert_eq!(group.task_ids.len(), 5);
    assert_eq!(group.report_ids.len(), 5);
    let mut grouped_tasks = group.task_ids.clone();
    grouped_tasks.sort();
    let mut task_ids: Vec<String> = waiting.tasks.iter().map(|t| t.id.clone()).collect();
    task_ids.sort();
    assert_eq!(
        grouped_tasks, task_ids,
        "group must list all five affected tasks"
    );
    let mut grouped_reports = group.report_ids.clone();
    grouped_reports.sort();
    let mut all_reports: Vec<String> = waiting.reports.iter().map(|r| r.id.clone()).collect();
    all_reports.sort();
    assert_eq!(
        grouped_reports, all_reports,
        "group must list all five reports"
    );
    assert_eq!(group.task_titles.len(), 5);
    assert!(waiting
        .problem
        .waiting_reason
        .as_ref()
        .unwrap()
        .message
        .contains("补充"));

    // While waiting, the workflow must not call the model again.
    let calls_waiting = planner.calls();
    if calls_waiting != 1 {
        for (i, ctx) in planner.contexts().iter().enumerate() {
            eprintln!(
                "DEBUG call {}: reason={} new_reports={:?} tasks={:?}",
                i,
                ctx.planning_reason,
                ctx.new_reports
                    .iter()
                    .map(|r| (r.id.clone(), r.status, r.late))
                    .collect::<Vec<_>>(),
                ctx.tasks
                    .iter()
                    .map(|t| (t.title.clone(), t.status))
                    .collect::<Vec<_>>()
            );
        }
        eprintln!(
            "DEBUG runs={:?}",
            waiting
                .runs
                .iter()
                .map(|r| (r.round_no, r.status.clone(), r.error_code.clone()))
                .collect::<Vec<_>>()
        );
        eprintln!(
            "DEBUG events={:?}",
            event_kinds(&app.all_events(&pid).await)
        );
    }
    assert_eq!(calls_waiting, 1, "only the initial plan call so far");
    assert_eq!(waiting.usage.workflow_calls, 1);
    let events_waiting = app.all_events(&pid).await;
    let events_len_waiting = events_waiting.events.len();
    assert_eq!(event_count(&events_waiting, "round_started"), 1);
    assert!(event_count(&events_waiting, "waiting_material") >= 1);
    quiet_ms(900).await;
    let still_waiting = app.get_state(&pid).await;
    assert_eq!(
        planner.calls(),
        calls_waiting,
        "no planner call while waiting for material"
    );
    assert_eq!(still_waiting.usage.workflow_calls, 1);
    let events_still = app.all_events(&pid).await;
    assert_eq!(
        events_still.events.len(),
        events_len_waiting,
        "no new events while waiting"
    );
    assert_eq!(still_waiting.reports.len(), 5);
    assert_eq!(still_waiting.missing_materials.len(), 1);

    // Upload the missing attachment exactly once.
    let uploaded = app
        .upload(
            &pid,
            UploadReq::new()
                .text("missing.txt", "five workers need this\n")
                .request_id("ec02-upload-1"),
        )
        .await;
    assert_eq!(uploaded.materials.len(), 1);
    let material_id = uploaded.materials[0].id.clone();

    let done = app
        .wait_state(
            &pid,
            "补交后 5 个任务各生成新 attempt 并完成",
            Duration::from_secs(30),
            |st| {
                st.tasks.len() == 5
                    && st
                        .tasks
                        .iter()
                        .all(|t| t.status == TaskStatus::Completed && t.attempt_count == 2)
                    && st.problem.status == ProblemStatus::WaitingUser
                    && st
                        .reports
                        .iter()
                        .filter(|r| r.status == ReportStatus::Completed)
                        .count()
                        == 5
                    && st
                        .reports
                        .iter()
                        .filter(|r| r.status == ReportStatus::Completed)
                        .all(|r| r.processed_round.is_some())
            },
        )
        .await;

    // No new tasks: the same five task ids were re-attempted.
    let mut final_task_ids: Vec<String> = done.tasks.iter().map(|t| t.id.clone()).collect();
    final_task_ids.sort();
    assert_eq!(
        final_task_ids, task_ids,
        "only the five existing tasks may run"
    );
    assert_eq!(done.reports.len(), 10, "5 waiting + 5 completed reports");
    assert_eq!(
        done.snapshots.len(),
        10,
        "5 waiting + 5 completed snapshots"
    );
    assert!(
        done.missing_materials.is_empty(),
        "missing group clears after upload"
    );

    for task in &done.tasks {
        assert_eq!(
            task.attempt_count, 2,
            "task {} exactly one new attempt",
            task.title
        );
        assert_eq!(task.attempts.len(), 2);
        let first = task.attempts.iter().find(|a| a.attempt_no == 1).unwrap();
        let second = task.attempts.iter().find(|a| a.attempt_no == 2).unwrap();
        assert_eq!(first.status, AttemptStatus::WaitingMaterial);
        assert_eq!(second.status, AttemptStatus::Completed);
        assert!(second.is_current);
        assert_eq!(task.current_attempt_id.as_deref(), Some(second.id.as_str()));
        assert!(
            second.material_versions.contains(&material_id),
            "new attempt must use the uploaded material version: {:?}",
            second.material_versions
        );
        assert!(
            first.material_versions.is_empty(),
            "waiting attempt used no material: {:?}",
            first.material_versions
        );
        assert!(second.snapshot_id.is_some());
        let report2 = report_by_attempt(&done, &second.id).expect("new report");
        assert_eq!(report2.status, ReportStatus::Completed);
        assert!(!report2.late);
        assert!(
            report2
                .known
                .iter()
                .any(|k| k.contains("five workers need this")),
            "report should contain the supplied material content: {:?}",
            report2.known
        );
        assert!(report2.processed_round.is_some());
        assert_eq!(
            task.latest_report.as_ref().map(|r| r.id.as_str()),
            Some(report2.id.as_str())
        );
        let ws = app.data_dir().join(&second.workspace_path);
        assert!(
            ws.join("missing.txt").exists(),
            "new workspace has the uploaded file"
        );
        let report1 = report_by_attempt(&done, &first.id).expect("waiting report retained");
        assert_eq!(report1.status, ReportStatus::WaitingMaterial);
        assert_eq!(
            report1.processed_round,
            Some(0),
            "waiting report suppressed, never processed by a model round"
        );
    }

    // Only the necessary rounds happened, and each was driven by returned reports.
    assert!(
        planner.calls() > calls_waiting && planner.calls() <= calls_waiting + 5,
        "expected 1..=5 report-driven rounds after upload, got {}",
        planner.calls()
    );
    let contexts = planner.contexts();
    for ctx in contexts.iter().skip(1) {
        assert!(
            !ctx.new_reports.is_empty(),
            "post-upload rounds must be driven by returned reports, got reason={}",
            ctx.planning_reason
        );
        assert!(
            ctx.new_reports
                .iter()
                .any(|r| r.status == ReportStatus::Completed),
            "post-upload rounds must carry completed reports"
        );
    }
    for ctx in &contexts {
        assert!(ctx
            .new_reports
            .iter()
            .all(|r| r.status != ReportStatus::WaitingMaterial));
    }
    let events = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events, "task_created"),
        5,
        "no new tasks after upload"
    );
    assert_eq!(event_count(&events, "tasks_requeued"), 1);
    assert_eq!(event_count(&events, "task_requeued"), 5);
    assert_eq!(
        event_count(&events, "task_started"),
        10,
        "5 initial + 5 re-runs"
    );
    assert_eq!(event_count(&events, "task_finished"), 10);
    let requeued = events_of_kind(&events, "tasks_requeued");
    let requeued_task_ids = requeued[0]
        .payload
        .get("task_ids")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    assert_eq!(requeued_task_ids, 5);
    let rounds_after_upload = events
        .events
        .iter()
        .filter(|e| e.kind == "round_started")
        .skip(1)
        .filter(|e| {
            e.payload
                .get("pending_reports")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
                > 0
        })
        .count();
    assert_eq!(
        rounds_after_upload,
        planner.calls() - 1,
        "every post-upload round must be report-driven"
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec02_same_missing_name_in_different_problems_is_not_merged() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "A题缺件任务",
        "cat shared.txt; printf 'A-got-it\\n'",
        vec![req("shared.txt")],
    )]));
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "B题缺件任务",
        "cat shared.txt; printf 'B-got-it\\n'",
        vec![req("shared.txt")],
    )]));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let a = app
        .create(CreateReq::new("题目 A 缺 shared.txt").title("题目A"))
        .await;
    let b = app
        .create(CreateReq::new("题目 B 缺 shared.txt").title("题目B"))
        .await;
    let pid_a = a.problem_id.clone();
    let pid_b = b.problem_id.clone();

    let a_wait = app
        .wait_state(&pid_a, "A 等待缺件", Duration::from_secs(20), |st| {
            all_tasks_waiting(st, 1)
        })
        .await;
    let b_wait = app
        .wait_state(&pid_b, "B 等待缺件", Duration::from_secs(20), |st| {
            all_tasks_waiting(st, 1)
        })
        .await;
    assert_eq!(a_wait.missing_materials.len(), 1);
    assert_eq!(b_wait.missing_materials.len(), 1);
    let ga = &a_wait.missing_materials[0];
    let gb = &b_wait.missing_materials[0];
    assert_eq!(ga.name, "shared.txt");
    assert_eq!(gb.name, "shared.txt");
    assert_ne!(ga.key, gb.key, "group keys must include the problem id");
    assert_eq!(ga.task_ids.len(), 1);
    assert_eq!(gb.task_ids.len(), 1);
    assert_ne!(ga.task_ids[0], gb.task_ids[0]);
    assert_eq!(ga.task_ids[0], a_wait.tasks[0].id);
    assert_eq!(gb.task_ids[0], b_wait.tasks[0].id);
    assert_eq!(planner.calls(), 2, "one initial round per problem");
    quiet_ms(800).await;
    assert_eq!(planner.calls(), 2, "waiting must not call the model");

    // Upload only to problem A: only A's task is requeued.
    let a_uploaded = app
        .upload(&pid_a, UploadReq::new().text("shared.txt", "A version\n"))
        .await;
    assert_eq!(a_uploaded.materials.len(), 1);
    let a_done = app
        .wait_state(&pid_a, "A 补交后完成", Duration::from_secs(25), |st| {
            st.tasks.len() == 1
                && st.tasks[0].status == TaskStatus::Completed
                && st.tasks[0].attempt_count == 2
                && st.problem.status == ProblemStatus::WaitingUser
                && st
                    .reports
                    .iter()
                    .filter(|r| r.status == ReportStatus::Completed)
                    .all(|r| r.processed_round.is_some())
                && st.missing_materials.is_empty()
        })
        .await;
    assert!(a_done.tasks[0]
        .latest_report
        .as_ref()
        .unwrap()
        .known
        .iter()
        .any(|k| k.contains("A version")));

    // B is completely unaffected and still waits for its own copy.
    let b_after = app.get_state(&pid_b).await;
    assert_eq!(b_after.tasks.len(), 1);
    assert_eq!(b_after.tasks[0].status, TaskStatus::WaitingMaterial);
    assert_eq!(b_after.tasks[0].attempt_count, 1);
    assert_eq!(b_after.reports.len(), 1);
    assert_eq!(b_after.missing_materials.len(), 1);
    assert_eq!(
        b_after.missing_materials[0].task_ids,
        vec![b_after.tasks[0].id.clone()]
    );
    assert_eq!(b_after.missing_materials[0].report_ids.len(), 1);
    assert_eq!(
        b_after.missing_materials[0].expected_sha256, None,
        "A's upload must not satisfy B's requirement"
    );
    assert_eq!(b_after.materials.len(), 0);
    let calls_after_a = planner.calls();
    assert_eq!(calls_after_a, 3, "A's report round only");

    // Now upload to B; its task re-runs and completes, A is untouched.
    app.upload(&pid_b, UploadReq::new().text("shared.txt", "B version\n"))
        .await;
    let b_done = app
        .wait_state(&pid_b, "B 补交后完成", Duration::from_secs(25), |st| {
            st.tasks.len() == 1
                && st.tasks[0].status == TaskStatus::Completed
                && st.tasks[0].attempt_count == 2
                && st.problem.status == ProblemStatus::WaitingUser
                && st
                    .reports
                    .iter()
                    .filter(|r| r.status == ReportStatus::Completed)
                    .all(|r| r.processed_round.is_some())
                && st.missing_materials.is_empty()
        })
        .await;
    assert!(b_done.tasks[0]
        .latest_report
        .as_ref()
        .unwrap()
        .known
        .iter()
        .any(|k| k.contains("B version")));
    assert_eq!(planner.calls(), 4, "B's report round only");
    // A stays at attempt_count 2 (B's upload did not touch A).
    let a_final = app.get_state(&pid_a).await;
    assert_eq!(a_final.tasks[0].attempt_count, 2);
    assert_eq!(a_final.tasks[0].status, TaskStatus::Completed);

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec02_pinned_different_versions_are_separate_groups() {
    let sha_a = sha256_hex(b"version-A\n");
    let sha_b = sha256_hex(b"version-B\n");
    assert_ne!(sha_a, sha_b);

    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req(
            "需要 A 版本的任务",
            "cat need.txt; printf 'A-got-it\\n'",
            vec![req_sha("need.txt", &sha_a)],
        ),
        shell_spec_req(
            "需要 B 版本的任务",
            "cat need.txt; printf 'B-got-it\\n'",
            vec![req_sha("need.txt", &sha_b)],
        ),
    ]));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(CreateReq::new("两个任务固定不同附件版本").title("EC-02 pinned 版本"))
        .await;
    let pid = created.problem_id.clone();

    let waiting = app
        .wait_state(
            &pid,
            "两个固定版本缺件分组",
            Duration::from_secs(25),
            |st| all_tasks_waiting(st, 2) && st.missing_materials.len() == 2,
        )
        .await;
    let task_a = task_by_title(&waiting, "需要 A 版本的任务").clone();
    let task_b = task_by_title(&waiting, "需要 B 版本的任务").clone();
    let group_a = waiting
        .missing_materials
        .iter()
        .find(|g| g.expected_sha256.as_deref() == Some(sha_a.as_str()))
        .expect("group pinned to A hash");
    let group_b = waiting
        .missing_materials
        .iter()
        .find(|g| g.expected_sha256.as_deref() == Some(sha_b.as_str()))
        .expect("group pinned to B hash");
    assert_ne!(
        group_a.key, group_b.key,
        "different pinned sha must not merge"
    );
    assert_eq!(group_a.name, "need.txt");
    assert_eq!(group_b.name, "need.txt");
    assert_eq!(group_a.task_ids, vec![task_a.id.clone()]);
    assert_eq!(group_b.task_ids, vec![task_b.id.clone()]);
    assert_eq!(group_a.report_ids.len(), 1);
    assert_eq!(group_b.report_ids.len(), 1);
    assert!(group_a.message.contains("need.txt"));
    assert_eq!(planner.calls(), 1);
    quiet_ms(700).await;
    assert_eq!(
        planner.calls(),
        1,
        "waiting for pinned versions must not call the model"
    );

    // Supply version A only: only task A gets a new attempt.
    let uploaded_a = app
        .upload(&pid, UploadReq::new().text("need.txt", "version-A\n"))
        .await;
    let material_a = uploaded_a.materials[0].id.clone();
    assert_eq!(uploaded_a.materials[0].sha256, sha_a);

    let after_a = app
        .wait_state(
            &pid,
            "补交 A 版本后仅 A 重跑完成",
            Duration::from_secs(25),
            |st| {
                let ta = task_by_title(st, "需要 A 版本的任务");
                let tb = task_by_title(st, "需要 B 版本的任务");
                ta.status == TaskStatus::Completed
                    && ta.attempt_count == 2
                    && tb.status == TaskStatus::WaitingMaterial
                    && tb.attempt_count == 1
                    && st.missing_materials.len() == 1
                    && st
                        .reports
                        .iter()
                        .filter(|r| r.status == ReportStatus::Completed)
                        .all(|r| r.processed_round.is_some())
            },
        )
        .await;
    let ta = task_by_title(&after_a, "需要 A 版本的任务");
    assert_eq!(ta.id, task_a.id);
    assert_eq!(ta.attempt_count, 2);
    let ta_second = ta.attempts.iter().find(|a| a.attempt_no == 2).unwrap();
    assert_eq!(ta_second.status, AttemptStatus::Completed);
    assert!(ta_second.material_versions.contains(&material_a));
    let ra = ta.latest_report.as_ref().unwrap();
    assert!(ra.known.iter().any(|k| k.contains("version-A")));
    assert!(ra.processed_round.is_some());
    let tb = task_by_title(&after_a, "需要 B 版本的任务");
    assert_eq!(tb.status, TaskStatus::WaitingMaterial);
    assert_eq!(tb.attempt_count, 1);
    assert_eq!(tb.id, task_b.id);
    let remaining = &after_a.missing_materials[0];
    assert_eq!(remaining.expected_sha256.as_deref(), Some(sha_b.as_str()));
    assert_eq!(remaining.task_ids, vec![task_b.id.clone()]);
    // Version A exists but does not satisfy the pinned B requirement.
    assert_eq!(remaining.current_versions.len(), 1);
    assert_eq!(remaining.current_versions[0].sha256, sha_a);
    assert_eq!(remaining.current_versions[0].material_id, material_a);

    // Supply version B: only task B gets a new attempt; task A stays at 2.
    let uploaded_b = app
        .upload(&pid, UploadReq::new().text("need.txt", "version-B\n"))
        .await;
    let material_b = uploaded_b.materials[1].id.clone();
    assert_eq!(uploaded_b.materials[1].sha256, sha_b);
    assert_eq!(uploaded_b.materials[1].version_no, 2);
    assert_eq!(
        uploaded_b.materials[0].sha256, sha_a,
        "old version is preserved"
    );
    assert_eq!(uploaded_b.materials[0].version_no, 1);

    let done = app
        .wait_state(
            &pid,
            "补交 B 版本后两个任务均完成",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.missing_materials.is_empty()
                    && st
                        .reports
                        .iter()
                        .filter(|r| r.status == ReportStatus::Completed)
                        .all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    let ta_final = task_by_title(&done, "需要 A 版本的任务");
    let tb_final = task_by_title(&done, "需要 B 版本的任务");
    assert_eq!(
        ta_final.attempt_count, 2,
        "task A must not re-run for version B"
    );
    assert_eq!(
        tb_final.attempt_count, 2,
        "task B runs once after its version arrives"
    );
    let tb_second = tb_final
        .attempts
        .iter()
        .find(|a| a.attempt_no == 2)
        .unwrap();
    assert!(tb_second.material_versions.contains(&material_b));
    let rb = tb_final.latest_report.as_ref().unwrap();
    assert!(rb.known.iter().any(|k| k.contains("version-B")));
    assert!(rb.processed_round.is_some());
    assert_eq!(done.tasks.len(), 2, "no new tasks were created");
    // Both material versions remain available; reports stay traceable.
    assert_eq!(done.materials.len(), 2);
    assert_eq!(done.reports.len(), 4, "2 waiting + 2 completed");
    assert_eq!(done.snapshots.len(), 4);
    // Planner: initial + one report-driven round per version.
    assert_eq!(planner.calls(), 3, "one round per supplied version");
    let contexts = planner.contexts();
    assert!(contexts[1]
        .new_reports
        .iter()
        .all(|r| r.task_id == task_a.id));
    assert!(contexts[2]
        .new_reports
        .iter()
        .all(|r| r.task_id == task_b.id));

    app.shutdown().await;
}
