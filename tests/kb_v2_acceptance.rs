//! KB V2 acceptance mechanisms:
//! - T10 returned/presented/cited independent audit counts
//! - T03/T08 historical fixed-version resolution (no version substitution)
//! - legacy snapshot mapping to `legacy_unresolved` excerpts
//! - approval gate for release packages

mod common;

use baton::config::{FingerprintConfig, FingerprintMode};
use baton::fingerprint::FingerprintService;
use baton::store::Store;
use baton::types::*;
use baton::util::{canonical_json, now_rfc3339, sha256_hex};
use common::*;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;

fn kb_entry(id: &str, summary: &str) -> Value {
    json!({
        "id": id,
        "title": format!("Title {id}"),
        "summary": summary,
        "source": format!("https://example.invalid/{id}"),
        "keywords": [id],
        "excerpt": format!("excerpt {summary}"),
    })
}

/// Write a release directory with optional `kb_meta` and CURRENT only when
/// `set_current` is true.
fn write_release(
    root: &Path,
    release_id: &str,
    entries: &[(String, Value)],
    approval_scope: &str,
    set_current: bool,
) -> String {
    let dir = root.join("releases").join(release_id);
    fs::create_dir_all(&dir).unwrap();
    let mut kb_text = String::new();
    for (kb_id, base) in entries {
        let mut value = base.clone();
        if let Some(obj) = value.as_object_mut() {
            obj.insert(
                "kb_meta".to_string(),
                json!({
                    "catalog_id": "cat-test",
                    "release_id": release_id,
                    "revision": 1,
                    "content_sha256": sha256_hex(canonical_json(base).as_bytes()),
                }),
            );
            assert_eq!(obj.get("id").and_then(Value::as_str), Some(kb_id.as_str()));
        }
        kb_text.push_str(&canonical_json(&value));
        kb_text.push('\n');
    }
    let bytes = kb_text.as_bytes();
    let kb_sha = sha256_hex(bytes);
    let mut manifest = json!({
        "release_id": release_id,
        "catalog_id": "cat-test",
        "kb_file": "kb.jsonl",
        "kb_sha256": kb_sha,
        "entries_count": entries.len(),
        "policy_version": "p1",
        "created_at": "2026-12-22T00:00:00Z",
        "external_share_allowed": false,
        "files": [{"path": "kb.jsonl", "sha256": kb_sha, "bytes": bytes.len()}],
    });
    let hash = sha256_hex(canonical_json(&manifest).as_bytes());
    manifest["manifest_sha256"] = Value::String(hash.clone());
    fs::write(dir.join("kb.jsonl"), bytes).unwrap();
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("APPROVED.json"),
        json!({
            "release_id": release_id,
            "manifest_sha256": hash,
            "approved_by": "test-admin",
            "approved_scope": approval_scope,
        })
        .to_string(),
    )
    .unwrap();
    if set_current {
        fs::write(
            root.join("CURRENT"),
            json!({"release_id": release_id, "manifest_sha256": hash}).to_string(),
        )
        .unwrap();
    }
    hash
}

fn reference_input(
    ref_id: &str,
    release_id: &str,
    kb_id: &str,
    revision: i64,
    record_type: &str,
    excerpt: Option<&str>,
    legacy: bool,
) -> KbReferenceInput {
    KbReferenceInput {
        ref_id: Some(ref_id.to_string()),
        catalog_id: if legacy {
            "legacy_unresolved".to_string()
        } else {
            "cat-test".to_string()
        },
        kb_id: kb_id.to_string(),
        kb_revision: revision,
        content_sha256: "a".repeat(64),
        release_id: release_id.to_string(),
        relation: "context".to_string(),
        applicability: "unknown".to_string(),
        reason: None,
        fingerprint_id: None,
        run_id: None,
        record_type: record_type.to_string(),
        display_excerpt_sha256: None,
        truncated: false,
        legacy_unresolved: legacy,
        display_excerpt: excerpt.map(str::to_string),
    }
}

