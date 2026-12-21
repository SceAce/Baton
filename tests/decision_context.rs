//! Integration test: initial/task fingerprints, report conflicts and shared
//! sources actually reach the planner's `DecisionContext`, bounded and
//! sanitized with the problem's share policy.

mod common;

use baton::types::*;
use common::*;
use serde_json::json;
use std::time::Duration;

const PRIVATE_MARKER: &str = "PRIVATE_MARKER_CTX_INT";
const CANDIDATE_FLAG: &str = "flag{ctx_integration_candidate}";
const KB_SOURCE_URL: &str = "https://example.invalid/shared-origin";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn planner_context_carries_fingerprints_conflicts_and_shared_sources() {
    let dir = tempfile::TempDir::new().unwrap();
    let kb_path = dir.path().join("kb.jsonl");
    std::fs::write(
        &kb_path,
        format!(
            "{}\n",
            json!({
                "id": "kb-ctx",
                "title": format!("Base64 文本分析 {PRIVATE_MARKER}"),
                "summary": "s",
                "source": KB_SOURCE_URL,
                "keywords": ["base64", "文本分析"],
                "excerpt": format!(
                    "摘录 {PRIVATE_MARKER} {CANDIDATE_FLAG} {}",
                    "长".repeat(600)
                )
            })
        ),
    )
    .unwrap();
    let kb_for_cfg = kb_path.clone();

    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req(
            "左侧计数",
            &format!(
                "printf '%s\\n' 'answer=left {PRIVATE_MARKER} {CANDIDATE_FLAG}' '{KB_SOURCE_URL}'"
            ),
            vec![req("notes.txt")],
        ),
        shell_spec_req(
            "右侧计数",
            "printf '%s\\n' 'answer=right'",
            vec![req("notes.txt")],
        ),
    ]));

    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        cfg.fingerprint.kb_path = kb_for_cfg;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("分析 base64 文本与冲突答案")
                .title("上下文参考段")
                .text("notes.txt", "base64 文本分析 行数 alpha beta alpha\n")
                .markers(&[PRIVATE_MARKER]),
        )
        .await;
    let pid = created.problem_id.clone();

    let _ = app
        .wait_state(
            &pid,
            "指纹、冲突与共同出处均生成",
            Duration::from_secs(30),
            |st| {
                st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
                    && st.conflicts.len() == 1
                    && st
                        .sources
                        .iter()
                        .any(|s| s.url.as_deref() == Some(KB_SOURCE_URL) && s.shared)
            },
        )
        .await;
    quiet_ms(200).await;

    let contexts = planner.contexts();
    assert!(
        contexts.len() >= 2,
        "expected initial round + report-related rounds, got {}",
        contexts.len()
    );

    // Initial fingerprint summary reaches the first decision context.
    let initial = &contexts[0];
    let fp = initial
        .fingerprints
        .iter()
        .find(|fp| fp.kb_id.as_deref() == Some("kb-ctx"))
        .unwrap_or_else(|| panic!("initial fingerprint missing: {:?}", initial.fingerprints));
    assert_eq!(fp.kind, "initial");
    assert_eq!(
        fp.material_id.as_deref(),
        Some(created.state.materials[0].id.as_str())
    );
    assert_eq!(fp.filename.as_deref(), Some("notes.txt"));
    assert_eq!(fp.backend, "local-keyword");
    assert!(fp.excerpt.as_deref().unwrap().chars().count() <= 400);
    assert_eq!(fp.source.as_deref(), Some(KB_SOURCE_URL));

    // A later context carries the conflict and the shared source.
    let last = contexts.last().unwrap();
    let conflict = last
        .conflicts
        .iter()
        .find(|c| c.key == "answer")
        .unwrap_or_else(|| panic!("conflict missing from context: {:?}", last.conflicts));
    assert_eq!(conflict.status, "pending");
    assert_eq!(conflict.sides.len(), 2);
    assert!(conflict.sides.iter().any(|s| s.value.starts_with("left")));
    assert!(conflict.sides.iter().any(|s| s.value == "right"));

    let source = last
        .sources
        .iter()
        .find(|s| s.url.as_deref() == Some(KB_SOURCE_URL))
        .unwrap_or_else(|| panic!("shared source missing: {:?}", last.sources));
    assert!(source.shared, "fingerprint + report share the same origin");
    assert!(source.independent_evidence_count >= 2);
    assert!(source.kinds.iter().any(|k| k == "fingerprint"));
    assert!(source.kinds.iter().any(|k| k == "report"));

    // Sanitization: private marker and candidate raw values never appear in
    // any decision context, including fingerprint/conflict/source text.
    for (index, ctx) in contexts.iter().enumerate() {
        let serialized = serde_json::to_string(ctx).unwrap();
        assert!(
            !serialized.contains(PRIVATE_MARKER),
            "private marker leaked into context #{index}"
        );
        assert!(
            !serialized.contains(CANDIDATE_FLAG),
            "candidate flag leaked into context #{index}"
        );
    }
    let last_json = serde_json::to_string(last).unwrap();
    assert!(last_json.contains("[REDACTED_PRIVATE]"));
    assert!(last_json.contains("[REDACTED_CANDIDATE]"));

    app.shutdown().await;
}
