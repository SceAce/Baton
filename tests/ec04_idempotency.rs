//! EC-04: duplicate submissions, duplicate reports and late results from an
//! old run after restoring a newer one.
//!
//! Contract notes (verified against the implementation and M2 tests):
//! * Duplicate create with the same `request_id` + identical payload returns
//!   the original problem (`replayed: true`); a different payload under the
//!   same id is HTTP 409 `request_id_conflict` and never creates a second
//!   problem.
//! * The same `request_id` on a followup message is stored and processed at
//!   most once; a different payload under that id is 409 `request_id_conflict`.
//! * Control / task-retry operations are idempotent by `request_id` (replays
//!   return 200 without events or state changes) and validate
//!   `expected_control_version` for *new* request ids (`stale_control_version`).
//! * Candidate decisions with the same action are idempotent: a replay never
//!   appends a second event; reusing a request id for a different payload is
//!   409 `request_id_conflict`.
//! * Two different tasks producing the same text / the same candidate value
//!   remain separate tasks and reports; the Observer merges candidate sources
//!   across tasks while retaining every source task/report.
//! * A late report from a superseded run is marked `late = true` and
//!   `processed_round = Some(-1)` (the engine's explicit "not routed to any
//!   decision round" marker), never overwrites the newer run's facts,
//!   conclusion or `latest_report`, and stays traceable in `reports`.

mod common;

use baton::types::*;
use common::*;
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;

fn message_req(request_id: &str, content: &str) -> MessageRequest {
    MessageRequest {
        request_id: Some(request_id.to_string()),
        content: content.to_string(),
        force_redo: false,
        grant_retry: false,
    }
}

fn control_req(action: &str, expected: Option<i64>, request_id: &str) -> ControlRequest {
    let mut req = ctl(action, expected);
    req.request_id = Some(request_id.to_string());
    req
}

fn candidate_decision_req(
    request_id: &str,
    action: &str,
    note: Option<&str>,
) -> CandidateDecisionRequest {
    CandidateDecisionRequest {
        request_id: Some(request_id.to_string()),
        action: action.to_string(),
        note: note.map(str::to_string),
        expected_status: None,
    }
}

fn ids_of<'a>(values: impl IntoIterator<Item = &'a str>) -> HashSet<String> {
    values.into_iter().map(str::to_string).collect()
}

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

