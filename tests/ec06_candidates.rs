//! EC-06 acceptance tests: Observer candidates, replay idempotency, human
//! exclusion, reconnect catch-up, example-text candidates and material-version
//! separation.
//!
//! Every test is offline. Candidate events are either produced by real report
//! scanning (Observer loop) or replayed directly through
//! `AppState::observer.ingest_candidate_event`, which is the same entry point
//! the M1 demo and the Observer service use. The only HTTP endpoints exercised
//! are the documented problem/state/events/SSE/candidate-decision routes.

mod common;

use baton::types::*;
use common::*;
use std::time::Duration;

/// Wait until the Observer loop has no pending report left to scan. The
/// Observer marks a report processed only after all of its detections were
/// ingested, so this is a deterministic "scan finished" barrier.
async fn drain_observer(app: &TestApp, label: &str) {
    wait_until_ok(label, Duration::from_secs(20), || async {
        match app.state.store.list_observer_pending_reports(100).await {
            Ok(rows) => rows.is_empty(),
            Err(_) => false,
        }
    })
    .await;
}

fn candidates_with_value<'a>(st: &'a ProblemState, value: &str) -> Vec<&'a CandidateView> {
    st.candidates.iter().filter(|c| c.value == value).collect()
}

fn event_value(event: &EventView) -> Option<&str> {
    event.payload.get("value").and_then(|v| v.as_str())
}

fn events_with_value<'a>(
    events: &'a EventsResponse,
    kind: &str,
    value: &str,
) -> Vec<&'a EventView> {
    events
        .events
        .iter()
        .filter(|e| e.kind == kind && event_value(e) == Some(value))
        .collect()
}