async fn new_problem_with_store() -> (TestApp, String) {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_waiting("awaiting_user", "等待"));
    let app = TestApp::with_scripted(planner, |_| {}).await;
    let created = app
        .create(CreateReq::new("KB 引用测试").text("notes.txt", "alpha\n"))
        .await;
    let pid = created.problem_id.clone();
    app.wait_state(&pid, "等待", Duration::from_secs(15), |st| {
        st.problem.status == ProblemStatus::WaitingUser
    })
    .await;
    (app, pid)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t10_returned_presented_cited_are_independently_counted() {
    let (app, pid) = new_problem_with_store().await;
    let now = now_rfc3339();
    // 10 returned candidates persisted in fingerprint candidate snapshots.
    let candidates: Vec<Value> = (0..10)
        .map(|i| {
            json!({
                "kb_id": format!("kb-{i}"),
                "title": format!("Title {i}"),
                "score": 0.9 - i as f64 * 0.01,
                "source": format!("https://example.invalid/{i}"),
                "excerpt": format!("excerpt {i}"),
                "matched_fields": ["local-model"],
                "kb_ref": {
                    "catalog_id": "cat-test",
                    "kb_id": format!("kb-{i}"),
                    "revision": 1,
                    "content_sha256": "a".repeat(64),
                    "release_id": "r1"
                }
            })
        })
        .collect();
    app.state
        .store
        .with_tx({
            let pid = pid.clone();
            let now = now.clone();
            move |tx| {
                tx.execute(
                    "INSERT INTO fingerprints(id, problem_id, material_id, kind, task_id, attempt_id, status, backend, candidates_json, created_at)
                     VALUES ('fp1', ?1, NULL, 'initial', NULL, NULL, 'ok', 'local', ?2, ?3)",
                    rusqlite::params![pid, serde_json::to_string(&candidates).unwrap(), now],
                )?;
                Ok(())
            }
        })
        .await
        .unwrap();
    // 3 presented references recorded in kb_references.
    for i in 0..3 {
        app.state
            .store
            .record_kb_reference(
                &pid,
                reference_input(
                    &format!("presented-{i}"),
                    "r1",
                    &format!("kb-{i}"),
                    1,
                    "presented",
                    Some(&format!("excerpt {i}")),
                    false,
                ),
            )
            .await
            .unwrap();
    }
    // One prepared-only reference must not count as presented.
    app.state
        .store
        .record_kb_reference(
            &pid,
            reference_input(
                "prepared-0",
                "r1",
                "kb-9",
                1,
                "prepared",
                Some("excerpt 9"),
                false,
            ),
        )
        .await
        .unwrap();
    // 1 explicitly cited in a conclusion evidence list.
    app.state
        .store
        .with_tx({
            let pid = pid.clone();
            let now = now.clone();
            move |tx| {
                tx.execute(
                    "INSERT INTO conclusions(id, problem_id, content, evidence_json, created_at)
                     VALUES ('c1', ?1, '结论', ?2, ?3)",
                    rusqlite::params![
                        pid,
                        serde_json::to_string(&vec!["kb_ref:presented-0"]).unwrap(),
                        now
                    ],
                )?;
                Ok(())
            }
        })
        .await
        .unwrap();
    let (status, body) = app
        .get_raw(&format!("/api/problems/{pid}/kb-references/audit"))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["returned"], 10);
    assert_eq!(body["pinned_returned"], 10);
    assert_eq!(body["presented"], 3);
    assert_eq!(body["prepared"], 1);
    assert_eq!(body["cited"], 1);
    assert_eq!(body["coverage"], "provided_records_only");
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn historical_reference_resolution_never_substitutes_current_version() {
    let (app, pid) = new_problem_with_store().await;
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("pack");
    write_release(
        &root,
        "r3",
        &[("kb-a".to_string(), kb_entry("kb-a", "version 3 content"))],
        "local_reference",
        false,
    );
    write_release(
        &root,
        "r10",
        &[("kb-a".to_string(), kb_entry("kb-a", "version 10 content"))],
        "local_reference",
        true,
    );
    let config = FingerprintConfig {
        mode: FingerprintMode::Local,
        kb_path: root.clone(),
        ..FingerprintConfig::default()
    };
    let store: &Store = &app.state.store;
    // Reference fixed to r3 while CURRENT is r10.
    let r3 = store
        .record_kb_reference(
            &pid,
            reference_input(
                "ref-r3",
                "r3",
                "kb-a",
                3,
                "cited",
                Some("old excerpt"),
                false,
            ),
        )
        .await
        .unwrap();
    let resolution = baton::fingerprint::resolve_reference(&config, &r3, true);
    assert_eq!(resolution.status, "available");
    assert_eq!(resolution.revision, Some(3));
    let content = resolution.content.expect("archived content");
    assert_eq!(content.summary.as_deref(), Some("version 3 content"));
    assert_ne!(content.summary.as_deref(), Some("version 10 content"));

    // Missing archived entry with stored excerpt -> excerpt_only.
    let r3_missing = store
        .record_kb_reference(
            &pid,
            reference_input(
                "ref-r3-missing",
                "r3",
                "kb-absent",
                3,
                "cited",
                Some("saved old excerpt"),
                false,
            ),
        )
        .await
        .unwrap();
    let resolution = baton::fingerprint::resolve_reference(&config, &r3_missing, true);
    assert_eq!(resolution.status, "excerpt_only");
    assert_eq!(
        resolution.content.unwrap().excerpt.as_deref(),
        Some("saved old excerpt")
    );

    // Missing release without excerpt -> missing.
    let r99 = store
        .record_kb_reference(
            &pid,
            reference_input("ref-r99", "r99", "kb-a", 4, "cited", None, false),
        )
        .await
        .unwrap();
    assert_eq!(
        baton::fingerprint::resolve_reference(&config, &r99, true).status,
        "missing"
    );

    // Legacy snapshot -> legacy_unresolved with old excerpt.
    let legacy = store
        .record_kb_reference(
            &pid,
            reference_input(
                "ref-legacy",
                "legacy_unresolved",
                "kb-a",
                0,
                "returned",
                Some("legacy excerpt"),
                true,
            ),
        )
        .await
        .unwrap();
    let resolution = baton::fingerprint::resolve_reference(&config, &legacy, true);
    assert_eq!(resolution.status, "legacy_unresolved");
    assert_eq!(
        resolution.content.unwrap().excerpt.as_deref(),
        Some("legacy excerpt")
    );

    // Unauthorized reader gets forbidden without content/metadata.
    let forbidden = baton::fingerprint::resolve_reference(&config, &r3, false);
    assert_eq!(forbidden.status, "forbidden");
    assert!(forbidden.content.is_none());
    assert!(forbidden.kb_id.is_none());

    // Revision-scoped revocation withdraws v3 history but not the current v10
    // reference; rollback/revocation is independent per version.
    let r10 = store
        .record_kb_reference(
            &pid,
            reference_input("ref-r10", "r10", "kb-a", 10, "cited", None, false),
        )
        .await
        .unwrap();
    fs::write(
        root.join("policy.json"),
        json!({
            "policy_version": "p2",
            "revoked_ids": ["kb-a@3"],
            "external_share_allowed": false
        })
        .to_string(),
    )
    .unwrap();
    let withdrawn = baton::fingerprint::resolve_reference(&config, &r3, true);
    assert_eq!(withdrawn.status, "withdrawn");
    assert!(withdrawn.note.unwrap().contains("撤回"));
    let current_ref = baton::fingerprint::resolve_reference(&config, &r10, true);
    assert_eq!(current_ref.status, "available");
    assert_eq!(
        current_ref.content.unwrap().summary.as_deref(),
        Some("version 10 content")
    );
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_fingerprint_candidates_map_to_idempotent_unresolved_excerpts() {
    let (app, pid) = new_problem_with_store().await;
    let now = now_rfc3339();
    let legacy_candidates = json!([
        {"kb_id": "ctfwiki:rsa", "title": "RSA", "score": 0.8, "source": "old", "excerpt": "old rsa excerpt"},
        {"kb_id": "ctfskill:crypto", "title": "Crypto", "score": 0.7, "source": "old", "excerpt": "old crypto excerpt"}
    ]);
    app.state
        .store
        .with_tx({
            let pid = pid.clone();
            let now = now.clone();
            move |tx| {
                tx.execute(
                    "INSERT INTO fingerprints(id, problem_id, material_id, kind, task_id, attempt_id, status, backend, candidates_json, created_at)
                     VALUES ('fp-legacy', ?1, NULL, 'initial', NULL, NULL, 'ok', 'local', ?2, ?3)",
                    rusqlite::params![pid, serde_json::to_string(&legacy_candidates).unwrap(), now],
                )?;
                Ok(())
            }
        })
        .await
        .unwrap();
    let imported = app
        .state
        .store
        .import_legacy_kb_excerpts(&pid)
        .await
        .unwrap();
    assert_eq!(imported, 2);
    let again = app
        .state
        .store
        .import_legacy_kb_excerpts(&pid)
        .await
        .unwrap();
    assert_eq!(again, 0, "legacy import must be idempotent");
    let refs = app.state.store.list_kb_references(&pid).await.unwrap();
    assert_eq!(refs.len(), 2);
    assert!(refs.iter().all(|r| r.legacy_unresolved
        && r.display_excerpt.is_some()
        && r.release_id == "legacy_unresolved"));
    let cfg = FingerprintConfig::default();
    let resolution = baton::fingerprint::resolve_reference(&cfg, &refs[0], true);
    assert_eq!(resolution.status, "legacy_unresolved");
    assert!(resolution.content.unwrap().excerpt.unwrap().contains("old"));
    app.shutdown().await;
}

#[tokio::test]
async fn release_loader_requires_approved_local_reference_scope() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("pack");
    write_release(
        &root,
        "r-pending",
        &[("kb-a".to_string(), kb_entry("kb-a", "alpha"))],
        "pending_review",
        true,
    );
    let config = FingerprintConfig {
        mode: FingerprintMode::Local,
        kb_path: root.clone(),
        ..FingerprintConfig::default()
    };
    let service = FingerprintService::new(&config);
    let err = service
        .test_connection()
        .await
        .expect_err("pending approval rejected");
    assert_eq!(err.0, ModuleStatus::Error);
    assert!(
        err.1.contains("未批准") || err.1.contains("未获批准"),
        "{}",
        err.1
    );

    write_release(
        &root,
        "r-approved",
        &[("kb-a".to_string(), kb_entry("kb-a", "alpha"))],
        "local_reference",
        true,
    );
    let service = FingerprintService::new(&config);
    let result = service.match_text("kb-a", &SharePolicy::default()).await;
    assert_eq!(result.status, ModuleStatus::Ok, "{result:?}");
    let candidate = result.candidates.first().expect("kb-a candidate");
    let identity = candidate.kb_ref.as_ref().expect("release fixed identity");
    assert_eq!(identity.release_id, "r-approved");
    assert_eq!(identity.catalog_id, "cat-test");
    assert_eq!(identity.kb_id, "kb-a");
    let status = service.kb_load_status();
    assert_eq!(status.state, "release");
    assert_eq!(status.release_id.as_deref(), Some("r-approved"));
}
