//! State V2 end-to-end invariants:
//! - T01/T02: state_updates compatibility boundary and exact text identity
//! - T08/T09: project revisions, control/blocker history, durable history
//! - T10: local Host/Origin boundary, file permissions, no implicit share promotion
//! - T11: stale candidate decisions rejected
//! - T12: five-question overview coverage states

mod common;

use baton::types::*;
use common::*;
use serde_json::{json, Value};
use std::time::Duration;

fn knowledge_input(text: &str, refs: &[&str]) -> KnowledgeInput {
    KnowledgeInput {
        text: text.to_string(),
        evidence_refs: refs.iter().map(|s| s.to_string()).collect(),
        confidence: Some("medium".to_string()),
        verify_by: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn state_updates_boundary_and_five_questions_overview() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_waiting("awaiting_user", "等待下一步"));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(CreateReq::new("初始目标").text("notes.txt", "alpha\nbeta\n"))
        .await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(&pid, "初始等待", Duration::from_secs(15), |st| {
            st.problem.status == ProblemStatus::WaitingUser
        })
        .await;
    let material_id = st.materials[0].id.clone();

    // Legacy round: add one fact (missing state_updates -> add-only path).
    planner.push_plan(plan_conclusion("旧版结论", &["旧事实"]));
    app.message(&pid, "记录旧事实", false, false).await;
    app.wait_state(&pid, "旧事实写入", Duration::from_secs(15), |st| {
        st.knowledge
            .iter()
            .any(|k| k.text == "旧事实" && k.lifecycle == "active")
    })
    .await;

    // Explicit empty state_updates: zero knowledge changes; legacy arrays must
    // be ignored completely even though they are non-empty.
    let mut empty_updates = plan_conclusion("空更新结论", &["不应写入的旧列表"]);
    empty_updates.state_updates = Some(StateUpdates::default());
    planner.push_plan(empty_updates);
    app.message(&pid, "空更新", false, false).await;
    let st = app
        .wait_state(&pid, "空更新提交", Duration::from_secs(15), |st| {
            st.conclusions.iter().any(|c| c.content == "空更新结论")
        })
        .await;
    assert!(
        !st.knowledge.iter().any(|k| k.text == "不应写入的旧列表"),
        "legacy arrays must be ignored when state_updates is present: {:?}",
        st.knowledge
    );

    // Structured state_updates: only explicit operations, legacy arrays ignored.
    let mut structured = plan_conclusion("结构更新结论", &["仍不应写入"]);
    structured.state_updates = Some(StateUpdates {
        add_facts: vec![knowledge_input(
            "显式事实",
            &[&format!("material:{material_id}")],
        )],
        add_assumptions: vec![knowledge_input("显式假设", &[])],
        ..StateUpdates::default()
    });
    planner.push_plan(structured);
    app.message(&pid, "显式更新", false, false).await;
    let st = app
        .wait_state(&pid, "结构更新提交", Duration::from_secs(15), |st| {
            st.knowledge.iter().any(|k| k.text == "显式假设")
        })
        .await;
    assert!(!st.knowledge.iter().any(|k| k.text == "仍不应写入"));
    let fact = st
        .knowledge
        .iter()
        .find(|k| k.text == "显式事实")
        .expect("explicit fact");
    assert_eq!(fact.nature, "claim");
    assert_eq!(fact.verification, "unverified");
    assert_eq!(fact.lifecycle, "active");
    assert_eq!(fact.revision, 1);
    assert_eq!(fact.material_scope["kind"], "material_set");
    assert!(fact
        .evidence_refs
        .iter()
        .any(|e| e.kind == "material" && e.id == material_id));
    assert!(
        st.state.claims.iter().any(|c| c == "显式事实"),
        "unverified model statements stay in claims, not facts"
    );
    assert!(
        !st.state.facts.iter().any(|f| f == "显式事实"),
        "unverified statements never enter strict facts"
    );
    // Exact repeat with identical evidence does not create a new revision.
    let mut repeat = plan_conclusion("重复证据结论", &[]);
    repeat.state_updates = Some(StateUpdates {
        add_facts: vec![knowledge_input(
            "显式事实",
            &[&format!("material:{material_id}")],
        )],
        ..StateUpdates::default()
    });
    planner.push_plan(repeat);
    app.message(&pid, "重复证据", false, false).await;
    let st = app
        .wait_state(&pid, "重复证据提交", Duration::from_secs(15), |st| {
            st.conclusions.iter().any(|c| c.content == "重复证据结论")
        })
        .await;
    let fact = st
        .knowledge
        .iter()
        .find(|k| k.text == "显式事实")
        .expect("fact");
    assert_eq!(
        fact.revision, 1,
        "duplicate evidence must not bump revision"
    );

    // Durable history endpoint exposes knowledge/project changes and paginates.
    let (status, page1) = app
        .get_raw(&format!("/api/problems/{pid}/history?limit=3"))
        .await;
    assert_eq!(status, 200, "{page1}");
    let page1: StateChangesResponse = serde_json::from_value(page1).unwrap();
    assert_eq!(page1.returned, 3);
    assert!(page1.truncated);
    assert!(page1.total > 3);
    let last_seq = page1.changes.last().unwrap().change_seq;
    let (status, page2) = app
        .get_raw(&format!(
            "/api/problems/{pid}/history?limit=200&after_change_seq={last_seq}"
        ))
        .await;
    assert_eq!(status, 200);
    let page2: StateChangesResponse = serde_json::from_value(page2).unwrap();
    assert!(page2.changes.iter().all(|c| c.change_seq > last_seq));
    let all: Vec<StateChangeView> = page1.changes.into_iter().chain(page2.changes).collect();
    assert!(all
        .iter()
        .any(|c| c.change_type == "project_revision_created"));
    assert!(all.iter().any(|c| c.change_type == "knowledge_added"));
    assert!(all
        .iter()
        .any(|c| c.entity_type == "blocker" && c.change_type == "blocker_opened"));

    // Five-question overview in one read view.
    let (status, overview) = app.get_raw(&format!("/api/problems/{pid}/overview")).await;
    assert_eq!(status, 200, "{overview}");
    let overview: ProblemOverview = serde_json::from_value(overview).unwrap();
    assert_eq!(overview.project_revision, 1);
    assert_eq!(overview.what_to_do.status, "partial");
    assert_eq!(overview.what_to_do.data["objective"], "初始目标");
    assert!(overview.what_to_do.data["not_recorded"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "停止条件"));
    assert_eq!(overview.what_done.status, "complete");
    assert_eq!(overview.what_done.data["total_tasks"], 0);
    assert_eq!(overview.what_done.data["total_attempts"], 0);
    assert_eq!(overview.why.status, "partial");
    assert!(overview.why.data["conclusions"].as_array().unwrap().len() >= 4);
    assert!(overview.why_stopped_here.data["waiting_reason"].is_object());
    assert!(!overview.why_stopped_here.data["open_blockers"]
        .as_array()
        .unwrap()
        .is_empty());
    // Unverified assumption appears in open questions; released items excluded.
    assert!(overview.open_questions.data["unverified_assumptions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["text"] == "显式假设"));
    assert!(!overview.open_questions.data["open_blockers"]
        .as_array()
        .unwrap()
        .is_empty());

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn project_revision_preconditions_and_history_survive_event_retention() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_waiting("awaiting_user", "等待"));
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.event_retention = Some(1);
    })
    .await;
    let created = app
        .create(CreateReq::new("旧目标").text("notes.txt", "alpha\n"))
        .await;
    let pid = created.problem_id.clone();
    app.wait_state(&pid, "初始等待", Duration::from_secs(15), |st| {
        st.problem.status == ProblemStatus::WaitingUser
    })
    .await;

    // Update through the checked helper (sends expected_project_revision).
    let updated = app.set_target(&pid, "新目标").await;
    assert_eq!(updated.problem.target_revision, 2);
    assert_eq!(updated.problem.target, "新目标");

    // Missing precondition -> 428, stale precondition -> 409.
    let (status, body) = app
        .post_json_raw(
            &format!("/api/problems/{pid}/target"),
            &json!({"target": "缺版本"}),
        )
        .await;
    assert_eq!(status, 428, "{body}");
    assert_eq!(err_code(&body), "precondition_required");
    let (status, body) = app
        .post_json_raw(
            &format!("/api/problems/{pid}/target"),
            &json!({"target": "旧版本", "expected_project_revision": 1}),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(err_code(&body), "stale_project_revision");

    // Two writers based on the same revision: exactly one succeeds.
    let (status_a, body_a) = app
        .post_json_raw(
            &format!("/api/problems/{pid}/target"),
            &json!({"target": "并发目标A", "expected_project_revision": 2}),
        )
        .await;
    assert_eq!(status_a, 200, "{body_a}");
    let (status_b, body_b) = app
        .post_json_raw(
            &format!("/api/problems/{pid}/target"),
            &json!({"target": "并发目标B", "expected_project_revision": 2}),
        )
        .await;
    assert_eq!(status_b, 409, "{body_b}");
    assert_eq!(err_code(&body_b), "stale_project_revision");

    // All revisions immutable; current points to revision 3.
    let (status, raw) = app
        .get_raw(&format!("/api/problems/{pid}/project-revisions"))
        .await;
    assert_eq!(status, 200, "{raw}");
    let revs: ProjectRevisionsResponse = serde_json::from_value(raw).unwrap();
    assert_eq!(revs.project_revision, 3);
    assert_eq!(revs.revisions.len(), 3);
    assert_eq!(revs.revisions[0].objective, "旧目标");
    assert_eq!(revs.revisions[1].objective, "新目标");
    assert_eq!(revs.revisions[2].objective, "并发目标A");
    assert_eq!(revs.revisions[2].previous_revision, Some(2));

    // Durable history survives event pruning (state itself observes pruned seqs).
    let pruned_state = app.get_state(&pid).await;
    assert!(
        pruned_state.min_event_seq > 1,
        "events should be pruned under retention=1"
    );
    let (status, raw) = app
        .get_raw(&format!("/api/problems/{pid}/history?limit=200"))
        .await;
    assert_eq!(status, 200);
    let history: StateChangesResponse = serde_json::from_value(raw).unwrap();
    let updates: Vec<&StateChangeView> = history
        .changes
        .iter()
        .filter(|c| c.change_type == "project_revision_updated")
        .collect();
    assert_eq!(
        updates.len(),
        2,
        "only successful revision updates are recorded"
    );
    assert!(updates
        .iter()
        .all(|c| c.entity_type == "project" && c.actor_type == "user"));
    assert!(history
        .changes
        .iter()
        .any(|c| c.change_type == "project_revision_created"));

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_pause_stop_keeps_blocker_visible_until_resolved() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_waiting("awaiting_user", "等待用户补充"));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(CreateReq::new("等待测试").text("notes.txt", "alpha\n"))
        .await;
    let pid = created.problem_id.clone();
    app.wait_state(&pid, "进入等待", Duration::from_secs(15), |st| {
        st.problem.status == ProblemStatus::WaitingUser
    })
    .await;

    let (_, raw) = app.get_raw(&format!("/api/problems/{pid}/overview")).await;
    let overview: ProblemOverview = serde_json::from_value(raw).unwrap();
    let blocker_id = overview.open_questions.data["open_blockers"][0]["blocker_id"]
        .as_str()
        .expect("blocker id")
        .to_string();
    drop(overview);

    // Direct resume while a user-facing waiting condition is still open is a
    // no-op: it neither grants retry nor closes the condition.
    let before = app.get_state(&pid).await;
    let v = before.problem.control_version;
    let noop_resume = app.control(&pid, ctl("resume", Some(v))).await;
    assert_eq!(noop_resume.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(noop_resume.problem.control_version, v);
    assert_eq!(noop_resume.runs.len(), before.runs.len());

    // Pause hides current waiting reason but must NOT resolve the blocker.
    let paused = app.control(&pid, ctl("pause", Some(v))).await;
    assert_eq!(paused.problem.status, ProblemStatus::Paused);
    assert!(paused.problem.waiting_reason.is_none());
    let (_, raw) = app.get_raw(&format!("/api/problems/{pid}/overview")).await;
    let overview: ProblemOverview = serde_json::from_value(raw).unwrap();
    assert!(overview.open_questions.data["open_blockers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["blocker_id"] == blocker_id));

    // Resume while the waiting condition is still open restores waiting_user
    // with the original reason; it must not start a model round or retry.
    let resumed = app.control(&pid, ctl("resume", Some(v + 1))).await;
    assert_eq!(resumed.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        resumed.problem.waiting_reason.as_ref().map(|r| r.code),
        Some(WaitingCode::AwaitingUser)
    );
    assert_eq!(resumed.problem.control_version, v + 2);
    assert_eq!(
        resumed
            .runs
            .iter()
            .filter(|r| r.status == "running")
            .count(),
        0,
        "restoring waiting must not start a round"
    );
    let (_, raw) = app.get_raw(&format!("/api/problems/{pid}/overview")).await;
    let overview: ProblemOverview = serde_json::from_value(raw).unwrap();
    assert!(overview.open_questions.data["open_blockers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["blocker_id"] == blocker_id));

    // Stop explicitly resolves the still-open blocker and records history.
    let stopped = app.control(&pid, ctl("stop", Some(v + 2))).await;
    assert_eq!(stopped.problem.status, ProblemStatus::Stopped);
    let (_, raw) = app
        .get_raw(&format!("/api/problems/{pid}/history?limit=200"))
        .await;
    let history: StateChangesResponse = serde_json::from_value(raw).unwrap();
    let resolved = history
        .changes
        .iter()
        .find(|c| c.change_type == "blocker_resolved" && c.entity_id == blocker_id)
        .expect("blocker resolved record");
    assert_eq!(resolved.reason_code.as_deref(), Some("stop"));
    let stop_status = history
        .changes
        .iter()
        .find(|c| c.change_type == "status_changed" && c.reason_code.as_deref() == Some("stop"))
        .expect("stop status change");
    assert_eq!(
        resolved.change_set_id, stop_status.change_set_id,
        "status change and blocker resolution from one control action share a change set"
    );
    let pause_record = history
        .changes
        .iter()
        .find(|c| c.change_type == "status_changed" && c.reason_code.as_deref() == Some("pause"))
        .expect("pause status change");
    assert_eq!(
        pause_record.before_ref.as_deref(),
        Some(format!("status:waiting_user@v{v}").as_str())
    );
    assert_eq!(
        pause_record.after_ref.as_deref(),
        Some(format!("status:paused@v{}", v + 1).as_str())
    );
    let restore_record = history
        .changes
        .iter()
        .find(|c| {
            c.change_type == "status_changed" && c.reason_code.as_deref() == Some("resume_waiting")
        })
        .expect("resume_waiting status change");
    assert_eq!(
        restore_record.before_ref.as_deref(),
        Some(format!("status:paused@v{}", v + 1).as_str())
    );
    assert_eq!(
        restore_record.after_ref.as_deref(),
        Some(format!("status:waiting_user@v{}", v + 2).as_str())
    );
    assert!(
        !history.changes.iter().any(|c| c.entity_id == blocker_id
            && c.change_type == "blocker_resolved"
            && c.reason_code.as_deref() == Some("resume")),
        "resume_waiting must not resolve the open blocker"
    );

    let (_, raw) = app.get_raw(&format!("/api/problems/{pid}/overview")).await;
    let overview: ProblemOverview = serde_json::from_value(raw).unwrap();
    assert!(overview.open_questions.data["open_blockers"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        overview.why_stopped_here.data["status"],
        Value::String("stopped".to_string())
    );
    assert_eq!(
        overview.why_stopped_here.data["last_status_change"]["reason_code"],
        Value::String("stop".to_string())
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_http_guard_permissions_and_no_implicit_share_promotion() {
    let app = TestApp::new().await;

    // Non-loopback Host -> 403.
    let resp = app
        .client
        .get(format!("{}/api/health", app.base))
        .header("Host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 403);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(err_code(&body), "forbidden_host");

    // Cross-site Origin / Sec-Fetch-Site on writes -> 403.
    let created = app
        .create(CreateReq::new("守卫测试").text("notes.txt", "alpha\n"))
        .await;
    let pid = created.problem_id.clone();
    let msg_body = json!({"content": "hello"});
    let resp = app
        .client
        .post(format!("{}/api/problems/{pid}/messages", app.base))
        .header("Origin", "https://evil.example")
        .json(&msg_body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 403);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(err_code(&body), "forbidden_origin");

    let resp = app
        .client
        .post(format!("{}/api/problems/{pid}/messages", app.base))
        .header("Sec-Fetch-Site", "cross-site")
        .json(&msg_body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 403);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(err_code(&body), "forbidden_fetch_site");

    // Same-origin browser request passes the guard and reaches the handler.
    let resp = app
        .client
        .post(format!("{}/api/problems/{pid}/messages", app.base))
        .header("Origin", "http://localhost:3000")
        .header("Sec-Fetch-Site", "same-origin")
        .json(&msg_body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);

    // KB load status endpoint reports the safe default before any load and
    // the actual loaded legacy source without fabricating a release.
    let (status, kb_status) = app.get_raw("/api/knowledge-base/status").await;
    assert_eq!(status, 200, "{kb_status}");
    let state = kb_status["state"].as_str().unwrap_or("");
    assert!(
        matches!(state, "not_loaded" | "legacy_file" | "legacy_embedded"),
        "{kb_status}"
    );

    // Data directory / database permissions are restricted on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(app.data_dir())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        let db_mode = std::fs::metadata(app.data_dir().join("baton.db"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(db_mode, 0o600);
        for suffix in ["-wal", "-shm"] {
            let path = app.data_dir().join(format!("baton.db{suffix}"));
            if let Ok(metadata) = std::fs::metadata(&path) {
                assert_eq!(metadata.permissions().mode() & 0o777, 0o600, "{path:?}");
            }
        }
    }

    // Re-uploading the same file with allow_external=true must not widen
    // share_allowed; only the initial explicit choice sets it.
    let app2 = TestApp::new().await;
    let private = app2
        .create(CreateReq::new("私密").text("same.txt", "content"))
        .await;
    let pid2 = private.problem_id.clone();
    assert!(!private.state.materials[0].share_allowed);
    let uploaded = app2
        .upload(
            &pid2,
            UploadReq::new()
                .text("same.txt", "content")
                .allow_external(true),
        )
        .await;
    assert!(
        !uploaded.materials[0].share_allowed,
        "re-upload must not implicitly widen share permission"
    );
    let (_, raw) = app2
        .get_raw(&format!("/api/problems/{pid2}/history?limit=200"))
        .await;
    let history: StateChangesResponse = serde_json::from_value(raw).unwrap();
    assert!(history
        .changes
        .iter()
        .any(|c| c.change_type == "share_permission_promotion_ignored"));

    app.shutdown().await;
    app2.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_candidate_decision_precondition_and_idempotency() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_waiting("awaiting_user", "等待"));
    let app = TestApp::with_scripted(planner, |_| {}).await;
    let created = app
        .create(CreateReq::new("候选并发").text("notes.txt", "flag{abc}\n"))
        .await;
    let pid = created.problem_id.clone();
    app.wait_state(&pid, "等待", Duration::from_secs(15), |st| {
        st.problem.status == ProblemStatus::WaitingUser
    })
    .await;

    // Insert a pending candidate directly (production decision entry is tested).
    let now = baton::util::now_rfc3339();
    app.state
        .store
        .with_tx(|tx| {
            tx.execute(
                "INSERT INTO candidates(id, problem_id, candidate_key, value, normalized_value, status, first_seen_at, updated_at)
                 VALUES ('cand_1', ?1, 'k1', 'flag{abc}', 'flag{abc}', 'pending', ?2, ?2)",
                rusqlite::params![pid, now],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let confirm = CandidateDecisionRequest {
        request_id: Some("cand-req-1".to_string()),
        action: "confirm".to_string(),
        note: Some("confirmed by human".to_string()),
        expected_status: Some("pending".to_string()),
    };
    let (status, body) = app
        .post_json_raw(
            &format!("/api/problems/{pid}/candidates/cand_1/decision"),
            &confirm,
        )
        .await;
    assert_eq!(status, 200, "{body}");

    // Replay same request id -> no duplicate state change.
    let before = app
        .state
        .store
        .list_state_changes(&pid, None, 200)
        .await
        .unwrap();
    let (status, _) = app
        .post_json_raw(
            &format!("/api/problems/{pid}/candidates/cand_1/decision"),
            &confirm,
        )
        .await;
    assert_eq!(status, 200);
    let after = app
        .state
        .store
        .list_state_changes(&pid, None, 200)
        .await
        .unwrap();
    assert_eq!(before.changes.len(), after.changes.len());

    // Stale page based on old status -> 409 without changing the decision.
    let stale = CandidateDecisionRequest {
        request_id: Some("cand-req-2".to_string()),
        action: "exclude".to_string(),
        note: None,
        expected_status: Some("pending".to_string()),
    };
    let (status, body) = app
        .post_json_raw(
            &format!("/api/problems/{pid}/candidates/cand_1/decision"),
            &stale,
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(err_code(&body), "stale_candidate_decision");
    let state = app.get_state(&pid).await;
    assert_eq!(state.candidates[0].status, CandidateStatus::Confirmed);
    let history = app
        .state
        .store
        .list_state_changes(&pid, None, 200)
        .await
        .unwrap();
    assert_eq!(
        history
            .changes
            .iter()
            .filter(|c| c.change_type == "candidate_decided")
            .count(),
        1
    );

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn human_knowledge_verification_revisions_and_overview() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_waiting("awaiting_user", "等待"));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("核验测试")
                .text("notes.txt", "alpha\n")
                .text("other.txt", "beta\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(&pid, "初始等待", Duration::from_secs(15), |st| {
            st.problem.status == ProblemStatus::WaitingUser
        })
        .await;
    let material_id = st
        .materials
        .iter()
        .find(|m| m.filename == "notes.txt")
        .expect("notes material")
        .id
        .clone();
    let other_material_id = st
        .materials
        .iter()
        .find(|m| m.filename == "other.txt")
        .expect("other material")
        .id
        .clone();

    let mut add = plan_conclusion("记录事实", &[]);
    add.state_updates = Some(StateUpdates {
        add_facts: vec![knowledge_input(
            "可核验事实",
            &[&format!("material:{material_id}")],
        )],
        ..StateUpdates::default()
    });
    planner.push_plan(add);
    app.message(&pid, "添加事实", false, false).await;
    let st = app
        .wait_state(&pid, "事实写入", Duration::from_secs(15), |st| {
            st.knowledge.iter().any(|k| k.text == "可核验事实")
        })
        .await;
    let fact = st
        .knowledge
        .iter()
        .find(|k| k.text == "可核验事实")
        .expect("fact");
    assert_eq!(fact.revision, 1);
    assert_eq!(fact.verification, "unverified");

    let url = format!("/api/problems/{pid}/knowledge/{}/verification", fact.id);

    // Missing expected_revision -> 428; missing valid evidence -> 409.
    let (status, body) = app
        .post_json_raw(
            &url,
            &json!({"action": "verify", "reason": "人工确认", "evidence_refs": [format!("material:{material_id}")]}),
        )
        .await;
    assert_eq!(status, 428, "{body}");
    assert_eq!(err_code(&body), "precondition_required");
    let (status, body) = app
        .post_json_raw(
            &url,
            &json!({"action": "verify", "reason": "人工确认", "expected_revision": 1, "evidence_refs": ["source:only-label"]}),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(err_code(&body), "verification_evidence_required");
    // Supporting evidence from a different material is outside the declared
    // scope and must be rejected (T02).
    let (status, body) = app
        .post_json_raw(
            &url,
            &json!({
                "action": "verify",
                "reason": "用另一份材料核验",
                "expected_revision": 1,
                "evidence_refs": [format!("material:{other_material_id}")]
            }),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(err_code(&body), "verification_scope_mismatch");

    // Valid verify -> revision 2; replay is idempotent.
    let verify_body = json!({
        "request_id": "verify-req-1",
        "action": "verify",
        "reason": "人工确认材料内容",
        "expected_revision": 1,
        "evidence_refs": [format!("material:{material_id}")]
    });
    let (status, body) = app.post_json_raw(&url, &verify_body).await;
    assert_eq!(status, 200, "{body}");
    let (status, _) = app.post_json_raw(&url, &verify_body).await;
    assert_eq!(status, 200);
    let st = app.get_state(&pid).await;
    let fact = st
        .knowledge
        .iter()
        .find(|k| k.text == "可核验事实")
        .unwrap();
    assert_eq!(fact.verification, "verified");
    assert_eq!(fact.revision, 2);
    assert!(
        st.state.facts.iter().any(|f| f == "可核验事实"),
        "verified current-project knowledge enters strict facts"
    );
    assert!(
        !st.state.claims.iter().any(|c| c == "可核验事实"),
        "verified fact leaves the claims list"
    );
    let history = app
        .state
        .store
        .list_state_changes(&pid, None, 200)
        .await
        .unwrap();
    assert_eq!(
        history
            .changes
            .iter()
            .filter(|c| c.change_type == "knowledge_verified")
            .count(),
        1,
        "replay must not append another verification change"
    );

    // Stale page -> 409.
    let (status, body) = app
        .post_json_raw(
            &url,
            &json!({
                "action": "dispute",
                "reason": "旧页面",
                "expected_revision": 1,
                "evidence_refs": [format!("material:{material_id}")]
            }),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(err_code(&body), "stale_knowledge_revision");

    // Dispute at revision 2 -> revision 3, appears in open questions.
    let (status, body) = app
        .post_json_raw(
            &url,
            &json!({
                "action": "dispute",
                "reason": "另一份材料提出争议，但不应扩大声明范围",
                "expected_revision": 2,
                "evidence_refs": [format!("material:{other_material_id}")]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let st = app.get_state(&pid).await;
    let fact = st
        .knowledge
        .iter()
        .find(|k| k.text == "可核验事实")
        .unwrap();
    assert_eq!(fact.verification, "disputed");
    assert_eq!(fact.revision, 3);
    assert!(fact.evidence_refs.iter().any(|e| e.kind == "material"));
    let scoped_materials = fact.material_scope["materials"].as_array().unwrap();
    assert_eq!(scoped_materials.len(), 1);
    assert_eq!(
        scoped_materials[0]["id"].as_str(),
        Some(material_id.as_str()),
        "contradicting out-of-range material must not expand material scope"
    );
    assert!(
        !st.state.facts.iter().any(|f| f == "可核验事实")
            && !st.state.claims.iter().any(|c| c == "可核验事实"),
        "disputed knowledge must be removed from both facts and claims immediately"
    );
    let (_, raw) = app.get_raw(&format!("/api/problems/{pid}/overview")).await;
    let overview: ProblemOverview = serde_json::from_value(raw).unwrap();
    assert!(overview.open_questions.data["disputed_or_refuted"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["text"] == "可核验事实"));

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn message_while_waiting_records_status_change_and_resolves_matching_blocker() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_waiting("awaiting_user", "等待补充"));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(CreateReq::new("消息恢复审计").text("notes.txt", "alpha\n"))
        .await;
    let pid = created.problem_id.clone();
    app.wait_state(&pid, "初始等待", Duration::from_secs(15), |st| {
        st.problem.status == ProblemStatus::WaitingUser
    })
    .await;
    let (_, raw) = app.get_raw(&format!("/api/problems/{pid}/overview")).await;
    let overview: ProblemOverview = serde_json::from_value(raw).unwrap();
    let blocker_id = overview.open_questions.data["open_blockers"][0]["blocker_id"]
        .as_str()
        .expect("blocker id")
        .to_string();

    planner.push_plan(plan_waiting("awaiting_user", "再次等待"));
    let after_message = app.message(&pid, "补充一条新消息", false, false).await;
    assert_eq!(after_message.problem.status, ProblemStatus::Running);
    let st = app
        .wait_state(
            &pid,
            "处理消息后再次等待",
            Duration::from_secs(15),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() >= 2
                    && st.messages.iter().all(|m| m.processed_round.is_some())
            },
        )
        .await;
    assert_eq!(st.messages.len(), 1);
    let history = app
        .state
        .store
        .list_state_changes(&pid, None, 200)
        .await
        .unwrap();
    let auto = history
        .changes
        .iter()
        .find(|c| {
            c.change_type == "status_changed"
                && c.reason_code.as_deref() == Some("auto_resume_message")
        })
        .expect("auto_resume_message status change recorded");
    let resolved = history
        .changes
        .iter()
        .find(|c| c.change_type == "blocker_resolved" && c.entity_id == blocker_id)
        .expect("original blocker resolved");
    assert_eq!(resolved.reason_code.as_deref(), Some("auto_resume_message"));
    assert_eq!(resolved.change_set_id, auto.change_set_id);
    // Only the new waiting condition remains open.
    let (_, raw) = app.get_raw(&format!("/api/problems/{pid}/overview")).await;
    let overview: ProblemOverview = serde_json::from_value(raw).unwrap();
    let open = overview.open_questions.data["open_blockers"]
        .as_array()
        .unwrap();
    assert_eq!(open.len(), 1);
    assert_ne!(open[0]["blocker_id"], Value::String(blocker_id));

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn projection_invalidates_immediately_on_target_and_material_version_changes() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_waiting("awaiting_user", "等待"));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(CreateReq::new("投影失效测试").text("notes.txt", "alpha\n"))
        .await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(&pid, "初始等待", Duration::from_secs(15), |st| {
            st.problem.status == ProblemStatus::WaitingUser
        })
        .await;
    let material_id = st.materials[0].id.clone();

    let mut add = plan_conclusion("记录可核验事实", &[]);
    add.state_updates = Some(StateUpdates {
        add_facts: vec![knowledge_input(
            "材料中的事实",
            &[&format!("material:{material_id}")],
        )],
        ..StateUpdates::default()
    });
    planner.push_plan(add);
    app.message(&pid, "添加事实", false, false).await;
    let st = app
        .wait_state(&pid, "事实写入", Duration::from_secs(15), |st| {
            st.knowledge.iter().any(|k| k.text == "材料中的事实")
        })
        .await;
    let fact_id = st
        .knowledge
        .iter()
        .find(|k| k.text == "材料中的事实")
        .unwrap()
        .id
        .clone();
    let (status, body) = app
        .post_json_raw(
            &format!("/api/problems/{pid}/knowledge/{fact_id}/verification"),
            &json!({
                "action": "verify",
                "reason": "材料核对",
                "expected_revision": 1,
                "evidence_refs": [format!("material:{material_id}")]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let verified = app.get_state(&pid).await;
    assert!(verified.state.facts.iter().any(|f| f == "材料中的事实"));

    // Target update invalidates old-project facts immediately, even though no
    // new model round has committed yet (gate the next round deterministically).
    planner.push_gated_plan(empty_plan());
    let updated = app.set_target(&pid, "新目标").await;
    assert_eq!(updated.problem.target_revision, 2);
    assert!(
        !updated.state.facts.iter().any(|f| f == "材料中的事实"),
        "old project facts must disappear immediately after target change"
    );
    let st = app.get_state(&pid).await;
    assert!(st.state.claims.is_empty());
    let old_item = st
        .knowledge
        .iter()
        .find(|k| k.id == fact_id)
        .expect("old knowledge history remains");
    assert_eq!(old_item.project_revision, 1);
    planner.release_one();
    app.shutdown().await;

    // Material version change invalidates a verified fact whose fixed scope
    // points at the older version.
    let planner2 = ScriptedPlanner::new();
    planner2.push_plan(plan_waiting("awaiting_user", "等待"));
    let app2 = TestApp::with_scripted(planner2.clone(), |_| {}).await;
    let created2 = app2
        .create(CreateReq::new("材料版本投影").text("notes.txt", "alpha\n"))
        .await;
    let pid2 = created2.problem_id.clone();
    let st2 = app2
        .wait_state(&pid2, "初始等待", Duration::from_secs(15), |st| {
            st.problem.status == ProblemStatus::WaitingUser
        })
        .await;
    let mat2 = st2.materials[0].id.clone();
    let mut add2 = plan_conclusion("记录事实", &[]);
    add2.state_updates = Some(StateUpdates {
        add_facts: vec![knowledge_input(
            "旧版本事实",
            &[&format!("material:{mat2}")],
        )],
        ..StateUpdates::default()
    });
    planner2.push_plan(add2);
    app2.message(&pid2, "添加事实", false, false).await;
    let st2 = app2
        .wait_state(&pid2, "事实写入", Duration::from_secs(15), |st| {
            st.knowledge.iter().any(|k| k.text == "旧版本事实")
        })
        .await;
    let fid2 = st2
        .knowledge
        .iter()
        .find(|k| k.text == "旧版本事实")
        .unwrap()
        .id
        .clone();
    let (status, body) = app2
        .post_json_raw(
            &format!("/api/problems/{pid2}/knowledge/{fid2}/verification"),
            &json!({
                "action": "verify",
                "reason": "材料核对",
                "expected_revision": 1,
                "evidence_refs": [format!("material:{mat2}")]
            }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(app2
        .get_state(&pid2)
        .await
        .state
        .facts
        .iter()
        .any(|f| f == "旧版本事实"));
    planner2.push_gated_plan(empty_plan());
    let uploaded = app2
        .upload(&pid2, UploadReq::new().text("notes.txt", "alpha v2\n"))
        .await;
    assert!(
        !uploaded.state.facts.iter().any(|f| f == "旧版本事实"),
        "new material version must invalidate facts scoped to the old version"
    );
    planner2.release_one();
    app2.shutdown().await;
}