/// EC-06: explicit CandidateEvent replay and cross-task source merging.
///
/// * Real problem/task/attempt/report/material ids are used for the events.
/// * The same `event_id` replayed again produces no second candidate and no
///   second `candidate_detected` alert.
/// * A different `event_id` with the same value + same material version merges
///   into the existing candidate and keeps every source (task, attempt, report,
///   log path/line, excerpt and material version).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec06_explicit_candidate_replay_is_idempotent_and_merges_sources() {
    let value = "flag{explicit_shared_candidate}";
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req(
            "候选来源任务一",
            "printf 'source one plain output\\n'",
            vec![req("sample.txt")],
        ),
        shell_spec_req(
            "候选来源任务二",
            "printf 'source two plain output\\n'",
            vec![req("sample.txt")],
        ),
    ]));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("显式候选事件重复回放与来源合并")
                .title("EC-06 显式候选回放")
                .text("sample.txt", "alpha\nbeta\nalpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    app.wait_state(
        &pid,
        "两个来源任务完成且报告可查",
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
    // Let the Observer finish scanning the (candidate-free) plain outputs so
    // any later candidate can only come from the explicit events below.
    drain_observer(&app, "初始报告扫描完成").await;
    let base_state = app.get_state(&pid).await;
    assert!(
        base_state.candidates.is_empty(),
        "plain task output must not produce candidates: {:?}",
        base_state.candidates
    );
    assert_eq!(
        event_count(&app.all_events(&pid).await, "candidate_detected"),
        0
    );

    // EC-06 reproduction: Workflow is paused while the same candidate event is
    // replayed. The Observer must still surface candidates independently, and a
    // candidate must never resume the paused Workflow.
    let paused = app.pause(&pid).await;
    assert_eq!(paused.problem.status, ProblemStatus::Paused);
    let planner_calls_before = planner.calls();

    let task1 = task_by_title(&base_state, "候选来源任务一").clone();
    let task2 = task_by_title(&base_state, "候选来源任务二").clone();
    let rep1 = reports_for_task(&base_state, &task1.id)
        .into_iter()
        .next()
        .expect("task1 report")
        .clone();
    let rep2 = reports_for_task(&base_state, &task2.id)
        .into_iter()
        .next()
        .expect("task2 report")
        .clone();
    let att1 = task1.attempts[0].clone();
    let att2 = task2.attempts[0].clone();
    let material = base_state
        .materials
        .iter()
        .find(|m| m.filename == "sample.txt")
        .expect("sample.txt material")
        .clone();
    assert_eq!(material.version_no, 1);
    assert_eq!(att1.material_versions, vec![material.id.clone()]);
    assert_eq!(att2.material_versions, vec![material.id.clone()]);

    let event_a = CandidateEvent {
        event_id: "ec06-explicit-replay-a".into(),
        problem_id: pid.clone(),
        value: value.into(),
        task_id: Some(task1.id.clone()),
        attempt_id: Some(att1.id.clone()),
        report_id: Some(rep1.id.clone()),
        log_path: Some(att1.log_path.clone()),
        line: Some(1),
        excerpt: Some("explicit source from task one".into()),
        material_version_ids: vec![material.id.clone()],
        source_kind: "event".into(),
    };
    let out_a = app
        .state
        .observer
        .ingest_candidate_event(event_a.clone())
        .await
        .expect("ingest explicit candidate event A");
    assert!(
        out_a.created,
        "first explicit event must create the candidate"
    );
    assert!(!out_a.merged_source);
    assert!(!out_a.skipped_replay);
    let candidate_id = out_a.candidate_id.clone();

    // Same event_id replayed: no new candidate, no new alert.
    let replay_a = app
        .state
        .observer
        .ingest_candidate_event(event_a.clone())
        .await
        .expect("replay explicit event A");
    assert!(replay_a.skipped_replay, "same event_id must be a replay");
    assert!(!replay_a.created);
    assert_eq!(replay_a.candidate_id, candidate_id);

    let after_a = app.get_state(&pid).await;
    assert_eq!(
        after_a.candidates.len(),
        1,
        "replay must not duplicate the candidate"
    );
    let cand_a = after_a.candidates[0].clone();
    assert_eq!(cand_a.id, candidate_id);
    assert_eq!(cand_a.value, value);
    assert_eq!(cand_a.status, CandidateStatus::Pending);
    assert_eq!(cand_a.problem_id, pid);
    assert_eq!(cand_a.material_versions, vec![material.id.clone()]);
    assert_eq!(cand_a.material_version_nos, vec![1]);
    assert_eq!(cand_a.sources.len(), 1, "replay must not add a source");
    assert_eq!(cand_a.task_ids, vec![task1.id.clone()]);
    assert_eq!(cand_a.report_ids, vec![rep1.id.clone()]);
    let events_a = app.all_events(&pid).await;
    assert_eq!(event_count(&events_a, "candidate_detected"), 1);
    assert_eq!(event_count(&events_a, "candidate_updated"), 0);
    let detected_a = events_of_kind(&events_a, "candidate_detected");
    assert_eq!(
        detected_a[0]
            .payload
            .get("candidate_id")
            .and_then(|v| v.as_str()),
        Some(candidate_id.as_str())
    );
    assert_eq!(event_value(detected_a[0]), Some(value));
    assert_eq!(
        detected_a[0]
            .payload
            .get("material_versions")
            .and_then(|v| v.as_array()),
        Some(&vec![serde_json::Value::String(material.id.clone())])
    );
    assert_eq!(
        detected_a[0]
            .payload
            .get("task_ids")
            .and_then(|v| v.as_array()),
        Some(&vec![serde_json::Value::String(task1.id.clone())])
    );
    assert_eq!(
        detected_a[0]
            .payload
            .get("report_ids")
            .and_then(|v| v.as_array()),
        Some(&vec![serde_json::Value::String(rep1.id.clone())])
    );
    assert_eq!(
        detected_a[0]
            .payload
            .get("log_path")
            .and_then(|v| v.as_str()),
        Some(att1.log_path.as_str())
    );
    assert_eq!(
        detected_a[0]
            .payload
            .get("log_line")
            .and_then(|v| v.as_u64()),
        Some(1)
    );

    // A different event_id with the same value + material version: merge into
    // the same candidate, retaining both sources.
    let event_b = CandidateEvent {
        event_id: "ec06-explicit-replay-b".into(),
        problem_id: pid.clone(),
        value: value.into(),
        task_id: Some(task2.id.clone()),
        attempt_id: Some(att2.id.clone()),
        report_id: Some(rep2.id.clone()),
        log_path: Some(att2.log_path.clone()),
        line: Some(1),
        excerpt: Some("explicit source from task two".into()),
        material_version_ids: vec![material.id.clone()],
        source_kind: "event".into(),
    };
    let out_b = app
        .state
        .observer
        .ingest_candidate_event(event_b.clone())
        .await
        .expect("ingest explicit candidate event B");
    assert!(!out_b.created, "same value+version must merge, not create");
    assert!(out_b.merged_source, "new task/report source must be merged");
    assert!(!out_b.skipped_replay);
    assert_eq!(out_b.candidate_id, candidate_id);

    // Replaying B again changes nothing.
    let replay_b = app
        .state
        .observer
        .ingest_candidate_event(event_b.clone())
        .await
        .expect("replay explicit event B");
    assert!(replay_b.skipped_replay);
    assert!(!replay_b.merged_source);

    let merged = app.get_state(&pid).await;
    assert_eq!(
        merged.candidates.len(),
        1,
        "same value+version is one candidate"
    );
    let cand = merged.candidates[0].clone();
    assert_eq!(cand.id, candidate_id);
    assert_eq!(cand.status, CandidateStatus::Pending);
    assert_eq!(cand.material_versions, vec![material.id.clone()]);
    assert_eq!(cand.material_version_nos, vec![1]);
    assert!(
        !cand.stale_material,
        "material is still the current version"
    );
    let mut expected_tasks = vec![task1.id.clone(), task2.id.clone()];
    expected_tasks.sort();
    let mut expected_reports = vec![rep1.id.clone(), rep2.id.clone()];
    expected_reports.sort();
    assert_eq!(cand.task_ids, expected_tasks, "both task sources retained");
    assert_eq!(
        cand.report_ids, expected_reports,
        "both report sources retained"
    );
    assert_eq!(
        cand.sources.len(),
        2,
        "all sources retained: {:?}",
        cand.sources
    );

    let source1 = cand
        .sources
        .iter()
        .find(|s| s.task_id.as_deref() == Some(task1.id.as_str()))
        .expect("source from task one");
    assert_eq!(source1.attempt_id.as_deref(), Some(att1.id.as_str()));
    assert_eq!(source1.report_id.as_deref(), Some(rep1.id.as_str()));
    assert_eq!(source1.log_path.as_deref(), Some(att1.log_path.as_str()));
    assert_eq!(source1.line, Some(1));
    assert_eq!(
        source1.excerpt.as_deref(),
        Some("explicit source from task one")
    );
    assert_eq!(source1.source_kind, "event");
    let source2 = cand
        .sources
        .iter()
        .find(|s| s.task_id.as_deref() == Some(task2.id.as_str()))
        .expect("source from task two");
    assert_eq!(source2.attempt_id.as_deref(), Some(att2.id.as_str()));
    assert_eq!(source2.report_id.as_deref(), Some(rep2.id.as_str()));
    assert_eq!(source2.log_path.as_deref(), Some(att2.log_path.as_str()));
    assert_eq!(source2.line, Some(1));
    assert_eq!(
        source2.excerpt.as_deref(),
        Some("explicit source from task two")
    );
    // Top-level convenience location/excerpt comes from the first log source.
    assert_eq!(cand.log_path.as_deref(), Some(att1.log_path.as_str()));
    assert_eq!(cand.log_line, Some(1));
    assert_eq!(
        cand.excerpt.as_deref(),
        Some("explicit source from task one")
    );

    // Alerts: one candidate_detected, one candidate_updated with both sources.
    let events = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events, "candidate_detected"),
        1,
        "only one alert for the candidate"
    );
    assert_eq!(event_count(&events, "candidate_updated"), 1);
    let updates = events_of_kind(&events, "candidate_updated");
    assert_eq!(
        updates[0]
            .payload
            .get("candidate_id")
            .and_then(|v| v.as_str()),
        Some(candidate_id.as_str())
    );
    assert_eq!(
        updates[0]
            .payload
            .get("source_count")
            .and_then(|v| v.as_u64()),
        Some(2)
    );
    assert_eq!(
        updates[0]
            .payload
            .get("task_ids")
            .and_then(|v| v.as_array()),
        Some(
            &expected_tasks
                .iter()
                .map(|id| serde_json::Value::String(id.clone()))
                .collect::<Vec<_>>()
        )
    );
    assert_eq!(
        updates[0]
            .payload
            .get("report_ids")
            .and_then(|v| v.as_array()),
        Some(
            &expected_reports
                .iter()
                .map(|id| serde_json::Value::String(id.clone()))
                .collect::<Vec<_>>()
        )
    );

    // Candidates never confirm or solve anything on their own, never create
    // tasks and never resume a paused Workflow.
    assert_eq!(
        merged.problem.status,
        ProblemStatus::Paused,
        "candidate events must not resume the paused Workflow"
    );
    assert_ne!(merged.problem.status, ProblemStatus::Completed);
    assert_ne!(merged.problem.status, ProblemStatus::Ended);
    assert_eq!(merged.problem.outcome, None);
    assert_eq!(
        merged.tasks.len(),
        2,
        "candidates must not dispatch new tasks"
    );
    assert_eq!(
        planner.calls(),
        planner_calls_before,
        "ingesting/replaying candidates must not call the planner"
    );
    assert_eq!(event_count(&events, "task_created"), 2);
    assert_eq!(
        event_count(&events, "round_started"),
        2,
        "only initial + report round ran"
    );

    app.shutdown().await;
}