// ---------------------------------------------------------------------------
// 1. Duplicate create / conflicting request id
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec04_duplicate_create_replays_same_problem_and_conflicting_content_is_409() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "幂等创建任务",
        "printf 'idempotent-create-output\\n' > created.txt; printf 'idempotent-create-output\\n'",
        vec![req("sample.txt")],
    )]));
    planner.push_plan(plan_tasks_conclusion(
        Vec::new(),
        "创建任务已完成",
        &["创建事实"],
    ));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let request = CreateReq::new("重复创建同一题目")
        .title("EC-04 幂等创建")
        .request_id("ec04-create-1")
        .text("sample.txt", "alpha\nbeta\nalpha\n");

    let first = app.create(request.clone()).await;
    assert!(!first.replayed, "first create must not be marked replayed");
    let pid = first.problem_id.clone();
    assert_eq!(first.state.problem.target, "重复创建同一题目");
    assert_eq!(first.state.materials.len(), 1);
    let material_id = first.state.materials[0].id.clone();
    assert_eq!(
        first.state.materials[0].sha256,
        sha256_hex(b"alpha\nbeta\nalpha\n")
    );

    // Let the created problem finish its work so the replay also proves it does
    // not restart or duplicate any already-completed work.
    let progressed = app
        .wait_state(
            &pid,
            "创建任务完成并等待",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.conclusions.iter().any(|c| c.content == "创建任务已完成")
            },
        )
        .await;
    assert_eq!(planner.calls(), 2, "initial round + report round");
    let task_id = progressed.tasks[0].id.clone();
    let attempt_id = progressed.tasks[0].attempts[0].id.clone();
    let report_id = progressed.reports[0].id.clone();
    assert!(progressed.reports[0]
        .known
        .iter()
        .any(|k| k.contains("idempotent-create-output")));
    let events_before = app.all_events(&pid).await;
    let calls_before = planner.calls();

    // Replay the exact same create request after the problem has moved on.
    // HTTP 200 + replayed=true, same problem, no new materials/tasks/events.
    let (status, body) = app.create_raw(request.clone()).await;
    assert_eq!(
        status, 200,
        "identical duplicate create must be a replay, got HTTP {status}: {body}"
    );
    let replay: CreateProblemResponse =
        serde_json::from_value(body).expect("parse replayed create response");
    assert!(replay.replayed, "duplicate create must be marked replayed");
    assert_eq!(
        replay.problem_id, pid,
        "replay must return the same problem"
    );
    assert_eq!(replay.state.materials.len(), 1);
    assert_eq!(replay.state.materials[0].id, material_id);
    assert_eq!(replay.state.tasks.len(), 1);
    assert_eq!(replay.state.tasks[0].id, task_id);
    assert_eq!(replay.state.reports.len(), 1);
    assert_eq!(replay.state.reports[0].id, report_id);
    assert_eq!(replay.state.conclusions.len(), progressed.conclusions.len());
    assert_eq!(
        replay.state.problem.control_version, progressed.problem.control_version,
        "replay must not change control state"
    );
    assert_eq!(
        app.list_problems().await.problems.len(),
        1,
        "replay must not create a second problem"
    );
    let events_after_replay = app.all_events(&pid).await;
    assert_eq!(
        events_after_replay.events.len(),
        events_before.events.len(),
        "replay must not append events"
    );
    assert_eq!(
        planner.calls(),
        calls_before,
        "replay must not call the planner"
    );
    assert_eq!(event_count(&events_after_replay, "problem_created"), 1);
    assert_eq!(event_count(&events_after_replay, "material_added"), 1);
    assert_eq!(event_count(&events_after_replay, "task_created"), 1);

    // Same request id, different target -> 409 conflict, no second problem.
    let mut different_target = request.clone();
    different_target.target = "完全不同的目标".to_string();
    let (status, body) = app.create_raw(different_target).await;
    assert_eq!(status, 409, "different target under same id: {body}");
    assert_eq!(err_code(&body), "request_id_conflict");
    assert!(
        !err_message(&body).is_empty(),
        "conflict error must carry a message: {body}"
    );

    // Same request id, different attachment content -> 409.
    let mut different_bytes = request.clone();
    different_bytes.files = vec![("sample.txt".into(), b"different bytes\n".to_vec())];
    let (status, body) = app.create_raw(different_bytes).await;
    assert_eq!(status, 409, "different file under same id: {body}");
    assert_eq!(err_code(&body), "request_id_conflict");

    // Same request id, different title -> 409 (title is part of the payload).
    let mut different_title = request.clone();
    different_title.title = Some("另一个标题".into());
    let (status, body) = app.create_raw(different_title).await;
    assert_eq!(status, 409, "different title under same id: {body}");
    assert_eq!(err_code(&body), "request_id_conflict");

    // Existing problem is untouched and no second problem appeared.
    let after = app.get_state(&pid).await;
    assert_eq!(after.problem.target, "重复创建同一题目");
    assert_eq!(after.materials.len(), 1);
    assert_eq!(after.materials[0].id, material_id);
    assert_eq!(after.tasks.len(), 1);
    assert_eq!(after.tasks[0].id, task_id);
    assert_eq!(after.tasks[0].attempt_count, 1);
    assert_eq!(after.tasks[0].attempts[0].id, attempt_id);
    assert_eq!(after.reports.len(), 1);
    assert_eq!(after.reports[0].id, report_id);
    assert_eq!(app.list_problems().await.problems.len(), 1);
    let events_after_conflicts = app.all_events(&pid).await;
    assert_eq!(
        events_after_conflicts.events.len(),
        events_before.events.len(),
        "rejected creates must not append events"
    );
    assert_eq!(planner.calls(), calls_before);

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// 2. Duplicate followup message with request_id
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec04_duplicate_followup_message_is_stored_and_processed_once() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(empty_plan());
    // Gated so the replay and conflict probes happen while the message round
    // is in flight and the state cannot race ahead.
    planner.push_gated_plan(empty_plan());

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("重复追问只处理一次")
                .title("EC-04 消息幂等")
                .text("sample.txt", "alpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    let idle = app
        .wait_state(
            &pid,
            "初始轮完成并等待",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() == 1
                    && st.messages.is_empty()
                    && st.tasks.is_empty()
            },
        )
        .await;
    assert_eq!(planner.calls(), 1);
    assert_eq!(idle.runs[0].status, "committed");
    let version_before = idle.problem.control_version;

    let request = message_req("ec04-msg-1", "请总结当前进度");
    let (status, body) = app.post_message_raw(&pid, &request).await;
    assert_eq!(status, 200, "first message failed: {body}");
    let after_first: SimpleResponse = serde_json::from_value(body).expect("parse message response");
    let after_first = after_first.state;
    assert_eq!(after_first.messages.len(), 1);
    let message = after_first.messages[0].clone();
    assert_eq!(message.request_id.as_deref(), Some("ec04-msg-1"));
    assert_eq!(message.content, "请总结当前进度");
    assert_eq!(message.kind, "followup");
    assert_eq!(message.processed_round, None);
    assert_eq!(
        after_first.problem.status,
        ProblemStatus::Running,
        "a followup message auto-resumes a waiting problem"
    );
    assert_eq!(
        after_first.problem.control_version,
        version_before + 1,
        "auto-resume increments the control version exactly once"
    );

    // Wait until the round that consumes the message is actually in flight.
    planner.wait_entered(1).await;
    let in_flight = app.get_state(&pid).await;
    assert_eq!(planner.calls(), 2);
    assert_eq!(in_flight.messages.len(), 1);
    assert_eq!(in_flight.messages[0].id, message.id);
    assert_eq!(in_flight.messages[0].processed_round, None);
    assert_eq!(in_flight.runs.len(), 2);
    assert_eq!(in_flight.runs[1].status, "running");
    assert_eq!(
        in_flight.problem.control_version,
        after_first.problem.control_version
    );
    let ctx_mid = planner.contexts()[1].clone();
    assert_eq!(ctx_mid.planning_reason, "new_messages");
    assert_eq!(
        ctx_mid.new_messages.len(),
        1,
        "the round must see exactly one message: {:?}",
        ctx_mid
            .new_messages
            .iter()
            .map(|m| m.id.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(ctx_mid.new_messages[0].id, message.id);
    let events_in_flight = app.all_events(&pid).await;
    assert_eq!(event_count(&events_in_flight, "message_added"), 1);
    assert_eq!(event_count(&events_in_flight, "round_started"), 2);
    assert_eq!(event_count(&events_in_flight, "round_committed"), 1);

    // Replay the identical request_id + payload while the round is in flight.
    let (status, body) = app.post_message_raw(&pid, &request).await;
    assert_eq!(status, 200, "replayed message must be accepted: {body}");
    let replay: SimpleResponse = serde_json::from_value(body).expect("parse replay");
    assert_eq!(
        replay.state.messages.len(),
        1,
        "replay must not add a second message"
    );
    assert_eq!(replay.state.messages[0].id, message.id);
    assert_eq!(replay.state.messages[0].processed_round, None);
    assert_eq!(
        replay.state.problem.control_version,
        in_flight.problem.control_version
    );
    assert_eq!(replay.state.runs.len(), 2);
    assert_eq!(planner.calls(), 2, "replay must not start another round");
    assert_eq!(planner.entered_count(), 1);
    let events_after_replay = app.all_events(&pid).await;
    assert_eq!(
        events_after_replay.events.len(),
        events_in_flight.events.len(),
        "replay must not append events"
    );
    assert_eq!(event_count(&events_after_replay, "message_added"), 1);

    // Same request id with different content -> 409, no second message.
    let different = message_req("ec04-msg-1", "完全不同的追问内容");
    let (status, body) = app.post_message_raw(&pid, &different).await;
    assert_eq!(
        status, 409,
        "different content under same message id: {body}"
    );
    assert_eq!(err_code(&body), "request_id_conflict");
    let after_conflict = app.get_state(&pid).await;
    assert_eq!(after_conflict.messages.len(), 1);
    assert_eq!(after_conflict.messages[0].id, message.id);
    assert_eq!(after_conflict.messages[0].content, "请总结当前进度");
    assert_eq!(
        app.all_events(&pid).await.events.len(),
        events_in_flight.events.len(),
        "conflicting message must not append events"
    );

    // Release the gated round: the one message is processed exactly once.
    planner.release_one();
    let processed = app
        .wait_state(
            &pid,
            "消息处理一次并收敛",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.messages.len() == 1
                    && st.messages[0].processed_round == Some(2)
                    && st.runs.len() == 2
                    && st.runs.iter().all(|r| r.status == "committed")
            },
        )
        .await;
    assert_eq!(planner.calls(), 2);
    let events_processed = app.all_events(&pid).await;
    assert_eq!(event_count(&events_processed, "message_added"), 1);
    assert_eq!(event_count(&events_processed, "round_started"), 2);
    assert_eq!(event_count(&events_processed, "round_committed"), 2);
    assert_eq!(
        event_count(&events_processed, "control_changed"),
        1,
        "only the single auto-resume should be recorded"
    );
    let version_processed = processed.problem.control_version;
    let processed_event_len = events_processed.events.len();

    // Replay the same request again after processing: still a no-op.
    let (status, body) = app.post_message_raw(&pid, &request).await;
    assert_eq!(status, 200, "replay after processing: {body}");
    let replay_after: SimpleResponse = serde_json::from_value(body).expect("parse replay");
    assert_eq!(replay_after.state.messages.len(), 1);
    assert_eq!(replay_after.state.messages[0].id, message.id);
    assert_eq!(replay_after.state.messages[0].processed_round, Some(2));
    assert_eq!(
        replay_after.state.problem.control_version,
        version_processed
    );
    assert_eq!(replay_after.state.runs.len(), 2);
    assert_eq!(planner.calls(), 2);
    assert_eq!(
        app.all_events(&pid).await.events.len(),
        processed_event_len,
        "replay after processing must not append events"
    );

    quiet_ms(500).await;
    let settled = app.get_state(&pid).await;
    assert_eq!(
        planner.calls(),
        2,
        "no further model call for the duplicate message"
    );
    assert_eq!(settled.messages.len(), 1);
    assert_eq!(settled.messages[0].processed_round, Some(2));
    assert_eq!(settled.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(app.all_events(&pid).await.events.len(), processed_event_len);

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// 3. Control replay and expected_control_version
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec04_control_replay_is_noop_and_stale_expected_version_is_rejected() {
    let planner = ScriptedPlanner::new();
    planner.push_gated_plan(empty_plan());

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("控制请求幂等与版本校验")
                .title("EC-04 控制幂等")
                .text("sample.txt", "alpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    planner.wait_entered(1).await;
    let before = app.get_state(&pid).await;
    assert_eq!(before.problem.status, ProblemStatus::Running);
    assert_eq!(before.runs.len(), 1);
    assert_eq!(before.runs[0].status, "running");
    let run_id = before.runs[0].id.clone();
    let v0 = before.problem.control_version;
    let epoch0 = before.problem.control_epoch;

    // Pause with explicit request_id + expected_control_version = 1.
    let pause_req = control_req("pause", Some(v0), "ec04-ctl-pause");
    let (status, body) = app.control_raw(&pid, &pause_req).await;
    assert_eq!(status, 200, "pause failed: {body}");
    let paused: SimpleResponse = serde_json::from_value(body).expect("parse pause");
    assert_eq!(paused.state.problem.status, ProblemStatus::Paused);
    assert_eq!(paused.state.problem.control_version, v0 + 1);
    assert_eq!(
        paused.state.runs[0].status, "running",
        "pausing must not cancel or discard the in-flight round"
    );
    let paused_version = paused.state.problem.control_version;
    let events_paused = app.all_events(&pid).await;
    assert_eq!(event_count(&events_paused, "control_changed"), 1);
    assert_eq!(planner.calls(), 1);

    // Replaying the exact accepted request (same request_id + payload) is a
    // no-op even though expected_control_version is now stale.
    let (status, body) = app.control_raw(&pid, &pause_req).await;
    assert_eq!(
        status, 200,
        "exact replay of an accepted control must not fail: {body}"
    );
    let replay_pause: SimpleResponse = serde_json::from_value(body).expect("parse replay");
    assert_eq!(replay_pause.state.problem.status, ProblemStatus::Paused);
    assert_eq!(replay_pause.state.problem.control_version, paused_version);
    assert_eq!(planner.calls(), 1);
    let events_replay_pause = app.all_events(&pid).await;
    assert_eq!(
        events_replay_pause.events.len(),
        events_paused.events.len(),
        "control replay must not append events"
    );
    assert_eq!(event_count(&events_replay_pause, "control_changed"), 1);

    // A *new* request using the old expected_control_version is stale: 409,
    // no state change and no event.
    let stale_resume = control_req("resume", Some(v0), "ec04-ctl-resume-stale");
    let (status, body) = app.control_raw(&pid, &stale_resume).await;
    assert_eq!(
        status, 409,
        "stale expected version must be rejected: {body}"
    );
    assert_eq!(err_code(&body), "stale_control_version");
    let after_stale = app.get_state(&pid).await;
    assert_eq!(after_stale.problem.status, ProblemStatus::Paused);
    assert_eq!(after_stale.problem.control_version, paused_version);
    assert_eq!(after_stale.runs[0].status, "running");
    assert_eq!(planner.calls(), 1);
    assert_eq!(
        app.all_events(&pid).await.events.len(),
        events_paused.events.len(),
        "stale control must not append events"
    );

    // A new request_id with the current version resumes once.
    let resume_req = control_req("resume", Some(paused_version), "ec04-ctl-resume");
    let (status, body) = app.control_raw(&pid, &resume_req).await;
    assert_eq!(status, 200, "resume failed: {body}");
    let resumed: SimpleResponse = serde_json::from_value(body).expect("parse resume");
    assert_eq!(resumed.state.problem.status, ProblemStatus::Running);
    assert_eq!(resumed.state.problem.control_version, paused_version + 1);
    assert_eq!(
        resumed.state.problem.control_epoch, epoch0,
        "resume keeps the control epoch"
    );
    let resumed_version = resumed.state.problem.control_version;
    // The gated round is still in flight, so the state cannot drift while we
    // check the replay.
    let resumed_now = app.get_state(&pid).await;
    assert_eq!(resumed_now.problem.status, ProblemStatus::Running);
    assert_eq!(resumed_now.runs[0].status, "running");
    let events_resumed = app.all_events(&pid).await;
    assert_eq!(event_count(&events_resumed, "control_changed"), 2);
    assert_eq!(event_count(&events_resumed, "round_started"), 1);

    // Replay the accepted resume: no-op, same version, no extra event.
    let (status, body) = app.control_raw(&pid, &resume_req).await;
    assert_eq!(status, 200, "resume replay failed: {body}");
    let replay_resume: SimpleResponse = serde_json::from_value(body).expect("parse replay");
    assert_eq!(replay_resume.state.problem.status, ProblemStatus::Running);
    assert_eq!(replay_resume.state.problem.control_version, resumed_version);
    let events_resume_replay = app.all_events(&pid).await;
    assert_eq!(
        events_resume_replay.events.len(),
        events_resumed.events.len(),
        "resume replay must not append events"
    );
    assert_eq!(event_count(&events_resume_replay, "control_changed"), 2);
    assert_eq!(planner.calls(), 1);

    // Reusing the resume request_id for a different action is a payload
    // conflict (not a stale-version error), and the problem stays running.
    let reuse = control_req("stop", Some(resumed_version), "ec04-ctl-resume");
    let (status, body) = app.control_raw(&pid, &reuse).await;
    assert_eq!(status, 409, "reused request id for another action: {body}");
    assert_eq!(err_code(&body), "request_id_conflict");
    let after_reuse = app.get_state(&pid).await;
    assert_eq!(after_reuse.problem.status, ProblemStatus::Running);
    assert_eq!(after_reuse.problem.control_version, resumed_version);
    assert_eq!(
        app.all_events(&pid).await.events.len(),
        events_resumed.events.len()
    );
    assert_eq!(planner.calls(), 1);

    // Release the in-flight round: it commits once and settles normally.
    planner.release_one();
    let final_state = app
        .wait_state(
            &pid,
            "控制重放后轮次收敛",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() == 1
                    && st.runs[0].status == "committed"
            },
        )
        .await;
    assert_eq!(
        final_state.runs[0].id, run_id,
        "the in-flight round must be the same run, not retried"
    );
    assert_eq!(
        planner.calls(),
        1,
        "control replay must not rerun the model"
    );
    let events_final = app.all_events(&pid).await;
    assert_eq!(event_count(&events_final, "round_started"), 1);
    assert_eq!(event_count(&events_final, "round_committed"), 1);
    assert_eq!(event_count(&events_final, "control_changed"), 2);
    assert_eq!(event_count(&events_final, "round_discarded"), 0);

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// 4. Task retry replay and expected_control_version
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec04_task_retry_is_idempotent_and_stale_expected_version_is_rejected() {
    let gate = Gate::new();
    let phase1 = gate.root().join("retry-phase1");
    let ready = gate.ready_path("retry");
    let release = gate.release_path("retry");
    // First attempt is fast; the retry blocks on the gate so the replay and
    // stale-version probes happen while attempt 2 is running.
    let cmd = format!(
        "if [ -f {p1} ]; then printf 'attempt1-output\\n' > retry.txt; printf 'attempt1-output\\n'; \
         else printf ready > {ready}; while [ ! -f {release} ]; do sleep 0.02; done; \
         printf 'attempt2-output\\n' > retry.txt; printf 'attempt2-output\\n'; fi",
        p1 = shell_quote(&phase1.to_string_lossy()),
        ready = shell_quote(&ready.to_string_lossy()),
        release = shell_quote(&release.to_string_lossy()),
    );

    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "可重试任务",
        &cmd,
        vec![req("sample.txt")],
    )]));
    planner.push_plan(plan_tasks_conclusion(
        Vec::new(),
        "首次结果已处理",
        &["首次事实"],
    ));
    planner.push_plan(plan_tasks_conclusion(
        Vec::new(),
        "重试结果已处理",
        &["重试事实"],
    ));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    std::fs::write(&phase1, b"phase1").unwrap();
    let created = app
        .create(
            CreateReq::new("任务重试幂等")
                .title("EC-04 重试幂等")
                .text("sample.txt", "alpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    let first = app
        .wait_state(
            &pid,
            "首轮完成并等待",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
                    && st.conclusions.iter().any(|c| c.content == "首次结果已处理")
            },
        )
        .await;
    let task_id = first.tasks[0].id.clone();
    let attempt1_id = first.tasks[0].attempts[0].id.clone();
    let report1_id = first.reports[0].id.clone();
    assert_eq!(planner.calls(), 2);
    let v0 = first.problem.control_version;

    // Remove phase1 so attempt 2 blocks on the gate.
    std::fs::remove_file(&phase1).unwrap();
    let retry_request = retry_req("ec04-retry-1", Some(v0));
    let retry_path = format!("/api/problems/{pid}/tasks/{task_id}/retry");
    let (status, body) = app.post_json_raw(&retry_path, &retry_request).await;
    assert_eq!(status, 200, "first retry failed: {body}");
    let after_retry: SimpleResponse = serde_json::from_value(body).expect("parse retry");
    let after_retry = after_retry.state;
    assert_eq!(after_retry.problem.status, ProblemStatus::Running);
    assert_eq!(
        after_retry.problem.control_version,
        v0 + 1,
        "retry from waiting_user auto-resumes once"
    );
    let task = task_by_title(&after_retry, "可重试任务");
    assert_eq!(task.id, task_id, "retry must keep task_id");
    assert_eq!(task.attempt_count, 2);
    assert_eq!(task.attempts.len(), 2);
    let attempt2_id = task.attempts[1].id.clone();
    assert_ne!(attempt2_id, attempt1_id);
    assert_eq!(task.attempts[1].attempt_no, 2);
    assert_eq!(
        task.current_attempt_id.as_deref(),
        Some(attempt2_id.as_str())
    );
    assert!(matches!(
        task.attempts[1].status,
        AttemptStatus::Queued | AttemptStatus::Running
    ));
    let events_after_retry = app.all_events(&pid).await;
    assert_eq!(event_count(&events_after_retry, "task_retried"), 1);
    assert_eq!(event_count(&events_after_retry, "control_changed"), 1);

    // Attempt 2 is now running and blocked on the gate; the state is stable.
    gate.wait_ready("retry", Duration::from_secs(20)).await;
    let running = app
        .wait_state(
            &pid,
            "重试尝试运行中",
            Duration::from_secs(15),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].attempt_count == 2
                    && st.tasks[0].attempts.len() == 2
                    && st.tasks[0].attempts[1].status == AttemptStatus::Running
                    && st.tasks[0].current_attempt_id.as_deref() == Some(attempt2_id.as_str())
            },
        )
        .await;
    assert_eq!(running.problem.status, ProblemStatus::Running);
    assert_eq!(running.problem.control_version, v0 + 1);
    assert_eq!(planner.calls(), 2, "no round while the retry attempt runs");
    let events_before_replay = app.all_events(&pid).await;
    assert_eq!(event_count(&events_before_replay, "task_started"), 2);

    // Replay the identical accepted retry request (old expected version is
    // accepted because this exact request id already succeeded).
    let (status, body) = app.post_json_raw(&retry_path, &retry_request).await;
    assert_eq!(status, 200, "retry replay must be a no-op: {body}");
    let replay: SimpleResponse = serde_json::from_value(body).expect("parse retry replay");
    assert_eq!(replay.state.tasks.len(), 1);
    assert_eq!(replay.state.tasks[0].attempt_count, 2);
    assert_eq!(replay.state.tasks[0].attempts.len(), 2);
    assert_eq!(
        replay.state.tasks[0].current_attempt_id.as_deref(),
        Some(attempt2_id.as_str())
    );
    assert_eq!(replay.state.problem.control_version, v0 + 1);
    assert_eq!(planner.calls(), 2);
    let events_after_replay = app.all_events(&pid).await;
    assert_eq!(
        events_after_replay.events.len(),
        events_before_replay.events.len(),
        "retry replay must not append events"
    );
    assert_eq!(event_count(&events_after_replay, "task_retried"), 1);

    // A new request id carrying the stale expected version is rejected.
    let stale_retry = retry_req("ec04-retry-stale", Some(v0));
    let (status, body) = app.post_json_raw(&retry_path, &stale_retry).await;
    assert_eq!(status, 409, "stale retry expected version: {body}");
    assert_eq!(err_code(&body), "stale_control_version");
    let after_stale = app.get_state(&pid).await;
    assert_eq!(after_stale.tasks[0].attempt_count, 2);
    assert_eq!(after_stale.tasks[0].attempts.len(), 2);
    assert_eq!(after_stale.problem.control_version, v0 + 1);
    assert_eq!(
        app.all_events(&pid).await.events.len(),
        events_before_replay.events.len(),
        "stale retry must not append events"
    );
    assert_eq!(planner.calls(), 2);

    // Release the retry attempt: report 2 is processed by round 3.
    gate.release("retry");
    let final_state = app
        .wait_state(
            &pid,
            "重试任务完成并收敛",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 1
                    && st.tasks[0].attempt_count == 2
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.conclusions.iter().any(|c| c.content == "重试结果已处理")
            },
        )
        .await;
    let task_final = task_by_title(&final_state, "可重试任务");
    assert_eq!(task_final.id, task_id);
    assert_eq!(
        task_final.current_attempt_id.as_deref(),
        Some(attempt2_id.as_str())
    );
    let attempt2_final = task_final
        .attempts
        .iter()
        .find(|a| a.id == attempt2_id)
        .expect("attempt 2");
    assert_eq!(attempt2_final.status, AttemptStatus::Completed);
    assert_eq!(attempt2_final.attempt_no, 2);
    assert!(attempt2_final.is_current);
    let report2 = report_by_attempt(&final_state, &attempt2_id).expect("attempt 2 report");
    assert_eq!(report2.status, ReportStatus::Completed);
    assert!(!report2.late);
    assert!(report2.known.iter().any(|k| k.contains("attempt2-output")));
    assert_eq!(
        report2.processed_round,
        Some(3),
        "retry report processed once in round 3"
    );
    let report1 = report_by_attempt(&final_state, &attempt1_id).expect("attempt 1 report");
    assert_eq!(report1.id, report1_id);
    assert_eq!(
        report1.processed_round,
        Some(2),
        "first report stays processed once"
    );
    assert_eq!(planner.calls(), 3);
    assert_eq!(final_state.runs.len(), 3);
    assert!(final_state.runs.iter().all(|r| r.status == "committed"));
    let events_final = app.all_events(&pid).await;
    assert_eq!(event_count(&events_final, "task_retried"), 1);
    assert_eq!(event_count(&events_final, "task_started"), 2);
    assert_eq!(event_count(&events_final, "task_finished"), 2);
    assert_eq!(event_count(&events_final, "round_started"), 3);
    assert_eq!(event_count(&events_final, "round_committed"), 3);
    assert_eq!(event_count(&events_final, "control_changed"), 1);
    let final_version = final_state.problem.control_version;
    let final_event_len = events_final.events.len();

    // The original retry request remains a replay even after full convergence.
    let (status, body) = app.post_json_raw(&retry_path, &retry_request).await;
    assert_eq!(status, 200, "post-convergence retry replay: {body}");
    let replay_final: SimpleResponse = serde_json::from_value(body).expect("parse replay");
    assert_eq!(replay_final.state.tasks.len(), 1);
    assert_eq!(replay_final.state.tasks[0].attempt_count, 2);
    assert_eq!(replay_final.state.tasks[0].attempts.len(), 2);
    assert_eq!(
        replay_final.state.problem.control_version, final_version,
        "replay must not add another control transition"
    );
    assert_eq!(planner.calls(), 3);
    assert_eq!(app.all_events(&pid).await.events.len(), final_event_len);

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// 5. Same text / same candidate across two tasks; candidate decision
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec04_same_text_and_candidate_keep_both_sources_and_candidate_decisions_are_idempotent() {
    let gate = Gate::new();
    let shared_value = "flag{ec04_shared_value}";
    let shared_line = "same-output-line-ec04";
    let spec_a = shell_spec_req(
        "同文任务A",
        &format!(
            "printf '{shared_line}\\n'; printf '{shared_value}\\n'; printf 'a-marker\\n' > a_marker.txt"
        ),
        vec![req("sample.txt")],
    );
    let spec_b = gate.gated_spec_req(
        "同文任务B",
        "b",
        &format!(
            "printf '{shared_line}\\n'; printf '{shared_value}\\n'; printf 'b-marker\\n' > b_marker.txt"
        ),
        vec![req("sample.txt")],
    );
    assert_ne!(
        spec_a.input, spec_b.input,
        "test setup: tasks must not share a dedupe key"
    );

    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![spec_a, spec_b]));
    planner.push_gated_plan(plan_tasks_conclusion(
        Vec::new(),
        "第一份结果已处理",
        &["第一份结果"],
    ));
    planner.push_plan(plan_tasks_conclusion(
        Vec::new(),
        "两份结果均已处理",
        &["同文事实"],
    ));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("两个任务产出相同文本与相同候选")
                .title("EC-04 同文来源")
                .text("sample.txt", "alpha\nbeta\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    let material_id = created.state.materials[0].id.clone();

    // Task A finishes quickly; task B stays blocked on the gate.
    gate.wait_ready("b", Duration::from_secs(20)).await;
    planner.wait_entered(1).await;
    let midway = app
        .wait_state(
            &pid,
            "第一份报告待处理、第二项仍运行",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 2
                    && st
                        .tasks
                        .iter()
                        .any(|t| t.title == "同文任务A" && t.status == TaskStatus::Completed)
                    && st
                        .tasks
                        .iter()
                        .any(|t| t.title == "同文任务B" && t.status == TaskStatus::Running)
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_none()
                    && st.runs.len() == 2
                    && st.runs[1].status == "running"
            },
        )
        .await;
    let task_a = task_by_title(&midway, "同文任务A").clone();
    let task_b = task_by_title(&midway, "同文任务B").clone();
    let attempt_a = task_a.attempts[0].clone();
    let attempt_b = task_b.attempts[0].clone();
    assert_eq!(task_a.attempt_count, 1);
    assert_ne!(task_a.id, task_b.id);
    let report_a = midway.reports[0].clone();
    assert_eq!(report_a.task_id, task_a.id);
    assert!(report_a.known.iter().any(|k| k.contains(shared_line)));
    assert!(report_a.known.iter().any(|k| k.contains(shared_value)));
    assert_eq!(planner.calls(), 2);

    // Release round 2: only report A is consumed; task B still runs.
    planner.release_one();
    let after_first = app
        .wait_state(
            &pid,
            "第一份报告处理完成",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 1
                    && st.reports[0].processed_round == Some(2)
                    && st.runs.len() == 2
                    && st.runs[1].status == "committed"
                    && st
                        .tasks
                        .iter()
                        .any(|t| t.title == "同文任务B" && t.status == TaskStatus::Running)
            },
        )
        .await;
    assert_eq!(
        after_first.conclusions.last().map(|c| c.content.as_str()),
        Some("第一份结果已处理")
    );
    assert_eq!(planner.calls(), 2);

    // Let task B finish: report B is processed by round 3 and the Observer
    // merges the shared candidate across both tasks.
    gate.release("b");
    let final_state = app
        .wait_state(
            &pid,
            "两份同文结果与候选合并完成",
            Duration::from_secs(30),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st
                        .conclusions
                        .iter()
                        .any(|c| c.content == "两份结果均已处理")
                    && st
                        .candidates
                        .iter()
                        .any(|c| c.value == shared_value && c.task_ids.len() == 2)
            },
        )
        .await;

    // Both tasks and both reports remain separate; no dedupe/merge of tasks.
    let task_a_final = task_by_title(&final_state, "同文任务A").clone();
    let task_b_final = task_by_title(&final_state, "同文任务B").clone();
    assert_eq!(task_a_final.id, task_a.id);
    assert_eq!(task_b_final.id, task_b.id);
    assert_eq!(task_a_final.attempt_count, 1);
    assert_eq!(task_b_final.attempt_count, 1);
    assert_eq!(task_a_final.attempts[0].id, attempt_a.id);
    assert_eq!(task_b_final.attempts[0].id, attempt_b.id);
    let report_a_final = report_by_attempt(&final_state, &attempt_a.id).expect("report A");
    let report_b_final = report_by_attempt(&final_state, &attempt_b.id).expect("report B");
    assert_ne!(report_a_final.id, report_b_final.id);
    assert_eq!(report_a_final.id, report_a.id);
    assert_eq!(report_a_final.task_id, task_a.id);
    assert_eq!(report_b_final.task_id, task_b.id);
    assert_eq!(report_a_final.status, ReportStatus::Completed);
    assert_eq!(report_b_final.status, ReportStatus::Completed);
    assert!(!report_a_final.late);
    assert!(!report_b_final.late);
    assert_eq!(report_a_final.processed_round, Some(2));
    assert_eq!(report_b_final.processed_round, Some(3));
    // Both tasks produced the exact same text; the text is preserved per task.
    assert_eq!(
        report_a_final.known, report_b_final.known,
        "both tasks should carry identical known text without being merged"
    );
    assert!(report_a_final.known.iter().any(|k| k.contains(shared_line)));
    assert!(report_a_final
        .known
        .iter()
        .any(|k| k.contains(shared_value)));
    assert!(report_a_final.snapshot_id.is_some());
    assert!(report_b_final.snapshot_id.is_some());
    assert_ne!(report_a_final.snapshot_id, report_b_final.snapshot_id);
    assert_eq!(
        final_state
            .tasks
            .iter()
            .map(|t| t.attempt_count)
            .sum::<i64>(),
        2
    );
    assert_eq!(planner.calls(), 3);
    assert_eq!(final_state.runs.len(), 3);
    assert!(final_state.runs.iter().all(|r| r.status == "committed"));

    // The shared candidate merged every source while retaining both task and
    // report provenances.
    let candidate = candidate_by_value(&final_state, shared_value)
        .expect("shared candidate must be surfaced")
        .clone();
    assert_eq!(
        candidate.status,
        CandidateStatus::Pending,
        "candidates need human judgement"
    );
    assert_eq!(
        ids_of(candidate.task_ids.iter().map(String::as_str)),
        ids_of([task_a.id.as_str(), task_b.id.as_str()]),
        "candidate must retain both source tasks"
    );
    assert_eq!(
        ids_of(candidate.report_ids.iter().map(String::as_str)),
        ids_of([report_a_final.id.as_str(), report_b_final.id.as_str()]),
        "candidate must retain both source reports"
    );
    assert!(
        candidate.sources.len() >= 2,
        "expected at least one source per task, got {:?}",
        candidate.sources
    );
    let source_tasks = ids_of(
        candidate
            .sources
            .iter()
            .filter_map(|s| s.task_id.as_deref()),
    );
    assert_eq!(
        source_tasks,
        ids_of([task_a.id.as_str(), task_b.id.as_str()]),
        "every source task must be preserved on the merged candidate"
    );
    for source in &candidate.sources {
        let source_task = source.task_id.as_deref().expect("source task id");
        let expected_report = if source_task == task_a.id {
            report_a_final.id.as_str()
        } else if source_task == task_b.id {
            report_b_final.id.as_str()
        } else {
            panic!("unexpected candidate source task {source_task}");
        };
        assert_eq!(
            source.report_id.as_deref(),
            Some(expected_report),
            "source provenance must point at the report of its own task: {source:?}"
        );
    }
    assert_eq!(
        candidate.material_versions,
        vec![material_id.clone()],
        "candidate grouped by the shared material version"
    );
    let events_final = app.all_events(&pid).await;
    assert_eq!(event_count(&events_final, "task_created"), 2);
    assert_eq!(
        event_count(&events_final, "task_suppressed"),
        0,
        "tasks with different commands/inputs must not be deduped or suppressed"
    );
    assert_eq!(event_count(&events_final, "task_started"), 2);
    assert_eq!(event_count(&events_final, "task_finished"), 2);
    assert_eq!(event_count(&events_final, "report_received"), 2);
    assert_eq!(event_count(&events_final, "round_started"), 3);
    assert_eq!(event_count(&events_final, "round_committed"), 3);
    assert_eq!(event_count(&events_final, "candidate_detected"), 1);
    assert!(
        event_count(&events_final, "candidate_updated") >= 1,
        "merging a second task's source must be recorded"
    );

    // --- Candidate decision idempotency -----------------------------------
    let cand_id = candidate.id.clone();
    let decision_path = format!("/api/problems/{pid}/candidates/{cand_id}/decision");
    let confirm = candidate_decision_req("ec04-cand-confirm-1", "confirm", Some("确认合并候选"));
    let (status, body) = app.post_json_raw(&decision_path, &confirm).await;
    assert_eq!(status, 200, "candidate confirm failed: {body}");
    let confirmed: SimpleResponse = serde_json::from_value(body).expect("parse confirm");
    let cand_confirmed = candidate_by_value(&confirmed.state, shared_value)
        .expect("candidate after confirm")
        .clone();
    assert_eq!(cand_confirmed.status, CandidateStatus::Confirmed);
    assert_eq!(
        cand_confirmed.decision_note.as_deref(),
        Some("确认合并候选")
    );
    let decided_at = cand_confirmed.decided_at.clone().expect("decided_at set");
    let events_confirmed = app.all_events(&pid).await;
    assert_eq!(event_count(&events_confirmed, "candidate_confirmed"), 1);
    assert_eq!(event_count(&events_confirmed, "candidate_excluded"), 0);
    assert_eq!(
        planner.calls(),
        3,
        "confirming a candidate must not call the model"
    );

    // Exact replay (same request_id + payload): accepted, no second event.
    let (status, body) = app.post_json_raw(&decision_path, &confirm).await;
    assert_eq!(status, 200, "candidate decision replay failed: {body}");
    let replay: SimpleResponse = serde_json::from_value(body).expect("parse replay");
    let cand_replay = candidate_by_value(&replay.state, shared_value).expect("candidate");
    assert_eq!(cand_replay.status, CandidateStatus::Confirmed);
    assert_eq!(cand_replay.decided_at.as_deref(), Some(decided_at.as_str()));
    assert_eq!(cand_replay.decision_note.as_deref(), Some("确认合并候选"));
    let events_after_replay = app.all_events(&pid).await;
    assert_eq!(
        events_after_replay.events.len(),
        events_confirmed.events.len(),
        "candidate decision replay must not append events"
    );
    assert_eq!(event_count(&events_after_replay, "candidate_confirmed"), 1);

    // Same request_id, different note -> payload conflict, no state change.
    let mut different_note = confirm.clone();
    different_note.note = Some("另一个备注".into());
    let (status, body) = app.post_json_raw(&decision_path, &different_note).await;
    assert_eq!(status, 409, "different note under same decision id: {body}");
    assert_eq!(err_code(&body), "request_id_conflict");
    let after_conflict = app.get_state(&pid).await;
    let cand_after_conflict = candidate_by_value(&after_conflict, shared_value).expect("candidate");
    assert_eq!(cand_after_conflict.status, CandidateStatus::Confirmed);
    assert_eq!(
        cand_after_conflict.decision_note.as_deref(),
        Some("确认合并候选"),
        "conflicting replay must not overwrite the recorded decision"
    );
    assert_eq!(
        app.all_events(&pid).await.events.len(),
        events_confirmed.events.len()
    );

    // Same request_id, different action -> payload conflict, stays confirmed.
    let mut different_action = confirm.clone();
    different_action.action = "exclude".into();
    let (status, body) = app.post_json_raw(&decision_path, &different_action).await;
    assert_eq!(
        status, 409,
        "different action under same decision id: {body}"
    );
    assert_eq!(err_code(&body), "request_id_conflict");
    let after_action_conflict = app.get_state(&pid).await;
    let cand_after_action =
        candidate_by_value(&after_action_conflict, shared_value).expect("candidate");
    assert_eq!(cand_after_action.status, CandidateStatus::Confirmed);
    assert_eq!(
        event_count(&app.all_events(&pid).await, "candidate_excluded"),
        0
    );

    // Fresh request_id but the same action: idempotent no-op, no new event and
    // the recorded decision metadata is untouched.
    let confirm_again = candidate_decision_req("ec04-cand-confirm-2", "confirm", Some("再次确认"));
    let (status, body) = app.post_json_raw(&decision_path, &confirm_again).await;
    assert_eq!(status, 200, "same-action confirm with new id: {body}");
    let again: SimpleResponse = serde_json::from_value(body).expect("parse confirm again");
    let cand_again = candidate_by_value(&again.state, shared_value).expect("candidate");
    assert_eq!(cand_again.status, CandidateStatus::Confirmed);
    assert_eq!(cand_again.decided_at.as_deref(), Some(decided_at.as_str()));
    assert_eq!(cand_again.decision_note.as_deref(), Some("确认合并候选"));
    assert_eq!(
        ids_of(cand_again.task_ids.iter().map(String::as_str)),
        ids_of([task_a.id.as_str(), task_b.id.as_str()]),
        "decision must keep all source tasks"
    );
    let events_after_again = app.all_events(&pid).await;
    assert_eq!(
        events_after_again.events.len(),
        events_confirmed.events.len(),
        "same-action candidate decision must not append events"
    );
    assert_eq!(event_count(&events_after_again, "candidate_confirmed"), 1);
    assert_eq!(planner.calls(), 3);
    assert_eq!(again.state.tasks.len(), 2);
    assert_eq!(again.state.reports.len(), 2);

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// 6. Late report from an old run after a restored newer run completed
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec04_late_old_run_does_not_override_restored_new_run() {
    let gate = Gate::new();
    let phase1 = gate.root().join("late-phase1");
    let phase3 = gate.root().join("late-phase3");
    let ready = gate.ready_path("slow");
    let release = gate.release_path("slow");
    // Phase 1 (first run): quick v1. Phase 3 (restored run): prove the restored
    // workspace still holds v1, then emit the new result. Otherwise (the old
    // retried run): block until released, then report a late v3.
    let cmd = format!(
        "if [ -f {p1} ]; then printf 'v1\\n' > out.txt; printf 'first-run-output\\n'; \
         elif [ -f {p3} ]; then printf 'restored-saw:'; cat out.txt; printf 'new-run-output\\n'; printf 'v2\\n' > out.txt; \
         else printf ready > {ready}; while [ ! -f {release} ]; do sleep 0.02; done; printf 'late-old-output\\n' > old.txt; printf 'v3\\n' > out.txt; printf 'late-old-output\\n'; fi",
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
        "第一轮结论",
        &["第一轮事实"],
    ));
    planner.push_plan(plan_tasks_conclusion(
        Vec::new(),
        "新运行结论",
        &["新运行事实"],
    ));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    std::fs::write(&phase1, b"phase1").unwrap();
    let created = app
        .create(
            CreateReq::new("恢复后新运行优先，旧运行迟到")
                .title("EC-04 旧运行迟到")
                .text("sample.txt", "base\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    // 1. First run completes quickly, report and snapshot S1 are processed.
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
                    && st.conclusions.iter().any(|c| c.content == "第一轮结论")
            },
        )
        .await;
    let task_id = first.tasks[0].id.clone();
    let attempt1 = first.tasks[0].attempts[0].clone();
    let report1 = first.reports[0].clone();
    let snapshot1 = attempt1.snapshot_id.clone().expect("S1 from the first run");
    assert_eq!(report1.attempt_id, attempt1.id);
    assert_eq!(report1.snapshot_id.as_deref(), Some(snapshot1.as_str()));
    assert!(report1.known.iter().any(|k| k.contains("first-run-output")));
    assert_eq!(planner.calls(), 2);
    let detail1 = app.snapshot_detail(&pid, &snapshot1).await;
    assert_eq!(
        detail1
            .files
            .iter()
            .find(|f| f.path == "out.txt")
            .map(|f| f.sha256.as_str()),
        Some(sha256_hex(b"v1\n").as_str()),
        "S1 must capture the first run's out.txt"
    );

    // 2. Retry: attempt 2 blocks on the gate (old run is now in flight).
    std::fs::remove_file(&phase1).unwrap();
    let retried = app.retry_task(&pid, &task_id).await;
    let task_after_retry = task_by_title(&retried, "旧运行任务");
    assert_eq!(task_after_retry.id, task_id, "retry must keep task_id");
    assert_eq!(task_after_retry.attempt_count, 2);
    let attempt2 = task_after_retry.attempts[1].clone();
    assert_eq!(attempt2.attempt_no, 2);
    assert_ne!(attempt2.id, attempt1.id);
    wait_for_file(&ready, Duration::from_secs(20))
        .await
        .expect("attempt 2 must start and block on its gate");
    let slow_state = app
        .wait_state(
            &pid,
            "旧运行 attempt 2 运行中",
            Duration::from_secs(15),
            |st| {
                st.tasks.len() == 1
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
    assert_eq!(slow_state.problem.status, ProblemStatus::Running);
    assert_eq!(planner.calls(), 2, "no round while the old run is running");
    assert_eq!(slow_state.runs.len(), 2);
    assert!(slow_state.runs.iter().all(|r| r.status == "committed"));

    // 3. Restore S1 while attempt 2 is still blocked -> attempt 3 with the same
    //    task_id and a new attempt_id, starting from S1's workspace.
    std::fs::write(&phase3, b"phase3").unwrap();
    let restored = app.restore(&pid, &snapshot1).await;
    let task_after_restore = task_by_title(&restored, "旧运行任务");
    assert_eq!(task_after_restore.id, task_id, "restore must keep task_id");
    assert_eq!(task_after_restore.attempt_count, 3);
    assert_eq!(task_after_restore.attempts.len(), 3);
    let attempt3 = task_after_restore.attempts[2].clone();
    assert_eq!(attempt3.attempt_no, 3);
    assert_ne!(attempt3.id, attempt2.id);
    assert_ne!(attempt3.id, attempt1.id);
    assert_eq!(
        attempt3.restored_from_snapshot_id.as_deref(),
        Some(snapshot1.as_str())
    );
    assert_eq!(
        task_after_restore.current_attempt_id.as_deref(),
        Some(attempt3.id.as_str())
    );

    // The restored attempt completes quickly and its report R3 is processed.
    let after_new = app
        .wait_state(
            &pid,
            "恢复的新运行完成且 R3 被处理",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].attempts.len() == 3
                    && st.tasks[0]
                        .attempts
                        .iter()
                        .any(|a| a.id == attempt3.id && a.status == AttemptStatus::Completed)
                    && st
                        .reports
                        .iter()
                        .any(|r| r.attempt_id == attempt3.id && r.processed_round.is_some())
                    && st.conclusions.iter().any(|c| c.content == "新运行结论")
                    && st.state.claims.iter().any(|f| f == "新运行事实")
            },
        )
        .await;
    assert_eq!(planner.calls(), 3, "rounds: initial, R1, R3");
    let report3 = report_by_attempt(&after_new, &attempt3.id)
        .expect("R3")
        .clone();
    assert!(!report3.late);
    assert_eq!(report3.status, ReportStatus::Completed);
    assert_eq!(report3.processed_round, Some(3));
    assert_ne!(report3.id, report1.id);
    assert!(
        report3.known.iter().any(|k| k.contains("restored-saw:v1")),
        "restored run must start from the snapshot's v1 out.txt: {:?}",
        report3.known
    );
    assert!(report3.known.iter().any(|k| k.contains("new-run-output")));
    let snapshot3 = report3
        .snapshot_id
        .clone()
        .expect("S3 from the restored run");
    assert_ne!(snapshot3, snapshot1);
    let task_at_new = task_by_title(&after_new, "旧运行任务");
    assert_eq!(
        task_at_new.latest_report.as_ref().map(|r| r.id.as_str()),
        Some(report3.id.as_str()),
        "latest_report must reference the new run"
    );
    assert_eq!(
        task_at_new.current_attempt_id.as_deref(),
        Some(attempt3.id.as_str())
    );
    let attempt2_mid = task_at_new
        .attempts
        .iter()
        .find(|a| a.id == attempt2.id)
        .expect("attempt 2 still present");
    assert_eq!(
        attempt2_mid.status,
        AttemptStatus::Running,
        "the old run is still running when the new run finishes"
    );
    assert!(!attempt2_mid.is_current);
    let facts_before_late = after_new.state.claims.clone();
    let conclusions_before_late = after_new.conclusions.len();
    let contexts_before_late = planner.contexts();
    assert_eq!(contexts_before_late.len(), 3);
    assert!(contexts_before_late[1]
        .new_reports
        .iter()
        .any(|r| r.id == report1.id));
    assert!(contexts_before_late[2]
        .new_reports
        .iter()
        .any(|r| r.id == report3.id));
    assert!(contexts_before_late[2]
        .new_reports
        .iter()
        .all(|r| r.attempt_id != attempt2.id));

    // 4. Release the old run. Its report is late and must never overwrite the
    //    newer run's state, conclusion, facts or latest_report.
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
    assert_eq!(
        after_late.reports.len(),
        3,
        "R1, R2 and R3 all remain traceable"
    );
    let report2 = report_by_attempt(&after_late, &attempt2.id)
        .expect("late report R2")
        .clone();
    assert!(report2.late, "old attempt report must be marked late");
    assert_eq!(report2.status, ReportStatus::Completed);
    assert!(report2.known.iter().any(|k| k.contains("late-old-output")));
    // `Some(-1)` is the engine's "not routed to any decision round" marker for
    // late reports (see tests/m2_recovery.rs::m2_4); it is not `None`, but no
    // planner round ever consumes it.
    assert_eq!(
        report2.processed_round,
        Some(-1),
        "late report must not be queued for a decision round"
    );
    let late_snapshot = report2
        .snapshot_id
        .clone()
        .expect("late snapshot kept for traceability");
    assert_ne!(late_snapshot, snapshot1);
    assert_ne!(late_snapshot, snapshot3);
    assert_ne!(report2.id, report1.id);
    assert_ne!(report2.id, report3.id);
    assert_eq!(
        report_by_attempt(&after_late, &attempt1.id).map(|r| r.id.clone()),
        Some(report1.id.clone())
    );
    assert_eq!(
        report_by_attempt(&after_late, &attempt3.id).map(|r| r.id.clone()),
        Some(report3.id.clone())
    );
    assert_eq!(
        reports_for_task(&after_late, &task_id).len(),
        3,
        "old report stays traceable in reports"
    );

    let task_final = task_by_title(&after_late, "旧运行任务").clone();
    assert_eq!(task_final.id, task_id);
    assert_eq!(task_final.attempt_count, 3);
    assert_eq!(task_final.attempts.len(), 3);
    assert_eq!(task_final.status, TaskStatus::Completed);
    let attempt2_final = task_final
        .attempts
        .iter()
        .find(|a| a.id == attempt2.id)
        .expect("attempt 2");
    assert_eq!(attempt2_final.status, AttemptStatus::Completed);
    assert_eq!(attempt2_final.attempt_no, 2);
    assert_eq!(
        attempt2_final.report_id.as_deref(),
        Some(report2.id.as_str()),
        "late report is linked from its own attempt"
    );
    assert!(!attempt2_final.is_current);
    assert_eq!(
        attempt2_final.snapshot_id.as_deref(),
        Some(late_snapshot.as_str())
    );
    let attempt3_final = task_final
        .attempts
        .iter()
        .find(|a| a.id == attempt3.id)
        .expect("attempt 3");
    assert!(attempt3_final.is_current);
    assert_eq!(attempt3_final.attempt_no, 3);
    assert_eq!(attempt3_final.status, AttemptStatus::Completed);
    assert_eq!(
        task_final.current_attempt_id.as_deref(),
        Some(attempt3.id.as_str())
    );
    assert_eq!(
        task_final.latest_report.as_ref().map(|r| r.id.as_str()),
        Some(report3.id.as_str()),
        "late old report must not replace latest_report"
    );

    // No new model round, no fact/conclusion changes.
    quiet_ms(700).await;
    let settled = app.get_state(&pid).await;
    assert_eq!(
        planner.calls(),
        3,
        "late report must not trigger a planner round"
    );
    assert_eq!(
        planner.contexts().len(),
        3,
        "no planner context may ever include the late report"
    );
    assert!(
        planner
            .contexts()
            .iter()
            .all(|c| c.new_reports.iter().all(|r| r.attempt_id != attempt2.id)),
        "late report must never be handed to the planner"
    );
    assert_eq!(settled.conclusions.len(), conclusions_before_late);
    assert_eq!(
        settled.conclusions.last().map(|c| c.content.as_str()),
        Some("新运行结论")
    );
    assert_eq!(
        settled.state.claims, facts_before_late,
        "late report must not alter facts"
    );
    assert!(settled.state.claims.iter().any(|f| f == "新运行事实"));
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

    // Events: exactly three rounds; one late report_received; late snapshot
    // published but never routed.
    let events = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events, "round_started"),
        3,
        "no round for the late report"
    );
    assert_eq!(event_count(&events, "round_committed"), 3);
    assert_eq!(event_count(&events, "round_discarded"), 0);
    assert_eq!(event_count(&events, "task_created"), 1);
    assert_eq!(event_count(&events, "task_retried"), 1);
    assert_eq!(event_count(&events, "task_restored"), 1);
    assert_eq!(
        event_count(&events, "task_started"),
        3,
        "attempts 1, 2 and 3 all started"
    );
    assert_eq!(
        event_count(&events, "task_finished"),
        3,
        "attempts 1, 2 and 3 all finalized"
    );
    assert_eq!(event_count(&events, "snapshot_created"), 3);
    let late_received: Vec<&EventView> = events_of_kind(&events, "report_received")
        .into_iter()
        .filter(|e| e.payload.get("late").and_then(Value::as_bool) == Some(true))
        .collect();
    assert_eq!(
        late_received.len(),
        1,
        "exactly one late report_received event"
    );
    assert_eq!(
        late_received[0]
            .payload
            .get("attempt_id")
            .and_then(Value::as_str),
        Some(attempt2.id.as_str())
    );
    assert_eq!(
        settled.snapshots.len(),
        3,
        "S1, late snapshot and S3 all retained"
    );

    // Snapshot contents: S1 untouched (v1), late snapshot has v3, S3 has v2.
    let detail1_again = app.snapshot_detail(&pid, &snapshot1).await;
    assert_eq!(
        detail1_again
            .files
            .iter()
            .find(|f| f.path == "out.txt")
            .map(|f| f.sha256.as_str()),
        Some(sha256_hex(b"v1\n").as_str()),
        "old snapshot S1 must stay unchanged"
    );
    let detail_late = app.snapshot_detail(&pid, &late_snapshot).await;
    assert_eq!(
        detail_late
            .files
            .iter()
            .find(|f| f.path == "out.txt")
            .map(|f| f.sha256.as_str()),
        Some(sha256_hex(b"v3\n").as_str()),
        "late snapshot stays verifiable for traceability"
    );
    assert!(detail_late.files.iter().any(|f| f.path == "old.txt"));
    let detail3 = app.snapshot_detail(&pid, &snapshot3).await;
    assert_eq!(
        detail3
            .files
            .iter()
            .find(|f| f.path == "out.txt")
            .map(|f| f.sha256.as_str()),
        Some(sha256_hex(b"v2\n").as_str())
    );
    assert_eq!(
        snapshot_dir_names(app.data_dir(), &pid).len(),
        3,
        "no temp or orphan snapshot directories should remain"
    );
    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// 6. Request-body validation and snapshot restore idempotent replay
