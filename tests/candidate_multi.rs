//! Integration coverage for multiple distinct flag candidates.
//!
//! A single report can contain several different flag-like tokens, and a later
//! report can surface another candidate while earlier ones are pending,
//! confirmed or excluded. Every distinct value must remain visible with its
//! own `candidate_detected` event; repeating an existing value only merges
//! sources.

mod common;

use baton::types::*;
use common::*;
use std::time::Duration;

async fn drain_observer(app: &TestApp, label: &str) {
    wait_until_ok(label, Duration::from_secs(20), || async {
        match app.state.store.list_observer_pending_reports(100).await {
            Ok(rows) => rows.is_empty(),
            Err(_) => false,
        }
    })
    .await
}

fn find_task<'a>(st: &'a ProblemState, title: &str) -> &'a TaskView {
    st.tasks
        .iter()
        .find(|t| t.title == title)
        .unwrap_or_else(|| panic!("task {title:?} not found in {}", describe_state(st)))
}

fn candidate_for<'a>(st: &'a ProblemState, value: &str) -> &'a CandidateView {
    st.candidates
        .iter()
        .find(|c| c.value == value)
        .unwrap_or_else(|| panic!("candidate {value:?} not found in {}", describe_state(st)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_report_with_two_distinct_flags_creates_two_pending_candidates() {
    let a = "flag{multi_first_value}";
    let b = "flag{multi_second_value}";
    let command =
        format!("printf '%s\\n' '{a} and {b}'; printf '%s %s\\n' '{a}' '{b}' > flags.txt");
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "双候选输出任务",
        &command,
        vec![req("sample.txt")],
    )]));
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("单报告两个不同候选")
                .title("多候选报告")
                .text("sample.txt", "alpha\nbeta\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    app.wait_state(
        &pid,
        "同一报告产出两个待确认候选",
        Duration::from_secs(25),
        |st| {
            st.tasks.len() == 1
                && st.tasks[0].status == TaskStatus::Completed
                && st.reports.len() == 1
                && st.candidates.len() == 2
                && st.problem.status == ProblemStatus::WaitingUser
                && st
                    .candidates
                    .iter()
                    .all(|c| c.status == CandidateStatus::Pending)
                && st.candidates.iter().any(|c| c.value == a)
                && st.candidates.iter().any(|c| c.value == b)
        },
    )
    .await;
    drain_observer(&app, "双候选报告扫描完成").await;
    let state = app.get_state(&pid).await;
    assert_eq!(state.candidates.len(), 2);
    let task = find_task(&state, "双候选输出任务").clone();
    let report = state.reports[0].clone();
    let material = state
        .materials
        .iter()
        .find(|m| m.filename == "sample.txt")
        .expect("sample material")
        .clone();

    for value in [a, b] {
        let matches: Vec<&CandidateView> = state
            .candidates
            .iter()
            .filter(|c| c.value == value)
            .collect();
        assert_eq!(matches.len(), 1, "one candidate for {value}");
        let cand = matches[0];
        assert_eq!(cand.status, CandidateStatus::Pending);
        assert_eq!(cand.problem_id, pid);
        assert!(cand.task_ids.contains(&task.id), "{:?}", cand.task_ids);
        assert!(
            cand.report_ids.contains(&report.id),
            "{:?}",
            cand.report_ids
        );
        assert_eq!(cand.material_versions, vec![material.id.clone()]);
        assert!(
            cand.sources
                .iter()
                .any(|s| s.excerpt.as_deref().is_some_and(|e| e.contains(value))),
            "sources must carry the containing excerpt for {value}: {:?}",
            cand.sources
        );
        assert!(
            cand.excerpt
                .as_deref()
                .is_some_and(|excerpt| excerpt.contains(value)),
            "top-level excerpt must show {value}: {:?}",
            cand.excerpt
        );
    }
    assert_ne!(
        candidate_for(&state, a).id,
        candidate_for(&state, b).id,
        "distinct values must not share a candidate id"
    );

    let events = app.all_events(&pid).await;
    let detected = events_of_kind(&events, "candidate_detected");
    assert_eq!(
        detected.len(),
        2,
        "each distinct flag value alerts once: {:?}",
        detected
            .iter()
            .map(|e| e.payload.get("value").cloned())
            .collect::<Vec<_>>()
    );
    for (value, cand) in [(a, candidate_for(&state, a)), (b, candidate_for(&state, b))] {
        let event = detected
            .iter()
            .find(|e| e.payload.get("value").and_then(|v| v.as_str()) == Some(value))
            .unwrap_or_else(|| panic!("missing candidate_detected for {value}"));
        assert_eq!(
            event.payload.get("candidate_id").and_then(|v| v.as_str()),
            Some(cand.id.as_str())
        );
        assert!(event
            .payload
            .get("task_ids")
            .and_then(|v| v.as_array())
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(task.id.as_str()))));
        assert!(event
            .payload
            .get("report_ids")
            .and_then(|v| v.as_array())
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(report.id.as_str()))));
    }
    assert_eq!(event_count(&events, "candidate_confirmed"), 0);
    assert_eq!(event_count(&events, "candidate_excluded"), 0);
    assert_eq!(state.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(state.problem.outcome, None);
    assert!(state.problem.completion.is_none());

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn later_flag_coexists_with_pending_candidate_and_survives_confirm() {
    let gate = Gate::new();
    let a = "flag{pending_before_later}";
    let b = "flag{verified_after_later}";
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req("任务甲", &flag_shell_command(a), vec![req("sample.txt")]),
        gate.gated_spec_req(
            "任务乙",
            "task-b",
            &flag_shell_command(b),
            vec![req("sample.txt")],
        ),
    ]));
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("先后两个不同候选并存")
                .title("并存候选")
                .text("sample.txt", "alpha\nbeta\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    gate.wait_ready("task-b", Duration::from_secs(15)).await;

    app.wait_state(&pid, "先出现候选甲", Duration::from_secs(25), |st| {
        st.tasks
            .iter()
            .any(|t| t.title == "任务甲" && t.status == TaskStatus::Completed)
            && st
                .tasks
                .iter()
                .any(|t| t.title == "任务乙" && t.status == TaskStatus::Running)
            && st
                .candidates
                .iter()
                .any(|c| c.value == a && c.status == CandidateStatus::Pending)
            && !st.candidates.iter().any(|c| c.value == b)
    })
    .await;
    drain_observer(&app, "候选甲扫描完成").await;
    let first = app.get_state(&pid).await;
    assert_eq!(first.candidates.len(), 1, "only candidate A exists yet");
    let a_id = candidate_for(&first, a).id.clone();
    let a_task = find_task(&first, "任务甲").id.clone();
    let events_first = app.all_events(&pid).await;
    assert_eq!(event_count(&events_first, "candidate_detected"), 1);

    // The second task finishes later and reports a different candidate.
    gate.release("task-b");
    app.wait_state(
        &pid,
        "随后出现候选乙",
        Duration::from_secs(25),
        |st| {
            st.tasks
                .iter()
                .any(|t| t.title == "任务乙" && t.status == TaskStatus::Completed)
                && st
                    .candidates
                    .iter()
                    .filter(|c| c.status == CandidateStatus::Pending)
                    .count()
                    == 2
                && st
                    .candidates
                    .iter()
                    .any(|c| c.value == b && c.status == CandidateStatus::Pending)
        },
    )
    .await;
    drain_observer(&app, "候选乙扫描完成").await;
    let both = app.get_state(&pid).await;
    assert_eq!(both.candidates.len(), 2);
    let cand_a = candidate_for(&both, a);
    let cand_b = candidate_for(&both, b);
    assert_eq!(cand_a.status, CandidateStatus::Pending);
    assert_eq!(cand_a.id, a_id);
    assert_eq!(cand_b.status, CandidateStatus::Pending);
    assert_ne!(cand_b.id, a_id);
    assert!(cand_a.task_ids.contains(&a_task));
    let b_task = find_task(&both, "任务乙").id.clone();
    assert_ne!(b_task, a_task);
    assert!(cand_b.task_ids.contains(&b_task));
    let b_id = cand_b.id.clone();

    let events = app.all_events(&pid).await;
    let detected = events_of_kind(&events, "candidate_detected");
    assert_eq!(detected.len(), 2, "both distinct values alert once each");
    let b_event = detected
        .iter()
        .find(|e| e.payload.get("value").and_then(|v| v.as_str()) == Some(b))
        .expect("candidate_detected for B");
    assert_eq!(
        b_event.payload.get("candidate_id").and_then(|v| v.as_str()),
        Some(b_id.as_str())
    );
    assert!(b_event
        .payload
        .get("task_ids")
        .and_then(|v| v.as_array())
        .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(b_task.as_str()))));

    // Confirming A must not hide, confirm or alter pending candidate B.
    let confirmed = app
        .candidate_decision(&pid, &a_id, "confirm", Some("人工确认甲"))
        .await;
    assert_eq!(
        candidate_for(&confirmed, a).status,
        CandidateStatus::Confirmed
    );
    assert_eq!(
        candidate_for(&confirmed, b).status,
        CandidateStatus::Pending
    );
    let reloaded = app.get_state(&pid).await;
    assert_eq!(reloaded.candidates.len(), 2);
    assert_eq!(
        candidate_for(&reloaded, a).status,
        CandidateStatus::Confirmed
    );
    assert_eq!(candidate_for(&reloaded, b).status, CandidateStatus::Pending);
    assert_eq!(
        candidate_for(&reloaded, b).id,
        b_id,
        "reload must keep the same candidate record"
    );
    assert_eq!(
        event_count(&app.all_events(&pid).await, "candidate_confirmed"),
        1
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn excluded_candidate_does_not_block_a_later_new_candidate() {
    let gate = Gate::new();
    let a = "flag{excluded_early_candidate}";
    let b = "flag{new_after_exclusion}";
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req("早期任务", &flag_shell_command(a), vec![req("sample.txt")]),
        gate.gated_spec_req(
            "后续任务",
            "task-later",
            &flag_shell_command(b),
            vec![req("sample.txt")],
        ),
    ]));
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("排除早期候选后仍显示新候选")
                .title("排除后新候选")
                .text("sample.txt", "alpha\nbeta\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    gate.wait_ready("task-later", Duration::from_secs(15)).await;

    app.wait_state(&pid, "先出现候选甲", Duration::from_secs(25), |st| {
        st.tasks
            .iter()
            .any(|t| t.title == "早期任务" && t.status == TaskStatus::Completed)
            && st
                .candidates
                .iter()
                .any(|c| c.value == a && c.status == CandidateStatus::Pending)
            && !st.candidates.iter().any(|c| c.value == b)
    })
    .await;
    drain_observer(&app, "早期候选扫描完成").await;
    let early = app.get_state(&pid).await;
    let a_id = candidate_for(&early, a).id.clone();
    let events_before = app.all_events(&pid).await;
    assert_eq!(event_count(&events_before, "candidate_detected"), 1);

    let excluded = app
        .candidate_decision(&pid, &a_id, "exclude", Some("人工排除早期候选"))
        .await;
    assert_eq!(
        candidate_for(&excluded, a).status,
        CandidateStatus::Excluded
    );
    assert!(!excluded.candidates.iter().any(|c| c.value == b));
    let events_after_exclude = app.all_events(&pid).await;
    assert_eq!(event_count(&events_after_exclude, "candidate_excluded"), 1);
    assert_eq!(event_count(&events_after_exclude, "candidate_detected"), 1);

    // The later report must still create and alert a brand-new candidate.
    gate.release("task-later");
    app.wait_state(
        &pid,
        "排除后出现候选乙",
        Duration::from_secs(25),
        |st| {
            st.tasks
                .iter()
                .any(|t| t.title == "后续任务" && t.status == TaskStatus::Completed)
                && st
                    .candidates
                    .iter()
                    .any(|c| c.value == b && c.status == CandidateStatus::Pending)
                && st
                    .candidates
                    .iter()
                    .any(|c| c.value == a && c.status == CandidateStatus::Excluded)
        },
    )
    .await;
    drain_observer(&app, "后续候选扫描完成").await;
    let final_state = app.get_state(&pid).await;
    assert_eq!(final_state.candidates.len(), 2);
    let cand_a = candidate_for(&final_state, a);
    let cand_b = candidate_for(&final_state, b);
    assert_eq!(cand_a.status, CandidateStatus::Excluded);
    assert_eq!(cand_a.decision_note.as_deref(), Some("人工排除早期候选"));
    assert_eq!(cand_b.status, CandidateStatus::Pending);
    assert_ne!(cand_b.id, a_id);
    let later_task = find_task(&final_state, "后续任务").id.clone();
    assert!(cand_b.task_ids.contains(&later_task));

    let events = app.all_events(&pid).await;
    let detected = events_of_kind(&events, "candidate_detected");
    assert_eq!(
        detected.len(),
        2,
        "excluded A must not suppress B's alert: {:?}",
        detected
            .iter()
            .map(|e| e.payload.get("value").cloned())
            .collect::<Vec<_>>()
    );
    let b_event = detected
        .iter()
        .find(|e| e.payload.get("value").and_then(|v| v.as_str()) == Some(b))
        .expect("candidate_detected for the post-exclusion candidate");
    assert_eq!(
        b_event.payload.get("candidate_id").and_then(|v| v.as_str()),
        Some(cand_b.id.as_str())
    );
    assert_eq!(event_count(&events, "candidate_excluded"), 1);
    assert_eq!(event_count(&events, "candidate_confirmed"), 0);

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_value_from_later_report_only_merges_sources() {
    let gate = Gate::new();
    let value = "flag{same_value_two_reports}";
    let second_body = format!("printf 'second report: %s\\n' '{value}'");
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req(
            "首报任务",
            &flag_shell_command(value),
            vec![req("sample.txt")],
        ),
        gate.gated_spec_req(
            "重复报告任务",
            "task-repeat",
            &second_body,
            vec![req("sample.txt")],
        ),
    ]));
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("相同候选重复出现只合并来源")
                .title("重复候选合并")
                .text("sample.txt", "alpha\nbeta\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    gate.wait_ready("task-repeat", Duration::from_secs(15))
        .await;

    app.wait_state(&pid, "首报候选出现", Duration::from_secs(25), |st| {
        st.tasks
            .iter()
            .any(|t| t.title == "首报任务" && t.status == TaskStatus::Completed)
            && st.candidates.iter().any(|c| c.value == value)
    })
    .await;
    drain_observer(&app, "首报扫描完成").await;
    let first = app.get_state(&pid).await;
    assert_eq!(first.candidates.len(), 1);
    let candidate_id = candidate_for(&first, value).id.clone();
    let first_task = find_task(&first, "首报任务").id.clone();
    let events_before = app.all_events(&pid).await;
    assert_eq!(event_count(&events_before, "candidate_detected"), 1);
    let updates_before = event_count(&events_before, "candidate_updated");

    gate.release("task-repeat");
    let repeated_task = app
        .wait_state(
            &pid,
            "第二份报告合并同一候选",
            Duration::from_secs(25),
            |st| {
                let second_task_id = st
                    .tasks
                    .iter()
                    .find(|t| t.title == "重复报告任务" && t.status == TaskStatus::Completed)
                    .map(|t| t.id.clone());
                second_task_id.is_some_and(|task_id| {
                    st.candidates
                        .iter()
                        .any(|c| c.value == value && c.task_ids.contains(&task_id))
                })
            },
        )
        .await;
    drain_observer(&app, "重复报告扫描完成").await;
    let final_state = app.get_state(&pid).await;
    assert_eq!(
        final_state.candidates.len(),
        1,
        "same normalized value must stay one candidate: {:?}",
        final_state.candidates
    );
    let cand = candidate_for(&final_state, value);
    assert_eq!(cand.id, candidate_id);
    assert_eq!(cand.status, CandidateStatus::Pending);
    let second_task = find_task(&repeated_task, "重复报告任务").id.clone();
    assert_ne!(second_task, first_task);
    assert!(cand.task_ids.contains(&first_task));
    assert!(cand.task_ids.contains(&second_task));
    assert_eq!(
        cand.report_ids.len(),
        2,
        "both reports must remain in the candidate sources: {:?}",
        cand.report_ids
    );
    assert!(cand
        .sources
        .iter()
        .any(|s| s.task_id.as_deref() == Some(first_task.as_str())));
    assert!(cand
        .sources
        .iter()
        .any(|s| s.task_id.as_deref() == Some(second_task.as_str())));

    let events = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events, "candidate_detected"),
        1,
        "a repeated value must not emit another candidate_detected"
    );
    assert!(
        event_count(&events, "candidate_updated") > updates_before,
        "new source for the same value must emit candidate_updated"
    );
    let updates = events_of_kind(&events, "candidate_updated");
    let last_update = updates.last().expect("candidate_updated event");
    assert_eq!(
        last_update
            .payload
            .get("candidate_id")
            .and_then(|v| v.as_str()),
        Some(candidate_id.as_str())
    );
    assert_eq!(
        last_update.payload.get("value").and_then(|v| v.as_str()),
        Some(value)
    );

    app.shutdown().await;
}