/// EC-06: human exclusion is respected across rescans, replays and restarts;
/// a new candidate produced while "disconnected" is recovered from the saved
/// cursor (state + `/events?after=` + SSE `after`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec06_excluded_candidate_stays_excluded_and_new_candidate_is_recovered() {
    let excluded_value = "flag{excluded_by_human}";
    let reconnected_value = "flag{reconnected_candidate}";
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "误报候选任务",
        &flag_shell_command(excluded_value),
        vec![req("sample.txt")],
    )]));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("排除候选后断线补回新候选")
                .title("EC-06 排除与断线补回")
                .text("sample.txt", "alpha\nbeta\nalpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    // The shell output contains a flag-like token; the Observer scans the
    // report/attempt log and surfaces it as pending for a human.
    app.wait_state(
        &pid,
        "误报候选出现且题目等待人工",
        Duration::from_secs(25),
        |st| {
            st.problem.status == ProblemStatus::WaitingUser
                && st.tasks.len() == 1
                && st.tasks[0].status == TaskStatus::Completed
                && st.reports.len() == 1
                && candidate_by_value(st, excluded_value).is_some()
        },
    )
    .await;
    drain_observer(&app, "误报候选报告扫描完成").await;
    let st = app.get_state(&pid).await;
    let candidate_a = candidate_by_value(&st, excluded_value)
        .expect("flag candidate from report scan")
        .clone();
    assert_eq!(
        candidate_a.status,
        CandidateStatus::Pending,
        "example candidate needs a human"
    );
    assert_eq!(candidate_a.problem_id, pid);
    assert!(candidate_a.decided_at.is_none());
    assert!(candidate_a.decision_note.is_none());
    // Sources record task/report/material version and log/report location.
    let task = st.tasks[0].clone();
    let attempt = task.attempts[0].clone();
    let report = st
        .reports
        .iter()
        .find(|r| r.task_id == task.id)
        .expect("report")
        .clone();
    let material = st
        .materials
        .iter()
        .find(|m| m.filename == "sample.txt")
        .expect("material")
        .clone();
    assert_eq!(candidate_a.material_versions, vec![material.id.clone()]);
    assert_eq!(candidate_a.material_version_nos, vec![material.version_no]);
    assert_eq!(candidate_a.task_ids, vec![task.id.clone()]);
    assert_eq!(candidate_a.report_ids, vec![report.id.clone()]);
    assert!(
        candidate_a
            .sources
            .iter()
            .any(|s| s.log_path.is_some() && s.line.is_some()),
        "source must keep the attempt log position: {:?}",
        candidate_a.sources
    );
    assert!(
        candidate_a.sources.iter().any(|s| s.source_kind == "report"
            && s.excerpt
                .as_deref()
                .is_some_and(|e| e.contains(excluded_value))),
        "source must keep report text location/excerpt: {:?}",
        candidate_a.sources
    );

    let events_before = app.all_events(&pid).await;
    let detected_baseline = event_count(&events_before, "candidate_detected");
    let updated_baseline = event_count(&events_before, "candidate_updated");
    let sources_baseline = candidate_a.sources.len();
    assert_eq!(detected_baseline, 1, "a flag candidate alerts once");
    assert!(
        updated_baseline >= 1,
        "same report log+text sources merge into one candidate"
    );

    // Human excludes the candidate: state persists status and note.
    let excluded_state = app
        .candidate_decision(&pid, &candidate_a.id, "exclude", Some("人工复核：示例误报"))
        .await;
    let cand_excluded = candidate_by_value(&excluded_state, excluded_value)
        .expect("excluded candidate still queryable")
        .clone();
    assert_eq!(cand_excluded.status, CandidateStatus::Excluded);
    assert_eq!(
        cand_excluded.decision_note.as_deref(),
        Some("人工复核：示例误报")
    );
    assert!(cand_excluded.decided_at.is_some());
    assert_eq!(cand_excluded.id, candidate_a.id);
    assert_eq!(cand_excluded.sources.len(), sources_baseline);
    assert_ne!(excluded_state.problem.status, ProblemStatus::Completed);
    assert_eq!(
        excluded_state.problem.outcome, None,
        "exclusion is not solving the problem"
    );
    let events_after_exclude = app.all_events(&pid).await;
    assert_eq!(event_count(&events_after_exclude, "candidate_excluded"), 1);
    assert_eq!(
        event_count(&events_after_exclude, "candidate_detected"),
        detected_baseline
    );
    assert_eq!(
        event_count(&events_after_exclude, "candidate_updated"),
        updated_baseline
    );
    assert_eq!(event_count(&events_after_exclude, "candidate_confirmed"), 0);

    // 1) Replay the same candidate with the same source (new event id, same
    //    task/attempt/report/log position): no merge, no alert, still excluded.
    let report_source = candidate_a
        .sources
        .iter()
        .find(|s| s.source_kind == "report")
        .expect("report text source")
        .clone();
    let same_source_event = CandidateEvent {
        event_id: "ec06-excluded-same-source".into(),
        problem_id: pid.clone(),
        value: excluded_value.into(),
        task_id: report_source.task_id.clone(),
        attempt_id: report_source.attempt_id.clone(),
        report_id: report_source.report_id.clone(),
        log_path: report_source.log_path.clone(),
        line: report_source.line,
        excerpt: Some("同一来源的重复回放".into()),
        material_version_ids: vec![material.id.clone()],
        source_kind: "report".into(),
    };
    let same_out = app
        .state
        .observer
        .ingest_candidate_event(same_source_event.clone())
        .await
        .expect("ingest same-source event");
    assert!(!same_out.created);
    assert!(
        !same_out.merged_source,
        "same source must not be duplicated"
    );
    assert!(!same_out.skipped_replay);
    let same_replay = app
        .state
        .observer
        .ingest_candidate_event(same_source_event)
        .await
        .expect("replay same-source event");
    assert!(same_replay.skipped_replay);

    // 2) Same candidate arrives from a *new* source after exclusion: the source
    //    is retained silently, status stays excluded and no alert is emitted.
    let new_source_event = CandidateEvent {
        event_id: "ec06-excluded-new-source".into(),
        problem_id: pid.clone(),
        value: excluded_value.into(),
        task_id: Some(task.id.clone()),
        attempt_id: Some(attempt.id.clone()),
        report_id: Some(report.id.clone()),
        log_path: Some("problems/manual-review.log".into()),
        line: Some(42),
        excerpt: Some("人工复核后同一候选再次出现".into()),
        material_version_ids: vec![material.id.clone()],
        source_kind: "event".into(),
    };
    let new_source_out = app
        .state
        .observer
        .ingest_candidate_event(new_source_event.clone())
        .await
        .expect("ingest excluded candidate from new source");
    assert!(
        !new_source_out.created,
        "excluded candidate must stay a single record"
    );
    assert!(new_source_out.merged_source, "the new source is retained");
    assert!(!new_source_out.skipped_replay);
    let new_source_replay = app
        .state
        .observer
        .ingest_candidate_event(new_source_event)
        .await
        .expect("replay new-source event");
    assert!(new_source_replay.skipped_replay);
    let sources_after_silent = sources_baseline + 1;

    let after_silent = app.get_state(&pid).await;
    let excluded_after_silent = candidate_by_value(&after_silent, excluded_value)
        .expect("candidate")
        .clone();
    assert_eq!(
        excluded_after_silent.status,
        CandidateStatus::Excluded,
        "new sources must not flip an excluded candidate back to pending"
    );
    assert_eq!(excluded_after_silent.sources.len(), sources_after_silent);
    let events_after_silent = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events_after_silent, "candidate_detected"),
        detected_baseline,
        "excluded candidate must not alert again"
    );
    assert_eq!(
        event_count(&events_after_silent, "candidate_updated"),
        updated_baseline,
        "silent source retention must not emit an update alert"
    );
    assert_eq!(event_count(&events_after_silent, "candidate_excluded"), 1);

    // 3) Re-scan the same report: reset the Observer processed flag, let the
    //    Observer scan it again, and verify every detection is a no-op replay.
    app.state
        .store
        .set_report_observer_processed(&report.id)
        .await
        .expect("reset observer processed flag");
    let scan_stats = app
        .state
        .observer
        .process_pending()
        .await
        .expect("rescan report through Observer");
    if scan_stats.reports_scanned > 0 {
        assert_eq!(
            scan_stats.new_candidates, 0,
            "rescan must not create candidates"
        );
        assert_eq!(scan_stats.merged_sources, 0, "rescan must not add sources");
        assert!(
            scan_stats.skipped_replays > 0,
            "rescan must recognise the already-ingested detection events: {scan_stats:?}"
        );
    }
    drain_observer(&app, "重扫报告完成").await;
    let rescan_state = app.get_state(&pid).await;
    let after_rescan = candidate_by_value(&rescan_state, excluded_value)
        .expect("candidate")
        .clone();
    assert_eq!(after_rescan.status, CandidateStatus::Excluded);
    assert_eq!(after_rescan.sources.len(), sources_after_silent);
    let events_after_rescan = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events_after_rescan, "candidate_detected"),
        detected_baseline
    );
    assert_eq!(
        event_count(&events_after_rescan, "candidate_updated"),
        updated_baseline
    );
    assert_eq!(event_count(&events_after_rescan, "candidate_excluded"), 1);

    // 4) Disconnect: remember the cursor, then a *new* candidate appears while
    //    nobody is listening.
    let cursor = events_after_rescan.last_seq;
    assert!(cursor > 0, "events were emitted before the disconnect");
    let new_candidate_event = CandidateEvent {
        event_id: "ec06-disconnect-new-candidate".into(),
        problem_id: pid.clone(),
        value: reconnected_value.into(),
        task_id: Some(task.id.clone()),
        attempt_id: Some(attempt.id.clone()),
        report_id: Some(report.id.clone()),
        log_path: Some(attempt.log_path.clone()),
        line: Some(1),
        excerpt: Some("断线期间产生的另一候选".into()),
        material_version_ids: vec![material.id.clone()],
        source_kind: "event".into(),
    };
    let new_out = app
        .state
        .observer
        .ingest_candidate_event(new_candidate_event)
        .await
        .expect("ingest candidate produced during disconnect");
    assert!(new_out.created, "a new candidate value must be created");
    assert!(!new_out.merged_source);
    assert!(!new_out.skipped_replay);

    // Reopen the page: reload state, then fetch everything after the cursor.
    let reopened = app.get_state(&pid).await;
    let old_after = candidate_by_value(&reopened, excluded_value)
        .expect("excluded candidate after reopen")
        .clone();
    assert_eq!(
        old_after.status,
        CandidateStatus::Excluded,
        "exclusion persisted"
    );
    assert_eq!(
        old_after.decision_note.as_deref(),
        Some("人工复核：示例误报")
    );
    assert_eq!(old_after.sources.len(), sources_after_silent);
    let new_after = candidate_by_value(&reopened, reconnected_value)
        .expect("new candidate recovered from state")
        .clone();
    assert_eq!(new_after.id, new_out.candidate_id);
    assert_eq!(
        new_after.status,
        CandidateStatus::Pending,
        "new candidate is pending, not auto-confirmed"
    );
    assert_eq!(new_after.sources.len(), 1);
    assert_eq!(new_after.task_ids, vec![task.id.clone()]);
    assert_eq!(new_after.report_ids, vec![report.id.clone()]);
    assert_eq!(new_after.material_versions, vec![material.id.clone()]);
    assert_eq!(new_after.material_version_nos, vec![material.version_no]);
    assert_eq!(
        new_after.log_path.as_deref(),
        Some(attempt.log_path.as_str())
    );
    assert_eq!(new_after.log_line, Some(1));
    assert_eq!(new_after.excerpt.as_deref(), Some("断线期间产生的另一候选"));
    assert_ne!(reopened.problem.status, ProblemStatus::Completed);
    assert_eq!(reopened.problem.outcome, None);
    assert_eq!(
        reopened.tasks.len(),
        1,
        "candidate never auto-creates tasks"
    );

    let missed = app.events(&pid, cursor).await;
    assert!(missed.events.iter().all(|e| e.seq > cursor));
    let missed_detected = events_of_kind(&missed, "candidate_detected");
    assert_eq!(
        missed_detected.len(),
        1,
        "exactly the new candidate is replayed: {:?}",
        missed.events
    );
    assert_eq!(event_value(missed_detected[0]), Some(reconnected_value));
    assert_eq!(
        missed_detected[0]
            .payload
            .get("candidate_id")
            .and_then(|v| v.as_str()),
        Some(new_after.id.as_str())
    );
    assert!(
        missed
            .events
            .iter()
            .all(|e| event_value(e) != Some(excluded_value)),
        "an excluded candidate must never be re-announced after the cursor"
    );
    assert_eq!(missed.last_seq, reopened.last_event_seq);

    // SSE `after` catch-up returns the missed alert too.
    let mut sse = SseClient::connect(&app, &pid, cursor).await;
    let seen = sse
        .collect_until(
            "断线期间的新候选提醒",
            Duration::from_secs(10),
            |event| {
                let data = event.json();
                data.get("type").and_then(|v| v.as_str()) == Some("candidate_detected")
                    && data
                        .get("payload")
                        .and_then(|p| p.get("value"))
                        .and_then(|v| v.as_str())
                        == Some(reconnected_value)
            },
        )
        .await;
    let hit = seen
        .iter()
        .find(|e| {
            let data = e.json();
            data.get("type").and_then(|v| v.as_str()) == Some("candidate_detected")
                && data
                    .get("payload")
                    .and_then(|p| p.get("value"))
                    .and_then(|v| v.as_str())
                    == Some(reconnected_value)
        })
        .expect("SSE must replay the candidate_detected alert");
    assert!(
        hit.id
            .as_deref()
            .and_then(|id| id.parse::<i64>().ok())
            .is_some_and(|seq| seq > cursor),
        "SSE replay must come after the saved cursor: {:?}",
        hit.id
    );
    assert!(
        seen.iter().all(|e| {
            e.json()
                .get("payload")
                .and_then(|p| p.get("value"))
                .and_then(|v| v.as_str())
                != Some(excluded_value)
        }),
        "SSE must not re-alert the excluded candidate"
    );

    // 5) Restart persistence: exclusion, note, new candidate and event history
    //    survive an abrupt restart, and the boot-time Observer scan must not
    //    re-alert the excluded candidate.
    let settled = app
        .wait_state(
            &pid,
            "断线补回后状态稳定",
            Duration::from_secs(15),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.iter().all(|t| t.status.is_terminal())
                    && st.reports.iter().all(|r| r.processed_round.is_some())
            },
        )
        .await;
    let sources_before_restart = candidate_by_value(&settled, excluded_value)
        .expect("candidate")
        .sources
        .len();
    let dir = app.data_dir().to_path_buf();
    app.crash().await;
    let app2 = TestApp::start_in(&dir, |_| {}, ScriptedPlanner::new()).await;

    let after_restart = app2.get_state(&pid).await;
    let persisted_excluded = candidate_by_value(&after_restart, excluded_value)
        .expect("excluded candidate after restart")
        .clone();
    assert_eq!(
        persisted_excluded.status,
        CandidateStatus::Excluded,
        "exclusion persisted across restart"
    );
    assert_eq!(
        persisted_excluded.decision_note.as_deref(),
        Some("人工复核：示例误报")
    );
    assert_eq!(persisted_excluded.sources.len(), sources_before_restart);
    let persisted_new = candidate_by_value(&after_restart, reconnected_value)
        .expect("new candidate after restart")
        .clone();
    assert_eq!(persisted_new.status, CandidateStatus::Pending);
    assert_eq!(persisted_new.id, new_after.id);
    assert_eq!(after_restart.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(after_restart.problem.outcome, None);
    let events_after_restart = app2.all_events(&pid).await;
    assert_eq!(event_count(&events_after_restart, "candidate_detected"), 2);
    assert_eq!(event_count(&events_after_restart, "candidate_excluded"), 1);
    assert_eq!(
        event_count(&events_after_restart, "candidate_updated"),
        updated_baseline
    );

    // Give the boot Observer loop a chance to run; it must not re-announce the
    // excluded candidate or flip any status.
    drain_observer(&app2, "重启后 Observer 扫描完成").await;
    quiet_ms(400).await;
    let events_final = app2.all_events(&pid).await;
    assert_eq!(
        event_count(&events_final, "candidate_detected"),
        2,
        "boot scan must not re-alert the excluded candidate"
    );
    assert_eq!(event_count(&events_final, "candidate_excluded"), 1);
    assert_eq!(
        event_count(&events_final, "candidate_updated"),
        updated_baseline
    );
    let final_state = app2.get_state(&pid).await;
    assert_eq!(
        candidate_by_value(&final_state, excluded_value)
            .expect("candidate")
            .status,
        CandidateStatus::Excluded
    );
    assert_eq!(
        candidate_by_value(&final_state, reconnected_value)
            .expect("candidate")
            .status,
        CandidateStatus::Pending
    );

    app2.shutdown().await;
}