// ---------------------------------------------------------------------------

async fn post_raw_body(app: &TestApp, url: &str, body: Option<&str>) -> (u16, Value) {
    let mut request = app.client.post(url);
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_string());
    }
    let response = request
        .send()
        .await
        .unwrap_or_else(|e| panic!("POST {url}: {e}"));
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retry_and_restore_reject_invalid_bodies_and_restore_replays_idempotently() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec(
        "生成快照任务",
        "printf 'snapshot-output\\n' > out.txt; printf 'snapshot-output\\n'",
    )]));
    planner.push_plan(plan_conclusion("快照轮完成", &["快照事实"]));
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.report_batch_wait_ms = 0;
    })
    .await;
    let created = app
        .create(CreateReq::new("请求体校验与快照恢复幂等").title("EC-04 请求体与恢复"))
        .await;
    let pid = created.problem_id.clone();

    let settled = app
        .wait_state(
            &pid,
            "任务完成、快照生成并回到等待",
            Duration::from_secs(25),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
                    && st.conclusions.iter().any(|c| c.content == "快照轮完成")
            },
        )
        .await;
    let task_id = settled.tasks[0].id.clone();
    let snapshot_id = settled.tasks[0].attempts[0]
        .snapshot_id
        .clone()
        .expect("initial attempt snapshot");

    // Pause while waiting so restored/retried queued attempts do not execute
    // concurrently and the control version stays stable for replay checks.
    let paused = app.pause(&pid).await;
    assert_eq!(paused.problem.status, ProblemStatus::Paused);
    let version = paused.problem.control_version;
    let retry_path = format!("/api/problems/{pid}/tasks/{task_id}/retry");
    let restore_path = format!("/api/problems/{pid}/snapshots/{snapshot_id}/restore");
    let retry_url = format!("{}{retry_path}", app.base);
    let restore_url = format!("{}{restore_path}", app.base);

    // ---- retry_task body boundaries ----
    let events_before = app.all_events(&pid).await;
    let (status, body) = post_raw_body(&app, &retry_url, Some("{not json")).await;
    assert_eq!(status, 400, "malformed retry JSON must be rejected: {body}");
    assert_eq!(err_code(&body), "invalid_json");
    let (status, body) = post_raw_body(
        &app,
        &retry_url,
        Some(r#"{"expected_control_version":"not-a-number"}"#),
    )
    .await;
    assert_eq!(
        status, 400,
        "wrong retry field type must be rejected: {body}"
    );
    assert_eq!(err_code(&body), "invalid_json");
    let unchanged = app.get_state(&pid).await;
    assert_eq!(
        unchanged.tasks[0].attempts.len(),
        1,
        "invalid body did nothing"
    );
    assert_eq!(
        app.all_events(&pid).await.events.len(),
        events_before.events.len()
    );

    // A genuinely empty body still uses the default request.
    let (status, body) = post_raw_body(&app, &retry_url, None).await;
    assert_eq!(status, 200, "empty-body retry failed: {body}");
    let retried: SimpleResponse = serde_json::from_value(body).expect("retry response");
    assert_eq!(retried.state.tasks[0].attempts.len(), 2);
    assert_eq!(retried.state.problem.control_version, version);
    assert_eq!(retried.state.tasks[0].status, TaskStatus::Queued);

    // ---- restore_snapshot body boundaries and idempotent replay ----
    let restore_body = restore_req("ec04-restore-idempotent", Some(version));
    let (status, body) = app.post_json_raw(&restore_path, &restore_body).await;
    assert_eq!(status, 200, "first restore failed: {body}");
    let first_restore: SimpleResponse =
        serde_json::from_value(body).expect("first restore response");
    assert_eq!(first_restore.state.tasks[0].attempts.len(), 3);
    assert_eq!(first_restore.state.problem.control_version, version);
    assert_eq!(
        first_restore.state.tasks[0].attempts[2]
            .restored_from_snapshot_id
            .as_deref(),
        Some(snapshot_id.as_str())
    );
    let events_after_restore = app.all_events(&pid).await;
    let first_restored_attempt_id = first_restore.state.tasks[0].attempts[2].id.clone();

    // Exact replay with the same request_id and old expected_control_version:
    // it must return the idempotent result (200) rather than 409 stale.
    let (status, body) = app.post_json_raw(&restore_path, &restore_body).await;
    assert_eq!(status, 200, "restore replay must be idempotent: {body}");
    let replay: SimpleResponse = serde_json::from_value(body).expect("replay response");
    assert_eq!(
        replay.state.tasks[0].attempts.len(),
        3,
        "replay must not create another attempt"
    );
    assert_eq!(
        replay.state.tasks[0].attempts[2].id,
        first_restored_attempt_id
    );
    assert_eq!(replay.state.problem.control_version, version);
    assert_eq!(
        app.all_events(&pid).await.events.len(),
        events_after_restore.events.len(),
        "restore replay must not append events"
    );

    // A new request_id with the stale expected version is still rejected.
    let stale_restore = restore_req("ec04-restore-stale", Some(version - 1));
    let (status, body) = app.post_json_raw(&restore_path, &stale_restore).await;
    assert_eq!(status, 409, "stale restore must conflict: {body}");
    assert_eq!(err_code(&body), "stale_control_version");
    let after_stale = app.get_state(&pid).await;
    assert_eq!(after_stale.tasks[0].attempts.len(), 3);
    assert_eq!(after_stale.problem.control_version, version);

    // Malformed / wrong-typed non-empty restore bodies are rejected.
    for (raw, label) in [
        ("{broken", "malformed JSON"),
        (r#"{"expected_control_version":"oops"}"#, "wrong field type"),
    ] {
        let (status, body) = post_raw_body(&app, &restore_url, Some(raw)).await;
        assert_eq!(status, 400, "{label} restore must be rejected: {body}");
        assert_eq!(err_code(&body), "invalid_json");
    }
    let still = app.get_state(&pid).await;
    assert_eq!(
        still.tasks[0].attempts.len(),
        3,
        "invalid restore bodies must not change state"
    );
    assert_eq!(still.problem.control_version, version);
    assert_eq!(
        app.all_events(&pid).await.events.len(),
        events_after_restore.events.len()
    );

    // Empty body still performs a default restore (no expected version).
    let (status, body) = post_raw_body(&app, &restore_url, None).await;
    assert_eq!(status, 200, "empty-body restore failed: {body}");
    let default_restore: SimpleResponse =
        serde_json::from_value(body).expect("default restore response");
    assert_eq!(default_restore.state.tasks[0].attempts.len(), 4);
    assert_eq!(default_restore.state.problem.control_version, version);

    app.shutdown().await;
}
