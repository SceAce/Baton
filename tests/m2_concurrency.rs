//! M2 / EC-12: six controlled tasks with `max_workers = 5`.
//!
//! Verifies the 5-running/1-queued limit, exactly-once dispatch after a slot is
//! released, isolation of original material and every workspace copy, and the
//! 6 tasks / 6 reports / 6 snapshots accounting.

mod common;

use baton::types::*;
use common::*;
use std::collections::HashSet;
use std::time::Duration;

const SAMPLE: &str = "alpha\nbeta\nalpha\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_1_six_controlled_tasks_concurrency_isolation_and_reports() {
    let gate = Gate::new();
    let names = numbered_names("t", 6);
    let mut specs = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let n = i + 1;
        let body = format!(
            "printf 'task-{n}\\n' >> sample.txt; printf 'marker-{n}\\n' > marker-{n}.txt; printf 'output-{n}\\n'"
        );
        specs.push(gate.gated_spec_req(
            &format!("受控任务-{n}"),
            name,
            &body,
            vec![req("sample.txt")],
        ));
    }

    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(specs));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.max_workers = 5;
    })
    .await;

    let created = app
        .create(
            CreateReq::new("请对每个工作区副本执行受控任务并汇报结果")
                .title("M2-1 并发与隔离")
                .text("sample.txt", SAMPLE),
        )
        .await;
    let pid = created.problem_id.clone();
    assert_eq!(created.state.materials.len(), 1);
    let original_sha = created.state.materials[0].sha256.clone();
    assert_eq!(original_sha, sha256_hex(SAMPLE.as_bytes()));

    // Exactly 5 of the 6 tasks must start; the 6th waits.
    let ready = gate
        .wait_ready_count(&names, 5, Duration::from_secs(20))
        .await;
    assert_eq!(ready.len(), 5, "5 tasks must be running at once");
    let queued: Vec<String> = names
        .iter()
        .filter(|n| !ready.contains(n))
        .cloned()
        .collect();
    assert_eq!(queued.len(), 1, "exactly one task must remain queued");
    let queued_name = queued[0].clone();
    assert!(
        !gate.ready_path(&queued_name).exists(),
        "queued task {queued_name} must not have started"
    );

    let st = app
        .wait_state(
            &pid,
            "5 个任务运行中、1 个排队",
            Duration::from_secs(15),
            |st| {
                st.tasks.len() == 6
                    && st
                        .tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Running)
                        .count()
                        == 5
                    && st
                        .tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Queued)
                        .count()
                        == 1
            },
        )
        .await;

    // Accounting before any release: 5 started, none finished, no reports.
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "task_started"), 5, "{events:?}");
    assert_eq!(event_count(&events, "task_finished"), 0);
    assert_eq!(event_count(&events, "report_received"), 0);
    assert_eq!(st.reports.len(), 0);
    assert_eq!(st.snapshots.len(), 0);
    assert_eq!(st.progress.tasks_running, 5);
    assert_eq!(st.progress.tasks_queued, 1);
    for task in &st.tasks {
        assert_eq!(task.attempt_count, 1, "task {} attempts", task.title);
        assert_eq!(task.attempts.len(), 1, "task {} attempt rows", task.title);
        assert_eq!(task.attempts[0].attempt_no, 1);
        assert!(task.current_attempt_id.is_some());
    }
    // One queued attempt must be the only non-running attempt.
    let running_ids: HashSet<String> = st
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Running)
        .flat_map(|t| t.attempts.iter().map(|a| a.id.clone()))
        .collect();
    let queued_attempt = st
        .tasks
        .iter()
        .find(|t| t.status == TaskStatus::Queued)
        .and_then(|t| t.attempts.first())
        .expect("queued attempt")
        .clone();
    assert_eq!(queued_attempt.status, AttemptStatus::Queued);
    assert!(!running_ids.contains(&queued_attempt.id));

    // Original material is untouched and every running workspace holds only an
    // unmodified copy while its task is gated.
    let original_blob = app.data_dir().join("blobs").join(&original_sha);
    assert_eq!(read_bytes(&original_blob), SAMPLE.as_bytes());
    assert_eq!(file_sha256(&original_blob), original_sha);
    for task in st.tasks.iter().filter(|t| t.status == TaskStatus::Running) {
        let attempt = &task.attempts[0];
        let ws = app.data_dir().join(&attempt.workspace_path);
        let copy = ws.join("sample.txt");
        assert_eq!(
            read_to_string(&copy),
            SAMPLE,
            "workspace copy of {} must equal the original before release",
            task.title
        );
        // Only this task's workspace exists; no other task's marker leaked in.
        for other in 1..=6 {
            if task.title.ends_with(&format!("-{other}")) {
                continue;
            }
            assert!(
                !ws.join(format!("marker-{other}.txt")).exists(),
                "workspace of {} unexpectedly contains marker-{other}.txt",
                task.title
            );
        }
    }

    // Release exactly one running task; the queued 6th must start exactly once.
    let released = ready[0].clone();
    gate.release(&released);
    wait_for_file(&gate.ready_path(&queued_name), Duration::from_secs(20))
        .await
        .unwrap_or_else(|e| panic!("第 6 个任务未在释放名额后启动：{e}"));

    let st2 = app
        .wait_state(
            &pid,
            "释放一个名额后第 6 个启动",
            Duration::from_secs(15),
            |st| {
                st.tasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::Running)
                    .count()
                    == 5
                    && st
                        .tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Completed)
                        .count()
                        == 1
            },
        )
        .await;
    let events = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events, "task_started"),
        6,
        "exactly six starts expected: {events:?}"
    );
    let started_task_ids: HashSet<&str> = events_of_kind(&events, "task_started")
        .iter()
        .filter_map(|e| e.payload.get("task_id").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(started_task_ids.len(), 6, "each task starts at most once");
    for task in &st2.tasks {
        let starts = events_of_kind(&events, "task_started")
            .iter()
            .filter(|e| e.payload.get("task_id").and_then(|v| v.as_str()) == Some(task.id.as_str()))
            .count();
        assert_eq!(starts, 1, "task {} started {starts} times", task.title);
        assert_eq!(task.attempt_count, 1);
        assert_eq!(task.attempts.len(), 1);
        assert_eq!(task.attempts[0].attempt_no, 1);
    }
    let queued_task = task_by_title(
        &st2,
        &format!("受控任务-{}", queued_name.trim_start_matches("t-")),
    );
    assert_eq!(
        queued_task.status,
        TaskStatus::Running,
        "the queued task must be the one that started"
    );

    // Release everything else and wait for full completion.
    for name in &names {
        if name != &released {
            gate.release(name);
        }
    }

    let final_state = app
        .wait_state(
            &pid,
            "全部 6 个任务完成且报告被处理",
            Duration::from_secs(30),
            |st| {
                st.tasks.len() == 6
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 6
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;

    // 6 tasks / 6 reports / 6 snapshots, each attempt exactly once.
    assert_eq!(final_state.tasks.len(), 6);
    assert_eq!(final_state.reports.len(), 6);
    assert_eq!(final_state.snapshots.len(), 6);
    let mut snapshot_ids = HashSet::new();
    let mut report_ids = HashSet::new();
    for task in &final_state.tasks {
        assert_eq!(task.status, TaskStatus::Completed, "task {}", task.title);
        assert_eq!(task.attempt_count, 1);
        assert_eq!(task.attempts.len(), 1);
        let attempt = &task.attempts[0];
        assert_eq!(attempt.attempt_no, 1);
        assert_eq!(attempt.status, AttemptStatus::Completed);
        assert!(
            attempt.snapshot_id.is_some(),
            "task {} snapshot",
            task.title
        );
        assert!(snapshot_ids.insert(attempt.snapshot_id.clone().unwrap()));
        let report = task.latest_report.as_ref().expect("latest report");
        assert_eq!(report.attempt_id, attempt.id);
        assert_eq!(report.status, ReportStatus::Completed);
        assert!(!report.late);
        assert!(
            report.processed_round.is_some(),
            "report {} processed",
            report.id
        );
        assert!(report_ids.insert(report.id.clone()));
        assert!(
            report.known.iter().any(|k| k.contains("output-")),
            "report {} should carry shell stdout marker: {:?}",
            report.id,
            report.known
        );
    }
    for snapshot in &final_state.snapshots {
        assert!(snapshot.recoverable, "snapshot {} recoverable", snapshot.id);
        assert_eq!(snapshot.problem_id, pid);
        assert!(
            snapshot.file_count >= 2,
            "snapshot files: {}",
            snapshot.file_count
        );
    }

    // Original material is still byte-identical; every workspace copy contains
    // exactly its own mutation and no other task's.
    assert_eq!(read_bytes(&original_blob), SAMPLE.as_bytes());
    assert_eq!(final_state.materials.len(), 1);
    assert_eq!(final_state.materials[0].sha256, original_sha);
    for (i, name) in names.iter().enumerate() {
        let n = i + 1;
        let task = task_by_title(&final_state, &format!("受控任务-{n}"));
        let attempt = &task.attempts[0];
        let ws = app.data_dir().join(&attempt.workspace_path);
        assert_eq!(
            read_to_string(&ws.join("sample.txt")),
            format!("{SAMPLE}task-{n}\n"),
            "workspace copy for task {n} must contain only its own append"
        );
        assert_eq!(
            read_to_string(&ws.join(format!("marker-{n}.txt"))),
            format!("marker-{n}\n")
        );
        for j in 1..=6 {
            if j != n {
                assert!(
                    !ws.join(format!("marker-{j}.txt")).exists(),
                    "workspace of task {n} contains marker-{j}.txt"
                );
            }
        }
        // Snapshot content is verifiable through the public snapshot detail API.
        let snapshot_id = attempt.snapshot_id.as_ref().unwrap();
        let detail = app.snapshot_detail(&pid, snapshot_id).await;
        let file_names: Vec<String> = detail.files.iter().map(|f| f.path.clone()).collect();
        assert!(
            file_names
                .iter()
                .any(|p| p.starts_with("marker-") || p.ends_with(".txt")),
            "snapshot {snapshot_id} should contain a marker file: {file_names:?}"
        );
        assert!(
            file_names.contains(&format!("marker-{n}.txt")),
            "snapshot {snapshot_id} should contain marker-{n}.txt: {file_names:?}"
        );
        let sample_entry = detail
            .files
            .iter()
            .find(|f| f.path.ends_with("sample.txt"))
            .unwrap_or_else(|| panic!("snapshot {snapshot_id} missing sample.txt: {file_names:?}"));
        let expected_sample = format!("{SAMPLE}task-{n}\n");
        assert_eq!(
            sample_entry.sha256,
            sha256_hex(expected_sample.as_bytes()),
            "snapshot {snapshot_id} sample.txt hash"
        );
        assert_eq!(sample_entry.size as usize, expected_sample.len());
        let _ = name;
    }

    // Event accounting: no duplicate dispatch, no cancellations/interruptions.
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "task_created"), 6);
    assert_eq!(event_count(&events, "task_started"), 6);
    assert_eq!(event_count(&events, "task_finished"), 6);
    assert_eq!(event_count(&events, "snapshot_created"), 6);
    assert_eq!(event_count(&events, "report_received"), 6);
    assert_eq!(event_count(&events, "task_cancelled"), 0);
    assert_eq!(event_count(&events, "task_interrupted"), 0);
    let started_attempts: HashSet<String> = events_of_kind(&events, "task_started")
        .iter()
        .filter_map(|e| {
            e.payload
                .get("attempt_id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .collect();
    assert_eq!(started_attempts.len(), 6, "each attempt claimed once");

    println!(
        "M2-1 PASS: 6 tasks, max 5 concurrent, 6th started after release; 6 reports/snapshots; isolation verified"
    );

    app.shutdown().await;
}