/// EC-06: a candidate that only appears as example text in a document/report
/// (`flag{example}`) is still surfaced as *pending* for a human. The Observer
/// never auto-confirms it and the problem is never auto-solved; even a human
/// confirmation does not by itself mark the problem solved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec06_example_text_candidate_is_pending_until_human_confirms_and_never_auto_solved() {
    let example_value = "flag{example}";
    let docs = "示例文档（占位样例）\n示例候选：flag{example} 仅用于演示，需要人工判断。\n";
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "读取示例文档",
        "cat docs.txt",
        vec![req("docs.txt")],
    )]));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("示例文本中的候选需要人工判断")
                .title("EC-06 示例候选")
                .text("docs.txt", docs),
        )
        .await;
    let pid = created.problem_id.clone();

    app.wait_state(
        &pid,
        "示例候选被扫描为 pending",
        Duration::from_secs(25),
        |st| {
            st.problem.status == ProblemStatus::WaitingUser
                && st.tasks.len() == 1
                && st.tasks[0].status == TaskStatus::Completed
                && st.reports.len() == 1
                && candidate_by_value(st, example_value).is_some()
        },
    )
    .await;
    drain_observer(&app, "示例候选报告扫描完成").await;
    let st = app.get_state(&pid).await;
    let matches = candidates_with_value(&st, example_value);
    assert_eq!(
        matches.len(),
        1,
        "one example candidate, found: {:?}",
        st.candidates
    );
    let cand = matches[0].clone();
    assert_eq!(
        cand.status,
        CandidateStatus::Pending,
        "example text still requires a human"
    );
    assert_eq!(cand.problem_id, pid);
    assert!(
        cand.decided_at.is_none(),
        "Observer must not decide for the human"
    );
    assert!(cand.decision_note.is_none());
    let task = st.tasks[0].clone();
    let report = st
        .reports
        .iter()
        .find(|r| r.task_id == task.id)
        .expect("report")
        .clone();
    let attempt = task.attempts[0].clone();
    let material = st
        .materials
        .iter()
        .find(|m| m.filename == "docs.txt")
        .expect("docs material")
        .clone();
    assert_eq!(cand.task_ids, vec![task.id.clone()]);
    assert_eq!(cand.report_ids, vec![report.id.clone()]);
    assert_eq!(cand.material_versions, vec![material.id.clone()]);
    assert_eq!(cand.material_version_nos, vec![material.version_no]);
    assert!(
        cand.sources
            .iter()
            .any(|s| s.log_path.as_deref() == Some(attempt.log_path.as_str())
                && s.line.is_some()
                && s.excerpt
                    .as_deref()
                    .is_some_and(|e| e.contains(example_value))),
        "log source must keep path, line and excerpt: {:?}",
        cand.sources
    );
    assert!(
        cand.sources.iter().any(|s| s.source_kind == "report"
            && s.excerpt
                .as_deref()
                .is_some_and(|e| e.contains(example_value))),
        "report source must keep the containing line: {:?}",
        cand.sources
    );
    assert!(
        cand.excerpt
            .as_deref()
            .is_some_and(|e| e.contains(example_value)),
        "top-level excerpt should show the example context: {:?}",
        cand.excerpt
    );

    // It is only a notification: no auto-confirm, no auto-solve, no new tasks.
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "candidate_detected"), 1);
    assert_eq!(
        event_count(&events, "candidate_confirmed"),
        0,
        "must not auto-confirm"
    );
    assert_eq!(event_count(&events, "candidate_excluded"), 0);
    assert_eq!(
        event_count(&events, "problem_finished"),
        0,
        "must not auto-solve"
    );
    assert_eq!(st.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(st.problem.outcome, None);
    assert!(st.problem.completion.is_none());
    assert!(
        st.conclusions.is_empty(),
        "no automatic solved conclusion is produced"
    );
    assert_eq!(st.tasks.len(), 1, "candidates must not dispatch tasks");

    // A human confirms the candidate. That is still not "solved": the problem
    // stays waiting and only an explicit finish action may mark it solved.
    let planner_calls_before = planner.calls();
    let confirmed = app
        .candidate_decision(&pid, &cand.id, "confirm", Some("人工确认示例候选"))
        .await;
    let cand_confirmed = candidate_by_value(&confirmed, example_value)
        .expect("confirmed candidate")
        .clone();
    assert_eq!(cand_confirmed.status, CandidateStatus::Confirmed);
    assert_eq!(
        cand_confirmed.decision_note.as_deref(),
        Some("人工确认示例候选")
    );
    assert!(cand_confirmed.decided_at.is_some());
    assert_eq!(confirmed.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        confirmed.problem.outcome, None,
        "confirming a candidate does not solve the problem"
    );
    assert!(confirmed.problem.completion.is_none());
    assert_eq!(confirmed.tasks.len(), 1);
    assert_eq!(
        planner.calls(),
        planner_calls_before,
        "candidate decision must not call the planner"
    );
    let events_after_confirm = app.all_events(&pid).await;
    assert_eq!(event_count(&events_after_confirm, "candidate_confirmed"), 1);
    assert_eq!(event_count(&events_after_confirm, "problem_finished"), 0);

    app.shutdown().await;
}

/// EC-06: the same candidate independently reported by two different tasks is
/// merged into one display record while every task/report/log source is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec06_same_candidate_from_two_tasks_merges_sources() {
    let value = "flag{two_task_shared_candidate}";
    // The two commands differ so the tasks are genuinely independent (the
    // dedupe key ignores only the presentation title), yet both report the same
    // candidate value against the same material version.
    let command_a = format!("printf 'alpha-task {value}\\n'");
    let command_b = format!("printf 'beta-task {value}\\n'");
    assert_ne!(command_a, command_b);
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req("任务甲上报候选", &command_a, vec![req("sample.txt")]),
        shell_spec_req("任务乙上报候选", &command_b, vec![req("sample.txt")]),
    ]));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("两个任务独立报告同一候选")
                .title("EC-06 两任务合并来源")
                .text("sample.txt", "alpha\nbeta\nalpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    app.wait_state(
        &pid,
        "两个任务的候选合并来源",
        Duration::from_secs(25),
        |st| {
            st.tasks.len() == 2
                && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                && st.reports.len() == 2
                && st.reports.iter().all(|r| r.processed_round.is_some())
                && st.problem.status == ProblemStatus::WaitingUser
                && st
                    .candidates
                    .iter()
                    .any(|c| c.value == value && c.task_ids.len() == 2 && c.report_ids.len() == 2)
        },
    )
    .await;
    drain_observer(&app, "两个任务报告扫描完成").await;
    let st = app.get_state(&pid).await;

    let matches = candidates_with_value(&st, value);
    assert_eq!(
        matches.len(),
        1,
        "same value+version must be one candidate: {:?}",
        st.candidates
    );
    let cand = matches[0].clone();
    assert_eq!(cand.status, CandidateStatus::Pending);
    let material = st
        .materials
        .iter()
        .find(|m| m.filename == "sample.txt")
        .expect("material")
        .clone();
    assert_eq!(cand.material_versions, vec![material.id.clone()]);
    assert_eq!(cand.material_version_nos, vec![1]);
    assert!(!cand.stale_material);

    let task_a = task_by_title(&st, "任务甲上报候选").clone();
    let task_b = task_by_title(&st, "任务乙上报候选").clone();
    let rep_a = reports_for_task(&st, &task_a.id)
        .into_iter()
        .next()
        .expect("report A")
        .clone();
    let rep_b = reports_for_task(&st, &task_b.id)
        .into_iter()
        .next()
        .expect("report B")
        .clone();
    let mut expected_tasks = vec![task_a.id.clone(), task_b.id.clone()];
    expected_tasks.sort();
    let mut expected_reports = vec![rep_a.id.clone(), rep_b.id.clone()];
    expected_reports.sort();
    assert_eq!(
        cand.task_ids, expected_tasks,
        "both tasks retained as sources"
    );
    assert_eq!(
        cand.report_ids, expected_reports,
        "both reports retained as sources"
    );
    assert!(
        cand.sources.len() >= 2,
        "at least one source per reporting task must be retained: {:?}",
        cand.sources
    );
    for (task, report) in [(&task_a, &rep_a), (&task_b, &rep_b)] {
        assert!(
            cand.sources.iter().any(|s| {
                s.task_id.as_deref() == Some(task.id.as_str())
                    && s.report_id.as_deref() == Some(report.id.as_str())
            }),
            "candidate must retain a source for task {} / report {}: {:?}",
            task.id,
            report.id,
            cand.sources
        );
    }
    assert!(
        cand.sources
            .iter()
            .any(|s| s.log_path.is_some() && s.line.is_some()),
        "attempt log position must be retained"
    );
    assert!(
        cand.sources.iter().any(|s| s.source_kind == "report"
            && s.excerpt.as_deref().is_some_and(|e| e.contains(value))),
        "report text source must be retained"
    );
    assert!(
        cand.sources
            .iter()
            .all(|s| s.excerpt.as_deref().is_some_and(|e| e.contains(value))),
        "every retained source keeps its excerpt with the candidate: {:?}",
        cand.sources
    );
    assert!(
        cand.sources
            .iter()
            .all(|s| s.log_path.is_none() || s.task_id.is_some()),
        "log sources keep task provenance"
    );
    assert!(cand.log_path.is_some());
    assert!(cand.log_line.is_some());
    assert!(cand.excerpt.as_deref().is_some_and(|e| e.contains(value)));

    // One detection alert, then source-merge updates; never a second candidate
    // alert for the same candidate.
    let events = app.all_events(&pid).await;
    let detected = events_with_value(&events, "candidate_detected", value);
    assert_eq!(
        detected.len(),
        1,
        "exactly one candidate_detected alert: {:?}",
        events.events
    );
    assert_eq!(
        detected[0]
            .payload
            .get("candidate_id")
            .and_then(|v| v.as_str()),
        Some(cand.id.as_str())
    );
    assert_eq!(
        detected[0]
            .payload
            .get("material_versions")
            .and_then(|v| v.as_array()),
        Some(&vec![serde_json::Value::String(material.id.clone())])
    );
    let updates = events_with_value(&events, "candidate_updated", value);
    assert!(
        !updates.is_empty(),
        "second task must merge as candidate_updated"
    );
    let last_update = updates.last().expect("last update");
    assert_eq!(
        last_update
            .payload
            .get("candidate_id")
            .and_then(|v| v.as_str()),
        Some(cand.id.as_str())
    );
    assert_eq!(
        last_update
            .payload
            .get("source_count")
            .and_then(|v| v.as_u64()),
        Some(cand.sources.len() as u64),
        "final update reports the complete source count"
    );
    let updated_tasks: Vec<&str> = last_update
        .payload
        .get("task_ids")
        .and_then(|v| v.as_array())
        .map(|items| items.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    for task in [&task_a, &task_b] {
        assert!(
            updated_tasks.contains(&task.id.as_str()),
            "final update must list both task ids: {updated_tasks:?}"
        );
    }

    // Merging is display-only: no auto-confirm and no solved state.
    assert_eq!(cand.status, CandidateStatus::Pending);
    assert_eq!(st.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(st.problem.outcome, None);
    assert!(st.problem.completion.is_none());
    assert_eq!(st.tasks.len(), 2);
    assert_eq!(event_count(&events, "problem_finished"), 0);
    assert_eq!(event_count(&events, "candidate_confirmed"), 0);

    app.shutdown().await;
}

/// EC-06: candidates derived from an old material version and from a newer
/// version are kept separate (different material_versions never merge); the old
/// candidate is flagged stale and never re-used as a conclusion about the new
/// material. Both tasks report the same flag value, so only the material
/// version distinguishes them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec06_old_and_new_material_version_candidates_stay_separate() {
    let value = "flag{version_split_candidate}";
    let old_content = "old-version-content\n";
    let new_content = "new-version-content\n";
    let sha_old = sha256_hex(old_content.as_bytes());
    let sha_new = sha256_hex(new_content.as_bytes());
    assert_ne!(sha_old, sha_new);

    let command = flag_shell_command(value);

    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req(
            "旧材料版本任务",
            &command,
            vec![req_sha("sample.txt", &sha_old)],
        ),
        shell_spec_req(
            "新材料版本任务",
            &command,
            vec![req_sha("sample.txt", &sha_new)],
        ),
    ]));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("旧材料版本候选与新版本分开")
                .title("EC-06 新旧材料版本")
                .text("sample.txt", old_content),
        )
        .await;
    let pid = created.problem_id.clone();

    // Old-version task runs; new-version task is pinned to the not-yet-uploaded
    // hash and waits for the material.
    let before_upload = app
        .wait_state(
            &pid,
            "旧版本任务完成、新版本任务缺件等待",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 2
                    && st.materials.len() == 1
                    && task_by_title(st, "旧材料版本任务").status == TaskStatus::Completed
                    && task_by_title(st, "新材料版本任务").status == TaskStatus::WaitingMaterial
            },
        )
        .await;
    let old_task_before = task_by_title(&before_upload, "旧材料版本任务").clone();
    let old_report_before = old_task_before
        .latest_report
        .clone()
        .expect("old report before upload");
    assert_eq!(
        old_task_before.attempts[0].material_versions,
        vec![before_upload.materials[0].id.clone()],
        "old task ran against material version 1"
    );

    // Upload the new version under the same filename: only the waiting task is
    // requeued; the old task keeps its attempt and report.
    let uploaded = app
        .upload(&pid, UploadReq::new().text("sample.txt", new_content))
        .await;
    assert_eq!(uploaded.materials.len(), 2, "old version must be preserved");
    let mat_old = uploaded
        .materials
        .iter()
        .find(|m| m.version_no == 1)
        .expect("version 1")
        .clone();
    let mat_new = uploaded
        .materials
        .iter()
        .find(|m| m.version_no == 2)
        .expect("version 2")
        .clone();
    assert_eq!(mat_old.sha256, sha_old);
    assert_eq!(mat_new.sha256, sha_new);

    app.wait_state(
        &pid,
        "新旧材料候选分别出现",
        Duration::from_secs(30),
        |st| {
            if st.tasks.len() != 2 || st.materials.len() != 2 {
                return false;
            }
            let old_task = task_by_title(st, "旧材料版本任务");
            let new_task = task_by_title(st, "新材料版本任务");
            old_task.status == TaskStatus::Completed
                && new_task.status == TaskStatus::Completed
                && st.problem.status == ProblemStatus::WaitingUser
                && candidates_with_value(st, value).len() == 2
                && candidates_with_value(st, value)
                    .iter()
                    .any(|c| c.material_versions == vec![mat_old.id.clone()])
                && candidates_with_value(st, value)
                    .iter()
                    .any(|c| c.material_versions == vec![mat_new.id.clone()])
        },
    )
    .await;
    drain_observer(&app, "新旧材料候选扫描完成").await;
    let st = app.get_state(&pid).await;
    let old_task = task_by_title(&st, "旧材料版本任务").clone();
    let new_task = task_by_title(&st, "新材料版本任务").clone();
    assert_eq!(old_task.id, old_task_before.id);
    assert_eq!(
        old_task.attempt_count, 1,
        "old task must not be re-run for the new version"
    );
    assert_eq!(
        new_task.attempt_count, 2,
        "waiting attempt + new-version attempt"
    );
    let new_attempt = new_task
        .attempts
        .iter()
        .find(|a| a.attempt_no == 2)
        .expect("new-version attempt");
    assert_eq!(new_attempt.status, AttemptStatus::Completed);
    assert_eq!(new_attempt.material_versions, vec![mat_new.id.clone()]);
    let old_report = st
        .reports
        .iter()
        .find(|r| r.attempt_id == old_task.attempts[0].id)
        .expect("old report")
        .clone();
    let new_report = st
        .reports
        .iter()
        .find(|r| r.attempt_id == new_attempt.id)
        .expect("new report")
        .clone();
    assert_eq!(
        old_report.id, old_report_before.id,
        "old report stays traceable"
    );
    assert!(
        old_report.known.iter().any(|k| k.contains(value)),
        "old report keeps the candidate value"
    );
    assert!(
        new_report.known.iter().any(|k| k.contains(value)),
        "new report keeps the candidate value"
    );

    let matches = candidates_with_value(&st, value);
    assert_eq!(
        matches.len(),
        2,
        "different material versions must not merge"
    );
    let old_cand = matches
        .iter()
        .find(|c| c.material_versions == vec![mat_old.id.clone()])
        .map(|c| (*c).clone())
        .expect("old-version candidate");
    let new_cand = matches
        .iter()
        .find(|c| c.material_versions == vec![mat_new.id.clone()])
        .map(|c| (*c).clone())
        .expect("new-version candidate");
    assert_ne!(old_cand.id, new_cand.id);
    assert_eq!(old_cand.status, CandidateStatus::Pending);
    assert_eq!(new_cand.status, CandidateStatus::Pending);

    // Old candidate: material version 1, stale, only old task/report sources.
    assert_eq!(old_cand.material_version_nos, vec![1]);
    assert!(
        old_cand.stale_material,
        "old candidate must be flagged stale after a newer version"
    );
    assert_eq!(old_cand.task_ids, vec![old_task.id.clone()]);
    assert_eq!(old_cand.report_ids, vec![old_report.id.clone()]);
    assert!(!old_cand.sources.is_empty());
    assert!(
        old_cand
            .sources
            .iter()
            .all(|s| s.task_id.as_deref() == Some(old_task.id.as_str())
                && s.report_id.as_deref() == Some(old_report.id.as_str())),
        "old candidate must not absorb new-task sources: {:?}",
        old_cand.sources
    );
    assert!(
        old_cand
            .sources
            .iter()
            .any(|s| s.log_path.is_some() && s.line.is_some()),
        "old candidate keeps its log location"
    );
    assert!(
        old_cand
            .sources
            .iter()
            .any(|s| s.excerpt.as_deref().is_some_and(|e| e.contains(value))),
        "old candidate keeps report excerpt"
    );

    // New candidate: material version 2, current, only new task/report sources.
    assert_eq!(new_cand.material_version_nos, vec![2]);
    assert!(
        !new_cand.stale_material,
        "candidate on the newest version is current"
    );
    assert_eq!(new_cand.task_ids, vec![new_task.id.clone()]);
    assert_eq!(new_cand.report_ids, vec![new_report.id.clone()]);
    assert!(!new_cand.sources.is_empty());
    assert!(
        new_cand
            .sources
            .iter()
            .all(|s| s.task_id.as_deref() == Some(new_task.id.as_str())
                && s.report_id.as_deref() == Some(new_report.id.as_str())),
        "new candidate must not mix in old-task sources: {:?}",
        new_cand.sources
    );
    assert!(
        new_cand
            .sources
            .iter()
            .any(|s| s.log_path.is_some() && s.line.is_some()),
        "new candidate keeps its log location"
    );
    assert!(
        new_cand
            .sources
            .iter()
            .any(|s| s.excerpt.as_deref().is_some_and(|e| e.contains(value))),
        "new candidate keeps report excerpt"
    );

    // One detection per material version; no threshold of merging.
    let events = app.all_events(&pid).await;
    let detected = events_with_value(&events, "candidate_detected", value);
    assert_eq!(
        detected.len(),
        2,
        "one candidate_detected per material version: {:?}",
        detected
    );
    let detected_versions: Vec<Vec<String>> = detected
        .iter()
        .map(|e| {
            e.payload
                .get("material_versions")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|i| i.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect();
    assert!(detected_versions.contains(&vec![mat_old.id.clone()]));
    assert!(detected_versions.contains(&vec![mat_new.id.clone()]));

    // Neither candidate is treated as a conclusion about the problem/material.
    assert_eq!(st.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(st.problem.outcome, None);
    assert!(st.problem.completion.is_none());
    assert_eq!(st.tasks.len(), 2);
    assert_eq!(event_count(&events, "problem_finished"), 0);
    assert_eq!(event_count(&events, "candidate_confirmed"), 0);

    app.shutdown().await;
}
