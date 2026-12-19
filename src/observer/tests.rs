//! Offline tests for the Observer module.
//!
//! Every test uses a temporary `Store`, minimal SQL fixtures for
//! problem/task/attempt/report rows, and local files only. No network access is
//! performed and no real candidate or secret is used.

use super::{
    CandidateIngestOutcome, ObserverProcessReport, ObserverService, MAX_EXCERPT_CHARS,
    MAX_LOG_BYTES, MAX_LOG_LINES,
};
use crate::error::AppResult;
use crate::store::Store;
use crate::types::{
    Blocker, CandidateEvent, CandidateFinding, CandidateStatus, CandidateView, CapabilitiesView,
    CapabilityModuleView, ProblemState, ProblemStatus, TaskStatus,
};
use crate::util::sha256_hex;
use rusqlite::params;
use serde_json::json;
use std::sync::Arc;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Fixture helpers
// ---------------------------------------------------------------------------

/// Deterministic, strictly increasing RFC3339 timestamp (millisecond resolution).
fn ts(seq: u64) -> String {
    let millis = seq % 1000;
    let secs = (seq / 1000) % 60;
    let mins = (seq / 60_000) % 60;
    format!("2026-01-01T00:{mins:02}:{secs:02}.{millis:03}Z")
}

fn short(value: &str) -> String {
    sha256_hex(value.as_bytes()).chars().take(12).collect()
}

fn test_capabilities() -> CapabilitiesView {
    CapabilitiesView {
        version: "0.1.0-test".to_string(),
        workflow: CapabilityModuleView {
            mode: "mock".to_string(),
            configured: true,
            detail: None,
        },
        fingerprint: CapabilityModuleView {
            mode: "local".to_string(),
            configured: true,
            detail: None,
        },
        search: CapabilityModuleView {
            mode: "unconfigured".to_string(),
            configured: false,
            detail: None,
        },
        dialogue: CapabilityModuleView {
            mode: "unconfigured".to_string(),
            configured: false,
            detail: None,
        },
        max_workers: 5,
        max_upload_bytes: 1024 * 1024,
        max_files_per_upload: 8,
        event_retention: None,
        supported_extensions: vec!["txt".to_string()],
    }
}

#[derive(Default)]
struct ReportContent {
    summary: String,
    known: Vec<String>,
    unknown: Vec<String>,
    blockers: Vec<Blocker>,
    candidates: Vec<CandidateFinding>,
    error: Option<String>,
    observer_processed: bool,
}

impl ReportContent {
    fn summary(summary: &str) -> Self {
        Self {
            summary: summary.to_string(),
            ..Self::default()
        }
    }
}

struct ReportSeed {
    problem_id: String,
    task_id: String,
    attempt_id: String,
    report_id: String,
    log_path: Option<String>,
    material_versions: Vec<String>,
    created_at: String,
    content: ReportContent,
}

impl ReportSeed {
    fn new(problem_id: &str, task_id: &str, attempt_id: &str, report_id: &str) -> Self {
        Self {
            problem_id: problem_id.to_string(),
            task_id: task_id.to_string(),
            attempt_id: attempt_id.to_string(),
            report_id: report_id.to_string(),
            log_path: None,
            material_versions: Vec::new(),
            created_at: ts(0),
            content: ReportContent::default(),
        }
    }

    fn log_path(mut self, log_path: &str) -> Self {
        self.log_path = Some(log_path.to_string());
        self
    }

    fn materials(mut self, ids: &[&str]) -> Self {
        self.material_versions = ids.iter().map(|id| id.to_string()).collect();
        self
    }

    fn created_at(mut self, created_at: &str) -> Self {
        self.created_at = created_at.to_string();
        self
    }

    fn content(mut self, content: ReportContent) -> Self {
        self.content = content;
        self
    }
}

fn blocker(message: &str) -> Blocker {
    Blocker {
        code: "stuck".to_string(),
        message: message.to_string(),
        name: None,
        sha256: None,
        expected_version: None,
    }
}

fn finding(value: &str) -> CandidateFinding {
    CandidateFinding {
        value: value.to_string(),
        location: None,
        excerpt: None,
    }
}

fn candidate_event(event_id: &str, problem_id: &str, value: &str) -> CandidateEvent {
    CandidateEvent {
        event_id: event_id.to_string(),
        problem_id: problem_id.to_string(),
        value: value.to_string(),
        task_id: None,
        attempt_id: None,
        report_id: None,
        log_path: None,
        line: None,
        excerpt: None,
        material_version_ids: Vec::new(),
        source_kind: "event".to_string(),
    }
}

struct Harness {
    dir: TempDir,
    store: Arc<Store>,
    service: ObserverService,
}

impl Harness {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path(), None).unwrap();
        let service = ObserverService::new(store.clone());
        Self {
            dir,
            store,
            service,
        }
    }

    fn data_dir(&self) -> &std::path::Path {
        self.dir.path()
    }

    async fn problem(&self, id: &str, status: &str) {
        let id = id.to_string();
        let title = format!("题目 {id}");
        let target = "提交 flag".to_string();
        let status = status.to_string();
        let now = ts(0);
        self.store
            .with_tx(move |tx| {
                tx.execute(
                    "INSERT INTO problems(id, title, target, status, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?5)",
                    params![id, title, target, status, now],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn material(&self, id: &str, problem_id: &str, version_no: i64, filename: &str) {
        let id = id.to_string();
        let problem_id = problem_id.to_string();
        let filename = filename.to_string();
        let sha = sha256_hex(id.as_bytes());
        let now = ts(0);
        self.store
            .with_tx(move |tx| {
                tx.execute(
                    "INSERT INTO materials(id, problem_id, version_no, filename, sha256, size, kind, mime, probe_json, share_allowed, created_at)
                     VALUES (?1,?2,?3,?4,?5,16,'text','text/plain','{}',0,?6)",
                    params![id, problem_id, version_no, filename, sha, now],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    fn write_log(&self, rel: &str, bytes: &[u8]) {
        let path = self.dir.path().join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, bytes).unwrap();
    }

    async fn seed_report(&self, seed: ReportSeed) {
        let ReportSeed {
            problem_id,
            task_id,
            attempt_id,
            report_id,
            log_path,
            material_versions,
            created_at,
            content,
        } = seed;
        let log_rel = log_path
            .unwrap_or_else(|| format!("problems/{problem_id}/attempts/{attempt_id}/attempt.log"));
        let workspace_path = format!("problems/{problem_id}/attempts/{attempt_id}");
        let known_json = serde_json::to_string(&content.known).unwrap();
        let unknown_json = serde_json::to_string(&content.unknown).unwrap();
        let blockers_json = serde_json::to_string(&content.blockers).unwrap();
        let candidates_json = serde_json::to_string(&content.candidates).unwrap();
        let material_versions_json = serde_json::to_string(&material_versions).unwrap();
        let observer_processed = if content.observer_processed {
            1i64
        } else {
            0i64
        };
        self.store
            .with_tx(move |tx| {
                tx.execute(
                    "INSERT INTO tasks(id, problem_id, dedupe_key, kind, title, status, current_attempt_id, attempt_count, created_at, updated_at)
                     VALUES (?1,?2,?3,'inspect',?4,'completed',?5,1,?6,?6)",
                    params![
                        task_id,
                        problem_id,
                        task_id,
                        task_id,
                        attempt_id,
                        created_at
                    ],
                )?;
                tx.execute(
                    "INSERT INTO task_attempts(id, task_id, problem_id, attempt_no, status, workspace_path, log_path, material_versions_json, report_id, created_at)
                     VALUES (?1,?2,?3,1,'completed',?4,?5,?6,?7,?8)",
                    params![
                        attempt_id,
                        task_id,
                        problem_id,
                        workspace_path,
                        log_rel,
                        material_versions_json,
                        report_id,
                        created_at
                    ],
                )?;
                tx.execute(
                    "INSERT INTO reports(id, problem_id, task_id, attempt_id, status, summary, known_json, unknown_json, blockers_json, candidates_json, error, late, processed_round, observer_processed, created_at)
                     VALUES (?1,?2,?3,?4,'completed',?5,?6,?7,?8,?9,?10,0,NULL,?11,?12)",
                    params![
                        report_id,
                        problem_id,
                        task_id,
                        attempt_id,
                        content.summary,
                        known_json,
                        unknown_json,
                        blockers_json,
                        candidates_json,
                        content.error,
                        observer_processed,
                        created_at
                    ],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn process(&self) -> ObserverProcessReport {
        self.service.process_pending().await.unwrap()
    }

    async fn state(&self, problem_id: &str) -> ProblemState {
        self.store
            .load_state(problem_id, test_capabilities())
            .await
            .unwrap()
    }

    async fn event_kinds(&self, problem_id: &str) -> Vec<String> {
        self.store
            .list_events(problem_id, 0)
            .await
            .unwrap()
            .events
            .into_iter()
            .map(|event| event.kind)
            .collect()
    }

    async fn event_count(&self, problem_id: &str, kind: &str) -> usize {
        self.event_kinds(problem_id)
            .await
            .iter()
            .filter(|k| k.as_str() == kind)
            .count()
    }

    async fn pending_ids(&self) -> Vec<String> {
        self.store
            .list_observer_pending_reports(10_000)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.report_id)
            .collect()
    }

    async fn report_processed(&self, report_id: &str) -> bool {
        let report_id = report_id.to_string();
        self.store
            .with_tx(move |tx| {
                let flag: i64 = tx.query_row(
                    "SELECT observer_processed FROM reports WHERE id=?1",
                    params![report_id],
                    |row| row.get(0),
                )?;
                Ok(flag != 0)
            })
            .await
            .unwrap()
    }

    async fn set_report_processed(&self, report_id: &str, processed: bool) {
        let report_id = report_id.to_string();
        let flag = if processed { 1i64 } else { 0i64 };
        self.store
            .with_tx(move |tx| {
                tx.execute(
                    "UPDATE reports SET observer_processed=?1 WHERE id=?2",
                    params![flag, report_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn candidate_event_ids(&self, problem_id: &str) -> Vec<String> {
        let problem_id = problem_id.to_string();
        self.store
            .with_tx(move |tx| {
                let mut stmt = tx.prepare(
                    "SELECT event_id FROM candidate_events WHERE problem_id=?1 ORDER BY event_id",
                )?;
                let rows = stmt.query_map(params![problem_id], |row| row.get::<_, String>(0))?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            })
            .await
            .unwrap()
    }
}

fn candidate<'a>(state: &'a ProblemState, value: &str) -> &'a CandidateView {
    state
        .candidates
        .iter()
        .find(|c| c.value == value)
        .unwrap_or_else(|| {
            panic!(
                "candidate {value:?} not found; present: {:?}",
                state
                    .candidates
                    .iter()
                    .map(|c| c.value.clone())
                    .collect::<Vec<_>>()
            )
        })
}

fn candidate_values(state: &ProblemState) -> Vec<String> {
    let mut values: Vec<String> = state.candidates.iter().map(|c| c.value.clone()).collect();
    values.sort();
    values
}

fn assert_app_err(result: AppResult<CandidateIngestOutcome>, status: u16, code: &str) {
    let err = result.expect_err("expected an error");
    assert_eq!(
        err.status, status,
        "unexpected status for error code {}",
        err.code
    );
    assert_eq!(err.code, code);
}

fn assert_all_pending(state: &ProblemState) {
    for cand in &state.candidates {
        assert_eq!(
            cand.status,
            CandidateStatus::Pending,
            "candidate {} must stay pending until a human decides",
            cand.value
        );
    }
}

// ---------------------------------------------------------------------------
// Mixed report text + attempt log + structured candidates
// ---------------------------------------------------------------------------

#[tokio::test]
async fn process_pending_detects_text_log_and_structured_candidates() {
    let h = Harness::new();
    h.problem("p1", "paused").await;
    h.material("m1", "p1", 1, "challenge.txt").await;

    let log_rel = "problems/p1/attempts/a1/attempt.log";
    let long_line = format!(
        "{} flag{{long_line_candidate}} {}",
        "x".repeat(150),
        "y".repeat(200)
    );
    let log_lines = [
        "boot ok".to_string(),
        "found flag{log_candidate} in output".to_string(),
        "second flag{log_candidate} on another line".to_string(),
        "CTF{placeholder}".to_string(),
        "DASCTF{test_flag_123} and flag{second_on_same_line}".to_string(),
        "FLAG{placeholder}".to_string(),
        long_line,
        "flag{repeat_same_line} then flag{repeat_same_line}".to_string(),
    ];
    let log = format!("{}\n", log_lines.join("\n"));
    h.write_log(log_rel, log.as_bytes());

    let content = ReportContent {
        summary: "intro line\nexample candidate: flag{demo_candidate} found; also flag{example} and flag{dup_text}"
            .to_string(),
        known: vec![
            "output included CTF{from_known}".to_string(),
            "flag{dup_text} also in known".to_string(),
        ],
        unknown: vec!["maybe DASCTF{from_unknown}".to_string()],
        blockers: vec![
            blocker("blocked by flag{from_blocker}"),
            blocker("also flag{from_error} in blocker"),
        ],
        candidates: vec![
            finding("flag{demo_candidate}"),
            CandidateFinding {
                value: "flag{structured_only}".to_string(),
                location: Some("stdout".to_string()),
                excerpt: Some("stdout: flag{structured_only}".to_string()),
            },
            CandidateFinding {
                value: "custom_candidate".to_string(),
                location: Some("stdout line 7".to_string()),
                excerpt: None,
            },
            finding("   "),
        ],
        error: Some("error shows flag{from_error}".to_string()),
        observer_processed: false,
    };

    let seed = ReportSeed::new("p1", "t1", "a1", "r1")
        .materials(&["m1"])
        .log_path(log_rel)
        .created_at(&ts(1))
        .content(content);
    h.seed_report(seed).await;
    assert_eq!(h.pending_ids().await, vec!["r1".to_string()]);

    let report = h.process().await;
    // log: 8 (line 8 repeats the same value twice -> one), findings: 3, text: 6.
    assert_eq!(
        report,
        ObserverProcessReport {
            reports_scanned: 1,
            detections: 17,
            new_candidates: 16,
            merged_sources: 1,
            skipped_replays: 0,
        }
    );

    let state = h.state("p1").await;
    assert_eq!(state.candidates.len(), 16);
    assert_all_pending(&state);
    assert!(h.pending_ids().await.is_empty());
    assert!(h.report_processed("r1").await);

    // Detection is independent of problem status and never touches workflow state.
    let problem = h.store.get_problem_record("p1").await.unwrap().unwrap();
    assert_eq!(problem.status, ProblemStatus::Paused);
    assert!(problem.outcome.is_none());
    assert_eq!(state.tasks.len(), 1);
    assert_eq!(state.tasks[0].status, TaskStatus::Completed);
    assert_eq!(state.reports.len(), 1);
    assert!(state.reports[0].summary.contains("flag{demo_candidate}"));
    assert!(state.conclusions.is_empty());
    assert!(state.messages.is_empty());
    assert_eq!(state.state.facts.len(), 0);

    // Log candidates keep 1-based line numbers, relative log path and context.
    let log_candidate = candidate(&state, "flag{log_candidate}");
    assert_eq!(log_candidate.material_versions, vec!["m1".to_string()]);
    assert_eq!(log_candidate.task_ids, vec!["t1".to_string()]);
    assert_eq!(log_candidate.report_ids, vec!["r1".to_string()]);
    assert_eq!(log_candidate.log_path.as_deref(), Some(log_rel));
    assert_eq!(log_candidate.log_line, Some(2));
    assert_eq!(
        log_candidate.excerpt.as_deref(),
        Some("found flag{log_candidate} in output")
    );
    let mut lines: Vec<Option<u32>> = log_candidate.sources.iter().map(|s| s.line).collect();
    lines.sort();
    assert_eq!(lines, vec![Some(2), Some(3)]);
    for source in &log_candidate.sources {
        assert_eq!(source.source_kind, "log");
        assert_eq!(source.log_path.as_deref(), Some(log_rel));
        assert_eq!(source.task_id.as_deref(), Some("t1"));
        assert_eq!(source.attempt_id.as_deref(), Some("a1"));
        assert_eq!(source.report_id.as_deref(), Some("r1"));
    }
    assert_eq!(
        log_candidate.sources[0].excerpt.as_deref(),
        Some("found flag{log_candidate} in output")
    );
    assert_eq!(
        log_candidate.sources[1].excerpt.as_deref(),
        Some("second flag{log_candidate} on another line")
    );

    // Example/placeholder-looking tokens are kept for human judgement.
    for value in [
        "CTF{placeholder}",
        "FLAG{placeholder}",
        "flag{example}",
        "flag{second_on_same_line}",
    ] {
        let cand = candidate(&state, value);
        assert!(cand
            .sources
            .iter()
            .any(|s| s.source_kind == "log" || s.source_kind == "report"));
    }

    // Same value on the same line appears once, at line 8.
    let repeat = candidate(&state, "flag{repeat_same_line}");
    assert_eq!(repeat.sources.len(), 1);
    assert_eq!(repeat.sources[0].line, Some(8));
    assert_eq!(
        repeat.sources[0].excerpt.as_deref(),
        Some("flag{repeat_same_line} then flag{repeat_same_line}")
    );

    // Long log lines keep the match in a truncated excerpt.
    let long_candidate = candidate(&state, "flag{long_line_candidate}");
    let excerpt = long_candidate.excerpt.as_deref().unwrap();
    assert!(excerpt.chars().count() <= MAX_EXCERPT_CHARS);
    assert!(excerpt.contains("flag{long_line_candidate}"));
    assert!(excerpt.starts_with('…') && excerpt.ends_with('…'));
    assert_eq!(long_candidate.log_line, Some(7));

    // Structured candidates: kept even when not flag-like; findings beat text for
    // the same value, so the finding event id and excerpt win.
    let demo = candidate(&state, "flag{demo_candidate}");
    assert_eq!(demo.sources.len(), 1);
    assert_eq!(demo.sources[0].source_kind, "report");
    assert_eq!(demo.sources[0].log_path.as_deref(), Some(log_rel));
    assert_eq!(demo.sources[0].line, None);
    assert_eq!(
        demo.sources[0].excerpt.as_deref(),
        Some("flag{demo_candidate}")
    );
    assert_eq!(demo.sources[0].task_id.as_deref(), Some("t1"));
    assert_eq!(demo.sources[0].attempt_id.as_deref(), Some("a1"));
    assert_eq!(demo.sources[0].report_id.as_deref(), Some("r1"));
    assert_eq!(demo.log_line, None);

    let structured = candidate(&state, "flag{structured_only}");
    assert_eq!(
        structured.excerpt.as_deref(),
        Some("stdout: flag{structured_only}")
    );
    assert_eq!(structured.sources[0].source_kind, "report");

    let custom = candidate(&state, "custom_candidate");
    assert_eq!(
        custom.excerpt.as_deref(),
        Some("custom_candidate @ stdout line 7")
    );
    assert_eq!(
        custom.sources[0].excerpt.as_deref(),
        Some("custom_candidate @ stdout line 7")
    );

    // Text candidates from every field: summary, known, unknown, error, blocker.
    assert!(candidate(&state, "flag{example}").sources[0]
        .excerpt
        .as_deref()
        .unwrap()
        .contains("example candidate:"));
    assert_eq!(
        candidate(&state, "CTF{from_known}").excerpt.as_deref(),
        Some("output included CTF{from_known}")
    );
    assert_eq!(
        candidate(&state, "DASCTF{from_unknown}").excerpt.as_deref(),
        Some("maybe DASCTF{from_unknown}")
    );
    assert_eq!(
        candidate(&state, "flag{from_error}").excerpt.as_deref(),
        Some("error shows flag{from_error}")
    );
    assert_eq!(
        candidate(&state, "flag{from_blocker}").excerpt.as_deref(),
        Some("blocked by flag{from_blocker}")
    );
    // `flag{dup_text}` occurs in summary and known; one report-level source kept.
    let dup = candidate(&state, "flag{dup_text}");
    assert_eq!(dup.sources.len(), 1);
    assert!(dup
        .excerpt
        .as_deref()
        .unwrap()
        .contains("example candidate:"));
    // `flag{from_error}` also appears in a blocker message; deduped to one source.
    assert_eq!(candidate(&state, "flag{from_error}").sources.len(), 1);

    // New candidates alert once, plus one source-merge update for the repeated
    // log candidate on a second line.
    assert_eq!(h.event_count("p1", "candidate_detected").await, 16);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 1);
    assert_eq!(h.event_kinds("p1").await.len(), 17);

    // Stable event ids: finding index for structured candidates, value hash for
    // report text, line + value hash for log lines.
    let ids = h.candidate_event_ids("p1").await;
    assert_eq!(ids.len(), 17);
    let expected_demo_id = format!("auto:r1:finding:0:{}", short("flag{demo_candidate}"));
    let expected_example_id = format!("auto:r1:report:{}", short("flag{example}"));
    let expected_log_2 = format!("auto:r1:log:2:{}", short("flag{log_candidate}"));
    let expected_log_3 = format!("auto:r1:log:3:{}", short("flag{log_candidate}"));
    let expected_repeat = format!("auto:r1:log:8:{}", short("flag{repeat_same_line}"));
    for id in [
        &expected_demo_id,
        &expected_example_id,
        &expected_log_2,
        &expected_log_3,
        &expected_repeat,
    ] {
        assert!(ids.contains(id), "missing event id {id}; got {ids:?}");
    }
    assert!(!ids.contains(&format!("auto:r1:finding:3:{}", short("   "))));
    assert!(!ids.contains(&format!("auto:r1:report:{}", short("flag{demo_candidate}"))));
}

// ---------------------------------------------------------------------------
// Idempotency and crash recovery
// ---------------------------------------------------------------------------

#[tokio::test]
async fn process_pending_replay_is_idempotent_after_crash_before_mark() {
    let h = Harness::new();
    h.problem("p1", "running").await;
    h.material("m1", "p1", 1, "challenge.txt").await;
    let log_rel = "problems/p1/attempts/a1/attempt.log";
    h.write_log(log_rel, b"flag{repeat}\n");

    let content = ReportContent {
        summary: "flag{repeat}".to_string(),
        candidates: vec![finding("flag{repeat}")],
        ..ReportContent::default()
    };
    h.seed_report(
        ReportSeed::new("p1", "t1", "a1", "r1")
            .materials(&["m1"])
            .log_path(log_rel)
            .created_at(&ts(1))
            .content(content),
    )
    .await;

    // First pass: one candidate, sources = log line 1 + structured finding.
    let first = h.process().await;
    assert_eq!(
        first,
        ObserverProcessReport {
            reports_scanned: 1,
            detections: 2,
            new_candidates: 1,
            merged_sources: 1,
            skipped_replays: 0,
        }
    );
    let state = h.state("p1").await;
    assert_eq!(state.candidates.len(), 1);
    let cand = &state.candidates[0];
    assert_eq!(cand.value, "flag{repeat}");
    assert_eq!(cand.sources.len(), 2);
    assert_eq!(
        cand.log_line,
        Some(1),
        "log source should be the first source"
    );
    assert_eq!(cand.sources[0].source_kind, "log");
    assert_eq!(cand.sources[1].source_kind, "report");
    assert_eq!(h.event_count("p1", "candidate_detected").await, 1);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 1);
    assert_eq!(h.candidate_event_ids("p1").await.len(), 2);
    let candidate_id = cand.id.clone();

    // Simulate a crash after ingest but before `mark_observer_processed`.
    h.set_report_processed("r1", false).await;
    assert_eq!(h.pending_ids().await, vec!["r1".to_string()]);
    let second = h.process().await;
    assert_eq!(
        second,
        ObserverProcessReport {
            reports_scanned: 1,
            detections: 2,
            new_candidates: 0,
            merged_sources: 0,
            skipped_replays: 2,
        }
    );
    let state = h.state("p1").await;
    assert_eq!(state.candidates.len(), 1);
    assert_eq!(state.candidates[0].id, candidate_id);
    assert_eq!(state.candidates[0].sources.len(), 2);
    assert_eq!(h.event_count("p1", "candidate_detected").await, 1);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 1);
    assert_eq!(h.event_kinds("p1").await.len(), 2);
    assert_eq!(h.candidate_event_ids("p1").await.len(), 2);
    assert!(h.report_processed("r1").await);
    assert!(h.pending_ids().await.is_empty());

    // Replaying the auto event ids as explicit events is also a no-op.
    let finding_event_id = format!("auto:r1:finding:0:{}", short("flag{repeat}"));
    let mut replay = candidate_event(&finding_event_id, "p1", "flag{repeat}");
    replay.task_id = Some("t1".to_string());
    replay.attempt_id = Some("a1".to_string());
    replay.report_id = Some("r1".to_string());
    replay.log_path = Some(log_rel.to_string());
    replay.material_version_ids = vec!["m1".to_string()];
    replay.source_kind = "report".to_string();
    let outcome = h.service.ingest_candidate_event(replay).await.unwrap();
    assert!(outcome.skipped_replay);
    assert_eq!(outcome.candidate_id, candidate_id);
    assert!(!outcome.created);
    assert!(!outcome.merged_source);
    assert_eq!(h.event_kinds("p1").await.len(), 2);
    assert_eq!(h.candidate_event_ids("p1").await.len(), 2);

    // A further pass with nothing pending scans nothing.
    let third = h.process().await;
    assert_eq!(third, ObserverProcessReport::default());
    assert_eq!(h.event_kinds("p1").await.len(), 2);
}

// ---------------------------------------------------------------------------
// Explicit candidate event replay
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ingest_candidate_event_replays_merges_and_isolates_materials() {
    let h = Harness::new();
    h.problem("p1", "paused").await;
    h.problem("p2", "running").await;
    h.material("m1", "p1", 1, "challenge.txt").await;
    h.material("m2", "p1", 2, "challenge.txt").await;
    h.material("m1p2", "p2", 1, "challenge.txt").await;

    let rel1 = "problems/p1/attempts/a1/attempt.log";
    let rel2 = "problems/p1/attempts/a2/attempt.log";
    for (problem, task, attempt, report, at) in [
        ("p1", "t1", "a1", "r1", ts(1)),
        ("p1", "t2", "a2", "r2", ts(2)),
        ("p2", "tp", "ap", "rp", ts(3)),
    ] {
        h.seed_report(
            ReportSeed::new(problem, task, attempt, report)
                .created_at(&at)
                .content(ReportContent {
                    summary: "no candidate in report body".to_string(),
                    ..ReportContent::default()
                }),
        )
        .await;
    }

    // 1. First ingest creates the candidate. Empty source_kind defaults to "event".
    let mut event_a = candidate_event("evt_demo_1", "p1", "flag{from_event}");
    event_a.task_id = Some("t1".to_string());
    event_a.attempt_id = Some("a1".to_string());
    event_a.report_id = Some("r1".to_string());
    event_a.log_path = Some(rel1.to_string());
    event_a.line = Some(5);
    event_a.excerpt = Some("line 5: flag{from_event}".to_string());
    event_a.material_version_ids = vec!["m1".to_string()];
    event_a.source_kind = String::new();
    let first = h
        .service
        .ingest_candidate_event(event_a.clone())
        .await
        .unwrap();
    assert!(first.created);
    assert!(!first.merged_source);
    assert!(!first.skipped_replay);
    let candidate_m1 = first.candidate_id.clone();

    let state = h.state("p1").await;
    assert_eq!(state.candidates.len(), 1);
    let cand = &state.candidates[0];
    assert_eq!(cand.id, candidate_m1);
    assert_eq!(cand.value, "flag{from_event}");
    assert_eq!(cand.status, CandidateStatus::Pending);
    assert_eq!(cand.material_versions, vec!["m1".to_string()]);
    assert_eq!(cand.material_version_nos, vec![1]);
    assert!(cand.stale_material, "v2 of the same filename exists");
    assert_eq!(cand.sources.len(), 1);
    let source = &cand.sources[0];
    assert_eq!(source.source_kind, "event");
    assert_eq!(source.task_id.as_deref(), Some("t1"));
    assert_eq!(source.attempt_id.as_deref(), Some("a1"));
    assert_eq!(source.report_id.as_deref(), Some("r1"));
    assert_eq!(source.log_path.as_deref(), Some(rel1));
    assert_eq!(source.line, Some(5));
    assert_eq!(source.excerpt.as_deref(), Some("line 5: flag{from_event}"));
    assert_eq!(cand.log_path.as_deref(), Some(rel1));
    assert_eq!(cand.log_line, Some(5));
    assert_eq!(h.event_count("p1", "candidate_detected").await, 1);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 0);
    assert_eq!(
        h.candidate_event_ids("p1").await,
        vec!["evt_demo_1".to_string()]
    );

    // 2. Same event_id again -> replay, no new events, no new source.
    let replay = h.service.ingest_candidate_event(event_a).await.unwrap();
    assert!(replay.skipped_replay);
    assert!(!replay.created);
    assert!(!replay.merged_source);
    assert_eq!(replay.candidate_id, candidate_m1);
    assert_eq!(h.state("p1").await.candidates[0].sources.len(), 1);
    assert_eq!(h.event_count("p1", "candidate_detected").await, 1);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 0);
    assert_eq!(h.candidate_event_ids("p1").await.len(), 1);

    // 3. Different task/report, same value and material versions -> merge source.
    let mut event_b = candidate_event("evt_demo_2", "p1", "flag{from_event}");
    event_b.task_id = Some("t2".to_string());
    event_b.attempt_id = Some("a2".to_string());
    event_b.report_id = Some("r2".to_string());
    event_b.log_path = Some(rel2.to_string());
    event_b.excerpt = Some("second task saw it".to_string());
    event_b.material_version_ids = vec!["m1".to_string()];
    event_b.source_kind = " LOG ".to_string();
    let merged = h.service.ingest_candidate_event(event_b).await.unwrap();
    assert!(!merged.created);
    assert!(merged.merged_source);
    assert!(!merged.skipped_replay);
    assert_eq!(merged.candidate_id, candidate_m1);
    let state = h.state("p1").await;
    assert_eq!(state.candidates.len(), 1);
    let cand = &state.candidates[0];
    assert_eq!(cand.sources.len(), 2, "both sources are retained");
    assert_eq!(cand.task_ids, vec!["t1".to_string(), "t2".to_string()]);
    assert_eq!(cand.report_ids, vec!["r1".to_string(), "r2".to_string()]);
    assert_eq!(cand.sources[1].source_kind, "log");
    assert_eq!(cand.sources[1].task_id.as_deref(), Some("t2"));
    assert_eq!(h.event_count("p1", "candidate_detected").await, 1);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 1);
    assert_eq!(
        h.candidate_event_ids("p1").await,
        vec!["evt_demo_1".to_string(), "evt_demo_2".to_string()]
    );

    // 4. Same value but another material version -> separate candidate. The old
    //    material candidate must not absorb the new material's source.
    let mut event_c = candidate_event("evt_demo_3", "p1", "flag{from_event}");
    event_c.task_id = Some("t1".to_string());
    event_c.attempt_id = Some("a1".to_string());
    event_c.report_id = Some("r1".to_string());
    event_c.log_path = Some(rel1.to_string());
    event_c.line = Some(9);
    event_c.excerpt = Some("new material context".to_string());
    event_c.material_version_ids = vec!["m2".to_string()];
    let third = h.service.ingest_candidate_event(event_c).await.unwrap();
    assert!(third.created);
    assert_ne!(third.candidate_id, candidate_m1);
    let state = h.state("p1").await;
    assert_eq!(state.candidates.len(), 2);
    let old = state
        .candidates
        .iter()
        .find(|c| c.id == candidate_m1)
        .unwrap();
    let new = state
        .candidates
        .iter()
        .find(|c| c.id == third.candidate_id)
        .unwrap();
    assert_eq!(old.material_versions, vec!["m1".to_string()]);
    assert_eq!(old.sources.len(), 2);
    assert_eq!(old.sources[0].log_path.as_deref(), Some(rel1));
    assert!(old.stale_material);
    assert_eq!(new.material_versions, vec!["m2".to_string()]);
    assert_eq!(new.material_version_nos, vec![2]);
    assert_eq!(new.sources.len(), 1);
    assert_eq!(new.sources[0].line, Some(9));
    assert!(!new.stale_material);
    assert_eq!(h.event_count("p1", "candidate_detected").await, 2);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 1);

    // 5. Mixed-case source_kind is normalized; event without refs is allowed and
    //    carries no task/report provenance.
    let mut event_d = candidate_event("evt_demo_4", "p1", "flag{mixed_kind}");
    event_d.material_version_ids = vec!["m1".to_string()];
    event_d.source_kind = "Report".to_string();
    let fourth = h.service.ingest_candidate_event(event_d).await.unwrap();
    assert!(fourth.created);
    let state = h.state("p1").await;
    assert_eq!(state.candidates.len(), 3);
    let mixed = candidate(&state, "flag{mixed_kind}");
    assert_eq!(mixed.sources.len(), 1);
    assert_eq!(mixed.sources[0].source_kind, "report");
    assert_eq!(mixed.sources[0].task_id, None);
    assert_eq!(mixed.sources[0].attempt_id, None);
    assert_eq!(mixed.sources[0].report_id, None);
    assert_eq!(mixed.sources[0].log_path, None);
    assert_eq!(h.event_count("p1", "candidate_detected").await, 3);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 1);
    assert_eq!(h.candidate_event_ids("p1").await.len(), 4);

    // The other problem is untouched.
    let state_p2 = h.state("p2").await;
    assert!(state_p2.candidates.is_empty());
    assert!(h.event_kinds("p2").await.is_empty());
}

#[tokio::test]
async fn ingest_candidate_event_rejects_invalid_inputs_and_cross_problem_refs() {
    let h = Harness::new();
    h.problem("p1", "paused").await;
    h.problem("p2", "running").await;
    h.material("m1", "p1", 1, "challenge.txt").await;
    h.material("m1p2", "p2", 1, "challenge.txt").await;
    for (problem, task, attempt, report, at) in [
        ("p1", "t1", "a1", "r1", ts(1)),
        ("p2", "tp", "ap", "rp", ts(2)),
    ] {
        h.seed_report(
            ReportSeed::new(problem, task, attempt, report)
                .created_at(&at)
                .content(ReportContent::summary("nothing here")),
        )
        .await;
    }

    // Empty / whitespace event ids.
    assert_app_err(
        h.service
            .ingest_candidate_event(candidate_event("", "p1", "flag{x}"))
            .await,
        400,
        "invalid_event_id",
    );
    assert_app_err(
        h.service
            .ingest_candidate_event(candidate_event("   ", "p1", "flag{x}"))
            .await,
        400,
        "invalid_event_id",
    );

    // Empty / punctuation-only values (store normalization yields empty).
    for bad_value in ["", "   ", "``", "\"\"", "..."] {
        assert_app_err(
            h.service
                .ingest_candidate_event(candidate_event("evt_bad_value", "p1", bad_value))
                .await,
            400,
            "empty_candidate_value",
        );
    }

    // Missing problem.
    assert_app_err(
        h.service
            .ingest_candidate_event(candidate_event("evt_no_problem", "missing", "flag{x}"))
            .await,
        404,
        "problem_not_found",
    );

    // Cross-problem task reference.
    let mut cross_task = candidate_event("evt_cross_task", "p1", "flag{cross_task}");
    cross_task.task_id = Some("tp".to_string());
    assert_app_err(
        h.service.ingest_candidate_event(cross_task).await,
        400,
        "task_not_in_problem",
    );

    // Cross-problem report reference.
    let mut cross_report = candidate_event("evt_cross_report", "p1", "flag{cross_report}");
    cross_report.report_id = Some("rp".to_string());
    assert_app_err(
        h.service.ingest_candidate_event(cross_report).await,
        400,
        "report_not_in_problem",
    );

    // Cross-problem report reference even when the task is valid.
    let mut cross_report_with_task =
        candidate_event("evt_cross_report2", "p1", "flag{cross_report}");
    cross_report_with_task.task_id = Some("t1".to_string());
    cross_report_with_task.report_id = Some("rp".to_string());
    assert_app_err(
        h.service
            .ingest_candidate_event(cross_report_with_task)
            .await,
        400,
        "report_not_in_problem",
    );

    // Cross-problem material reference, and an unknown material.
    let mut cross_material = candidate_event("evt_cross_material", "p1", "flag{cross_material}");
    cross_material.material_version_ids = vec!["m1p2".to_string()];
    assert_app_err(
        h.service.ingest_candidate_event(cross_material).await,
        400,
        "material_not_in_problem",
    );
    let mut unknown_material =
        candidate_event("evt_unknown_material", "p1", "flag{cross_material}");
    unknown_material.material_version_ids = vec!["m_missing".to_string()];
    assert_app_err(
        h.service.ingest_candidate_event(unknown_material).await,
        400,
        "material_not_in_problem",
    );

    // None of the rejected events created candidates or events.
    let state_p1 = h.state("p1").await;
    let state_p2 = h.state("p2").await;
    assert!(state_p1.candidates.is_empty());
    assert!(state_p2.candidates.is_empty());
    assert!(h.event_kinds("p1").await.is_empty());
    assert!(h.event_kinds("p2").await.is_empty());
    assert!(h.candidate_event_ids("p1").await.is_empty());

    // A minimal valid event (only problem + value) still works and defaults to
    // source_kind "event" with no provenance.
    let outcome = h
        .service
        .ingest_candidate_event(candidate_event("evt_min", "p1", "flag{minimal}"))
        .await
        .unwrap();
    assert!(outcome.created);
    let state_p1 = h.state("p1").await;
    assert_eq!(state_p1.candidates.len(), 1);
    let cand = &state_p1.candidates[0];
    assert_eq!(cand.value, "flag{minimal}");
    assert_eq!(cand.sources.len(), 1);
    assert_eq!(cand.sources[0].source_kind, "event");
    assert_eq!(cand.sources[0].task_id, None);
    assert_eq!(cand.sources[0].report_id, None);
    assert!(cand.material_versions.is_empty());
    assert_eq!(cand.status, CandidateStatus::Pending);
}

// ---------------------------------------------------------------------------
// Cross-task merging, material isolation, cross-problem independence
// ---------------------------------------------------------------------------

#[tokio::test]
async fn same_candidate_across_tasks_merges_but_material_versions_stay_separate() {
    let h = Harness::new();
    h.problem("p1", "paused").await;
    h.material("m1", "p1", 1, "challenge.txt").await;
    h.material("m2", "p1", 2, "challenge.txt").await;

    // Two tasks on material v1 report the same value; a third task on v2 reports
    // it too. v1 must merge, v2 must become its own candidate.
    for (task, attempt, report, at, material, summary) in [
        (
            "t1",
            "a1",
            "r1",
            ts(1),
            "m1",
            "found flag{shared_across_tasks} in output",
        ),
        (
            "t2",
            "a2",
            "r2",
            ts(2),
            "m1",
            "task two also saw flag{shared_across_tasks}",
        ),
        (
            "t3",
            "a3",
            "r3",
            ts(3),
            "m2",
            "new material run saw flag{shared_across_tasks}",
        ),
    ] {
        h.seed_report(
            ReportSeed::new("p1", task, attempt, report)
                .materials(&[material])
                .created_at(&at)
                .content(ReportContent::summary(summary)),
        )
        .await;
    }

    let report = h.process().await;
    assert_eq!(
        report,
        ObserverProcessReport {
            reports_scanned: 3,
            detections: 3,
            new_candidates: 2,
            merged_sources: 1,
            skipped_replays: 0,
        }
    );

    let state = h.state("p1").await;
    assert_eq!(state.candidates.len(), 2);
    assert_all_pending(&state);
    assert_eq!(h.event_count("p1", "candidate_detected").await, 2);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 1);
    assert_eq!(h.event_kinds("p1").await.len(), 3);

    let old = state
        .candidates
        .iter()
        .find(|c| c.material_versions == vec!["m1".to_string()])
        .unwrap();
    assert_eq!(old.value, "flag{shared_across_tasks}");
    assert_eq!(old.sources.len(), 2, "one source per report/task");
    assert_eq!(old.task_ids, vec!["t1".to_string(), "t2".to_string()]);
    assert_eq!(old.report_ids, vec!["r1".to_string(), "r2".to_string()]);
    assert_eq!(old.material_version_nos, vec![1]);
    assert!(
        old.stale_material,
        "v1 is stale once v2 exists for the same filename"
    );
    for source in &old.sources {
        assert_eq!(source.source_kind, "report");
        assert_eq!(source.line, None);
        assert!(source
            .excerpt
            .as_deref()
            .unwrap()
            .contains("flag{shared_across_tasks}"));
    }
    assert_eq!(
        old.sources[0].excerpt.as_deref(),
        Some("found flag{shared_across_tasks} in output")
    );
    assert_eq!(
        old.sources[1].excerpt.as_deref(),
        Some("task two also saw flag{shared_across_tasks}")
    );
    assert!(old
        .sources
        .iter()
        .all(|s| s.task_id.as_deref() != Some("t3")));
    assert!(old
        .sources
        .iter()
        .all(|s| s.report_id.as_deref() != Some("r3")));

    let new = state
        .candidates
        .iter()
        .find(|c| c.material_versions == vec!["m2".to_string()])
        .unwrap();
    assert_eq!(new.value, "flag{shared_across_tasks}");
    assert_eq!(new.sources.len(), 1);
    assert_eq!(new.task_ids, vec!["t3".to_string()]);
    assert_eq!(new.report_ids, vec!["r3".to_string()]);
    assert_eq!(new.material_version_nos, vec![2]);
    assert!(!new.stale_material);
    assert_eq!(
        new.sources[0].excerpt.as_deref(),
        Some("new material run saw flag{shared_across_tasks}")
    );
    assert_ne!(new.id, old.id);

    // Nothing left pending; a second pass is a no-op.
    assert!(h.pending_ids().await.is_empty());
    let second = h.process().await;
    assert_eq!(second, ObserverProcessReport::default());
    assert_eq!(h.event_kinds("p1").await.len(), 3);
}

#[tokio::test]
async fn same_value_in_different_problems_stays_independent() {
    let h = Harness::new();
    h.problem("p1", "paused").await;
    h.problem("p2", "running").await;
    h.material("m1", "p1", 1, "challenge.txt").await;
    h.material("m2", "p2", 1, "challenge.txt").await;

    h.seed_report(
        ReportSeed::new("p1", "t1", "a1", "r1")
            .materials(&["m1"])
            .created_at(&ts(1))
            .content(ReportContent::summary("flag{same_value_two_problems}")),
    )
    .await;
    h.seed_report(
        ReportSeed::new("p2", "t2", "a2", "r2")
            .materials(&["m2"])
            .created_at(&ts(2))
            .content(ReportContent::summary("also flag{same_value_two_problems}")),
    )
    .await;

    let report = h.process().await;
    assert_eq!(
        report,
        ObserverProcessReport {
            reports_scanned: 2,
            detections: 2,
            new_candidates: 2,
            merged_sources: 0,
            skipped_replays: 0,
        }
    );

    let state_p1 = h.state("p1").await;
    let state_p2 = h.state("p2").await;
    assert_eq!(state_p1.candidates.len(), 1);
    assert_eq!(state_p2.candidates.len(), 1);
    let c1 = &state_p1.candidates[0];
    let c2 = &state_p2.candidates[0];
    assert_eq!(c1.value, "flag{same_value_two_problems}");
    assert_eq!(c2.value, "flag{same_value_two_problems}");
    assert_ne!(c1.id, c2.id, "candidates are scoped to their problem");
    assert_eq!(c1.material_versions, vec!["m1".to_string()]);
    assert_eq!(c2.material_versions, vec!["m2".to_string()]);
    assert_eq!(c1.task_ids, vec!["t1".to_string()]);
    assert_eq!(c2.task_ids, vec!["t2".to_string()]);
    assert_eq!(c1.report_ids, vec!["r1".to_string()]);
    assert_eq!(c2.report_ids, vec!["r2".to_string()]);
    assert_eq!(h.event_count("p1", "candidate_detected").await, 1);
    assert_eq!(h.event_count("p2", "candidate_detected").await, 1);
    assert_eq!(h.event_kinds("p1").await.len(), 1);
    assert_eq!(h.event_kinds("p2").await.len(), 1);
    assert!(h.pending_ids().await.is_empty());
}

// ---------------------------------------------------------------------------
// Human exclusion
// ---------------------------------------------------------------------------

#[tokio::test]
async fn excluded_candidate_never_realerts_for_replay_or_new_source() {
    let h = Harness::new();
    h.problem("p1", "paused").await;
    h.material("m1", "p1", 1, "challenge.txt").await;

    // r2 is already observed, so only r1 is scanned first.
    h.seed_report(
        ReportSeed::new("p1", "t1", "a1", "r1")
            .materials(&["m1"])
            .created_at(&ts(1))
            .content(ReportContent::summary("candidate: flag{false_positive}")),
    )
    .await;
    h.seed_report(
        ReportSeed::new("p1", "t2", "a2", "r2")
            .materials(&["m1"])
            .created_at(&ts(2))
            .content(ReportContent {
                summary: "task two also reported flag{false_positive}".to_string(),
                observer_processed: true,
                ..ReportContent::default()
            }),
    )
    .await;

    let first = h.process().await;
    assert_eq!(first.reports_scanned, 1);
    assert_eq!(first.new_candidates, 1);
    let state = h.state("p1").await;
    assert_eq!(state.candidates.len(), 1);
    let candidate_id = state.candidates[0].id.clone();

    // Human excludes the candidate.
    let decision = h
        .store
        .candidate_decision("p1", &candidate_id, "exclude", Some("not a real flag"))
        .await
        .unwrap();
    assert!(decision.changed);
    assert_eq!(decision.status, "excluded");
    assert_eq!(h.event_count("p1", "candidate_detected").await, 1);
    assert_eq!(h.event_count("p1", "candidate_excluded").await, 1);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 0);

    // Simulate a crash re-scan of r1 plus a brand new source for the same
    // candidate (r2). Old event replays; the new source is stored silently.
    h.set_report_processed("r1", false).await;
    h.set_report_processed("r2", false).await;
    assert_eq!(h.pending_ids().await.len(), 2);
    let second = h.process().await;
    assert_eq!(
        second,
        ObserverProcessReport {
            reports_scanned: 2,
            detections: 2,
            new_candidates: 0,
            merged_sources: 1,
            skipped_replays: 1,
        }
    );

    let state = h.state("p1").await;
    assert_eq!(
        state.candidates.len(),
        1,
        "excluded candidate is not replaced"
    );
    let cand = &state.candidates[0];
    assert_eq!(cand.id, candidate_id);
    assert_eq!(cand.status, CandidateStatus::Excluded);
    assert_eq!(cand.decision_note.as_deref(), Some("not a real flag"));
    assert!(cand.decided_at.is_some());
    assert_eq!(
        cand.sources.len(),
        2,
        "old and new sources are both retained"
    );
    assert_eq!(cand.task_ids, vec!["t1".to_string(), "t2".to_string()]);
    assert_eq!(h.event_count("p1", "candidate_detected").await, 1);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 0);
    assert_eq!(h.event_count("p1", "candidate_excluded").await, 1);
    assert_eq!(h.event_count("p1", "candidate_confirmed").await, 0);
    assert_eq!(
        h.event_kinds("p1").await.len(),
        2,
        "detected + excluded only"
    );

    // A new explicit event for the excluded candidate: source is retained, but
    // no alert event is emitted and no re-alert happens on replay.
    let mut event = candidate_event("evt_after_exclude", "p1", "flag{false_positive}");
    event.task_id = Some("t2".to_string());
    event.attempt_id = Some("a2".to_string());
    event.report_id = Some("r2".to_string());
    event.log_path = Some("problems/p1/attempts/a2/attempt.log".to_string());
    event.excerpt = Some("replayed source".to_string());
    event.material_version_ids = vec!["m1".to_string()];
    event.source_kind = "event".to_string();
    let outcome = h
        .service
        .ingest_candidate_event(event.clone())
        .await
        .unwrap();
    assert!(!outcome.created);
    assert!(outcome.merged_source);
    assert!(!outcome.skipped_replay);
    assert_eq!(outcome.candidate_id, candidate_id);

    let state = h.state("p1").await;
    let cand = &state.candidates[0];
    assert_eq!(cand.status, CandidateStatus::Excluded);
    assert_eq!(cand.decision_note.as_deref(), Some("not a real flag"));
    assert_eq!(cand.sources.len(), 3);
    assert_eq!(h.event_count("p1", "candidate_detected").await, 1);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 0);
    assert_eq!(h.event_kinds("p1").await.len(), 2);

    let replay = h.service.ingest_candidate_event(event).await.unwrap();
    assert!(replay.skipped_replay);
    assert_eq!(h.event_kinds("p1").await.len(), 2);
    assert_eq!(h.candidate_event_ids("p1").await.len(), 3);
}

// ---------------------------------------------------------------------------
// Empty / clean reports
// ---------------------------------------------------------------------------

#[tokio::test]
async fn clean_reports_are_marked_processed_without_alerts() {
    let h = Harness::new();
    h.problem("p1", "waiting_user").await;
    h.write_log("problems/p1/attempts/a1/attempt.log", b"all clear\n");

    h.seed_report(
        ReportSeed::new("p1", "t1", "a1", "r1")
            .created_at(&ts(1))
            .content(ReportContent {
                summary: "everything looks clean".to_string(),
                known: vec!["no flag here".to_string()],
                unknown: vec!["none".to_string()],
                blockers: vec![blocker("blocked by missing file")],
                ..ReportContent::default()
            }),
    )
    .await;
    h.seed_report(
        ReportSeed::new("p1", "t2", "a2", "r2")
            .created_at(&ts(2))
            .content(ReportContent {
                summary: String::new(),
                candidates: vec![
                    CandidateFinding {
                        value: "   ".to_string(),
                        location: Some("stdout".to_string()),
                        excerpt: Some(String::new()),
                    },
                    CandidateFinding {
                        value: "...".to_string(),
                        location: None,
                        excerpt: None,
                    },
                ],
                error: Some("   ".to_string()),
                ..ReportContent::default()
            }),
    )
    .await;

    let report = h.process().await;
    assert_eq!(
        report,
        ObserverProcessReport {
            reports_scanned: 2,
            detections: 0,
            new_candidates: 0,
            merged_sources: 0,
            skipped_replays: 0,
        }
    );
    assert!(h.event_kinds("p1").await.is_empty());
    assert!(h.candidate_event_ids("p1").await.is_empty());
    let state = h.state("p1").await;
    assert!(state.candidates.is_empty());
    assert!(state.conclusions.is_empty());
    assert!(h.report_processed("r1").await);
    assert!(h.report_processed("r2").await);
    assert!(h.pending_ids().await.is_empty());
    let problem = h.store.get_problem_record("p1").await.unwrap().unwrap();
    assert_eq!(problem.status, ProblemStatus::WaitingUser);
    assert!(problem.outcome.is_none());
}

// ---------------------------------------------------------------------------
// Attempt log safety and limits
// ---------------------------------------------------------------------------

#[tokio::test]
async fn broken_or_unsafe_logs_do_not_block_report_text_scanning() {
    let h = Harness::new();
    h.problem("p1", "paused").await;
    h.material("m1", "p1", 1, "challenge.txt").await;

    // Missing log (default path never created).
    h.seed_report(
        ReportSeed::new("p1", "t_missing", "a_missing", "r_missing")
            .materials(&["m1"])
            .created_at(&ts(1))
            .content(ReportContent::summary("flag{from_report_missing_log}")),
    )
    .await;

    // Log path points at a directory.
    std::fs::create_dir_all(h.data_dir().join("problems/p1")).unwrap();
    h.seed_report(
        ReportSeed::new("p1", "t_dir", "a_dir", "r_dir")
            .materials(&["m1"])
            .log_path("problems/p1")
            .created_at(&ts(2))
            .content(ReportContent::summary("flag{from_report_dir_log}")),
    )
    .await;

    // Log containing invalid UTF-8: decoded lossily, candidate on line 2 found.
    let lossy_rel = "problems/p1/attempts/a_lossy/attempt.log";
    let mut lossy_bytes = vec![0xff, 0xfe, b' ', b'b', b'r', b'o', b'k', b'e', b'n', b'\n'];
    lossy_bytes.extend_from_slice(b"line two has flag{from_lossy_log}\n");
    h.write_log(lossy_rel, &lossy_bytes);
    h.seed_report(
        ReportSeed::new("p1", "t_lossy", "a_lossy", "r_lossy")
            .materials(&["m1"])
            .log_path(lossy_rel)
            .created_at(&ts(3))
            .content(ReportContent::default()),
    )
    .await;

    // Traversal path: a real file exists at the lexically normalized location,
    // but `..` must be rejected before reading.
    let dir_name = h
        .data_dir()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let traversal_rel = format!("../{dir_name}/outside.log");
    h.write_log(
        "outside.log",
        b"flag{outside_traversal_should_not_be_read}\n",
    );
    h.seed_report(
        ReportSeed::new("p1", "t_traversal", "a_traversal", "r_traversal")
            .materials(&["m1"])
            .log_path(&traversal_rel)
            .created_at(&ts(4))
            .content(ReportContent::summary("flag{from_report_traversal}")),
    )
    .await;

    // Absolute log path: rejected even though the file exists inside data_dir.
    let abs_path = h.data_dir().join("abs.log");
    std::fs::write(&abs_path, b"flag{absolute_should_not_be_read}\n").unwrap();
    let abs_rel = abs_path.to_string_lossy().to_string();
    h.seed_report(
        ReportSeed::new("p1", "t_abs", "a_abs", "r_abs")
            .materials(&["m1"])
            .log_path(&abs_rel)
            .created_at(&ts(5))
            .content(ReportContent::summary("flag{from_report_absolute}")),
    )
    .await;

    let report = h.process().await;
    assert_eq!(
        report,
        ObserverProcessReport {
            reports_scanned: 5,
            detections: 5,
            new_candidates: 5,
            merged_sources: 0,
            skipped_replays: 0,
        }
    );

    let state = h.state("p1").await;
    let values = candidate_values(&state);
    for expected in [
        "flag{from_report_missing_log}",
        "flag{from_report_dir_log}",
        "flag{from_lossy_log}",
        "flag{from_report_traversal}",
        "flag{from_report_absolute}",
    ] {
        assert!(
            values.contains(&expected.to_string()),
            "missing {expected}: {values:?}"
        );
    }
    for forbidden in [
        "flag{outside_traversal_should_not_be_read}",
        "flag{absolute_should_not_be_read}",
    ] {
        assert!(
            !values.contains(&forbidden.to_string()),
            "unsafe log content leaked into candidates: {forbidden}"
        );
    }

    let lossy = candidate(&state, "flag{from_lossy_log}");
    assert_eq!(lossy.sources.len(), 1);
    let source = &lossy.sources[0];
    assert_eq!(source.source_kind, "log");
    assert_eq!(source.log_path.as_deref(), Some(lossy_rel));
    assert_eq!(source.line, Some(2));
    assert_eq!(
        source.excerpt.as_deref(),
        Some("line two has flag{from_lossy_log}")
    );
    assert_eq!(lossy.log_line, Some(2));

    // Report text was still scanned for every report, and all are marked.
    for report_id in ["r_missing", "r_dir", "r_lossy", "r_traversal", "r_abs"] {
        assert!(
            h.report_processed(report_id).await,
            "{report_id} should be processed"
        );
    }
    assert!(h.pending_ids().await.is_empty());
    assert_all_pending(&state);
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_logs_are_not_followed() {
    use std::os::unix::fs::symlink;

    let h = Harness::new();
    h.problem("p1", "paused").await;
    h.material("m1", "p1", 1, "challenge.txt").await;

    // Final component is a symlink to a regular file: must not be followed.
    let target = h.data_dir().join("link_target.log");
    std::fs::write(&target, b"flag{symlink_should_not_be_read}\n").unwrap();
    let link_dir = h.data_dir().join("problems/p1/attempts/a_sym");
    std::fs::create_dir_all(&link_dir).unwrap();
    symlink(&target, link_dir.join("attempt.log")).unwrap();
    h.seed_report(
        ReportSeed::new("p1", "t_sym", "a_sym", "r_sym")
            .materials(&["m1"])
            .created_at(&ts(1))
            .content(ReportContent::summary("flag{from_report_symlink}")),
    )
    .await;

    // Parent component is a symlink escaping data_dir: canonical containment
    // check rejects it even though the final file is a regular file.
    let outside = TempDir::new().unwrap();
    std::fs::write(
        outside.path().join("attempt.log"),
        b"flag{parent_symlink_should_not_be_read}\n",
    )
    .unwrap();
    let evil_dir = h.data_dir().join("problems/p1/attempts/a_evil");
    std::fs::create_dir_all(evil_dir.parent().unwrap()).unwrap();
    symlink(outside.path(), &evil_dir).unwrap();
    h.seed_report(
        ReportSeed::new("p1", "t_evil", "a_evil", "r_evil")
            .materials(&["m1"])
            .log_path("problems/p1/attempts/a_evil/attempt.log")
            .created_at(&ts(2))
            .content(ReportContent::summary("flag{from_report_evil_parent}")),
    )
    .await;

    let report = h.process().await;
    assert_eq!(report.reports_scanned, 2);
    assert_eq!(report.detections, 2);
    assert_eq!(report.new_candidates, 2);

    let state = h.state("p1").await;
    let values = candidate_values(&state);
    assert!(values.contains(&"flag{from_report_symlink}".to_string()));
    assert!(values.contains(&"flag{from_report_evil_parent}".to_string()));
    assert!(!values.contains(&"flag{symlink_should_not_be_read}".to_string()));
    assert!(!values.contains(&"flag{parent_symlink_should_not_be_read}".to_string()));
    // The only source for each candidate is the report text itself.
    for value in ["flag{from_report_symlink}", "flag{from_report_evil_parent}"] {
        let cand = candidate(&state, value);
        assert_eq!(cand.sources.len(), 1);
        assert_eq!(cand.sources[0].source_kind, "report");
    }
    assert!(h.pending_ids().await.is_empty());
    drop(outside);
}

#[tokio::test]
async fn log_scanning_is_bounded_by_lines_and_bytes() {
    let h = Harness::new();
    h.problem("p1", "paused").await;

    // 20_000 lines are scanned; the 20_001st line is ignored.
    let mut line_log = String::new();
    for _ in 0..(MAX_LOG_LINES - 1) {
        line_log.push_str("noise\n");
    }
    line_log.push_str("flag{line_20000}\n");
    line_log.push_str("flag{line_20001}\n");
    let line_rel = "problems/p1/attempts/a_lines/attempt.log";
    h.write_log(line_rel, line_log.as_bytes());
    h.seed_report(
        ReportSeed::new("p1", "t_lines", "a_lines", "r_lines")
            .log_path(line_rel)
            .created_at(&ts(1))
            .content(ReportContent::default()),
    )
    .await;

    // A candidate past the 4 MiB read limit is not scanned.
    let mut byte_log = "a".repeat(MAX_LOG_BYTES as usize);
    byte_log.push_str("\nflag{after_byte_limit}\n");
    let byte_rel = "problems/p1/attempts/a_bytes/attempt.log";
    h.write_log(byte_rel, byte_log.as_bytes());
    h.seed_report(
        ReportSeed::new("p1", "t_bytes", "a_bytes", "r_bytes")
            .log_path(byte_rel)
            .created_at(&ts(2))
            .content(ReportContent::default()),
    )
    .await;

    let report = h.process().await;
    assert_eq!(
        report,
        ObserverProcessReport {
            reports_scanned: 2,
            detections: 1,
            new_candidates: 1,
            merged_sources: 0,
            skipped_replays: 0,
        }
    );

    let state = h.state("p1").await;
    assert_eq!(
        candidate_values(&state),
        vec!["flag{line_20000}".to_string()]
    );
    let cand = candidate(&state, "flag{line_20000}");
    assert_eq!(cand.log_line, Some(MAX_LOG_LINES as u32));
    assert_eq!(cand.log_path.as_deref(), Some(line_rel));
    assert_eq!(cand.excerpt.as_deref(), Some("flag{line_20000}"));
    assert_eq!(cand.sources[0].line, Some(MAX_LOG_LINES as u32));
    assert_eq!(h.event_count("p1", "candidate_detected").await, 1);
    assert!(h.pending_ids().await.is_empty());
}

// ---------------------------------------------------------------------------
// Structured candidate dedupe and stable event ids
// ---------------------------------------------------------------------------

#[tokio::test]
async fn structured_candidates_keep_event_ids_and_dedupe_report_text() {
    let h = Harness::new();
    h.problem("p1", "paused").await;
    let log_rel = "problems/p1/attempts/a1/attempt.log";

    let content = ReportContent {
        summary: "found flag{dup_struct} and flag{only_text}".to_string(),
        candidates: vec![
            finding("flag{dup_struct}"),
            finding("plain_secret_value"),
            finding("plain_secret_value"),
            finding("   "),
            CandidateFinding {
                value: "`flag{quoted}`".to_string(),
                location: Some("stdout".to_string()),
                excerpt: None,
            },
        ],
        ..ReportContent::default()
    };
    h.seed_report(
        ReportSeed::new("p1", "t1", "a1", "r1")
            .materials(&["m1"])
            .created_at(&ts(1))
            .content(content),
    )
    .await;

    let report = h.process().await;
    assert_eq!(
        report,
        ObserverProcessReport {
            reports_scanned: 1,
            detections: 4,
            new_candidates: 4,
            merged_sources: 0,
            skipped_replays: 0,
        }
    );

    // Findings use index-based event ids; report text uses the value hash.
    // The duplicate finding (index 2), the blank finding (index 3) and the
    // summary repetition of finding 0 produce no extra detections.
    let mut expected = vec![
        format!("auto:r1:finding:0:{}", short("flag{dup_struct}")),
        format!("auto:r1:finding:1:{}", short("plain_secret_value")),
        format!("auto:r1:finding:4:{}", short("`flag{quoted}`")),
        format!("auto:r1:report:{}", short("flag{only_text}")),
    ];
    expected.sort();
    let ids = h.candidate_event_ids("p1").await;
    assert_eq!(
        ids, expected,
        "stable event ids for findings and report text"
    );
    assert!(!ids.contains(&format!(
        "auto:r1:finding:2:{}",
        short("plain_secret_value")
    )));
    assert!(!ids.contains(&format!("auto:r1:finding:3:{}", short("   "))));
    assert!(!ids.contains(&format!("auto:r1:report:{}", short("flag{dup_struct}"))));

    let state = h.state("p1").await;
    assert_eq!(state.candidates.len(), 4);
    assert_all_pending(&state);
    assert_eq!(h.event_count("p1", "candidate_detected").await, 4);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 0);

    // The structured finding wins over the summary line for `flag{dup_struct}`.
    let dup = candidate(&state, "flag{dup_struct}");
    assert_eq!(dup.sources.len(), 1);
    assert_eq!(dup.excerpt.as_deref(), Some("flag{dup_struct}"));
    assert_eq!(dup.sources[0].log_path.as_deref(), Some(log_rel));

    // Non-regex structured candidates are kept verbatim.
    let plain = candidate(&state, "plain_secret_value");
    assert_eq!(plain.sources.len(), 1);
    assert_eq!(plain.excerpt.as_deref(), Some("plain_secret_value"));

    // Backtick-wrapped finding keeps its raw value; location is surfaced when
    // the finding provides no excerpt.
    let quoted = candidate(&state, "`flag{quoted}`");
    assert_eq!(quoted.excerpt.as_deref(), Some("`flag{quoted}` @ stdout"));
    assert_eq!(quoted.sources.len(), 1);

    // Report-only candidate keeps its containing line as excerpt.
    let only_text = candidate(&state, "flag{only_text}");
    assert_eq!(
        only_text.excerpt.as_deref(),
        Some("found flag{dup_struct} and flag{only_text}")
    );
    assert_eq!(only_text.sources.len(), 1);
    assert_eq!(only_text.sources[0].source_kind, "report");

    // Replaying the auto report event id explicitly is a replay, not a new alert.
    let report_event_id = format!("auto:r1:report:{}", short("flag{only_text}"));
    let mut replay = candidate_event(&report_event_id, "p1", "flag{only_text}");
    replay.task_id = Some("t1".to_string());
    replay.attempt_id = Some("a1".to_string());
    replay.report_id = Some("r1".to_string());
    replay.log_path = Some(log_rel.to_string());
    replay.source_kind = "report".to_string();
    let outcome = h.service.ingest_candidate_event(replay).await.unwrap();
    assert!(outcome.skipped_replay);
    assert!(!outcome.created);
    assert_eq!(h.event_kinds("p1").await.len(), 4);
    assert_eq!(h.candidate_event_ids("p1").await.len(), 4);
}

#[tokio::test]
async fn finding_excerpt_surfaces_location_without_duplicating_it() {
    let h = Harness::new();
    h.problem("p1", "paused").await;
    let content = ReportContent {
        candidates: vec![
            CandidateFinding {
                value: "flag{with_excerpt}".to_string(),
                location: Some("attempt.log:12".to_string()),
                excerpt: Some("line 12: flag{with_excerpt}".to_string()),
            },
            CandidateFinding {
                value: "flag{loc_in_excerpt}".to_string(),
                location: Some("stdout".to_string()),
                excerpt: Some("stdout: flag{loc_in_excerpt}".to_string()),
            },
            CandidateFinding {
                value: "flag{no_excerpt}".to_string(),
                location: Some("stdout".to_string()),
                excerpt: None,
            },
        ],
        ..ReportContent::default()
    };
    h.seed_report(
        ReportSeed::new("p1", "t1", "a1", "r1")
            .created_at(&ts(1))
            .content(content),
    )
    .await;

    let report = h.process().await;
    assert_eq!(report.detections, 3);
    let state = h.state("p1").await;
    assert_eq!(
        candidate(&state, "flag{with_excerpt}").excerpt.as_deref(),
        Some("line 12: flag{with_excerpt} @ attempt.log:12")
    );
    assert_eq!(
        candidate(&state, "flag{loc_in_excerpt}").excerpt.as_deref(),
        Some("stdout: flag{loc_in_excerpt}")
    );
    assert_eq!(
        candidate(&state, "flag{no_excerpt}").excerpt.as_deref(),
        Some("flag{no_excerpt} @ stdout")
    );
}

// ---------------------------------------------------------------------------
// Failure handling
// ---------------------------------------------------------------------------

#[tokio::test]
async fn failed_ingest_stays_pending_while_other_reports_still_progress() {
    let h = Harness::new();
    h.problem("p1", "running").await;
    h.seed_report(
        ReportSeed::new("p1", "t_fail", "a_fail", "r_fail")
            .created_at(&ts(1))
            .content(ReportContent::summary("flag{from_failing_report}")),
    )
    .await;
    h.seed_report(
        ReportSeed::new("p1", "t_ok", "a_ok", "r_ok")
            .created_at(&ts(2))
            .content(ReportContent::summary("flag{from_healthy_report}")),
    )
    .await;

    // Simulate a store failure that only affects r_fail's candidate events.
    h.store
        .with_tx(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER observer_fail_r_fail BEFORE INSERT ON candidate_events
                 WHEN NEW.event_id LIKE 'auto:r_fail:%'
                 BEGIN SELECT RAISE(ABORT, 'simulated observer ingest failure'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let err = h.service.process_pending().await.unwrap_err();
    assert_eq!(err.status, 500);
    assert_eq!(err.code, "internal_error");
    let details = err
        .details
        .clone()
        .expect("failure should carry progress details");
    assert_eq!(details["failed_report_ids"], json!(["r_fail"]));
    assert_eq!(details["processed"]["reports_scanned"], 1);
    assert_eq!(details["processed"]["detections"], 1);
    assert_eq!(details["processed"]["new_candidates"], 1);
    assert_eq!(details["processed"]["merged_sources"], 0);
    assert_eq!(details["processed"]["skipped_replays"], 0);

    // The failing report's transaction rolled back and it stays pending; the
    // healthy report in the same batch was still observed.
    assert_eq!(h.pending_ids().await, vec!["r_fail".to_string()]);
    assert!(!h.report_processed("r_fail").await);
    assert!(h.report_processed("r_ok").await);
    let state = h.state("p1").await;
    assert_eq!(
        candidate_values(&state),
        vec!["flag{from_healthy_report}".to_string()]
    );
    assert_eq!(h.event_count("p1", "candidate_detected").await, 1);
    assert_eq!(h.candidate_event_ids("p1").await.len(), 1);

    // Clear the temporary failure: the next pass picks up only r_fail, with no
    // replay counted for the already-processed r_ok.
    h.store
        .with_tx(|tx| {
            tx.execute_batch("DROP TRIGGER observer_fail_r_fail")?;
            Ok(())
        })
        .await
        .unwrap();
    let report = h.process().await;
    assert_eq!(
        report,
        ObserverProcessReport {
            reports_scanned: 1,
            detections: 1,
            new_candidates: 1,
            merged_sources: 0,
            skipped_replays: 0,
        }
    );
    let state = h.state("p1").await;
    assert_eq!(
        candidate_values(&state),
        vec![
            "flag{from_failing_report}".to_string(),
            "flag{from_healthy_report}".to_string()
        ]
    );
    assert_eq!(h.event_count("p1", "candidate_detected").await, 2);
    assert!(h.pending_ids().await.is_empty());
}

// ---------------------------------------------------------------------------
// Batch draining and concurrency
// ---------------------------------------------------------------------------

#[tokio::test]
async fn process_pending_drains_more_than_one_batch() {
    let h = Harness::new();
    h.problem("p1", "paused").await;
    h.material("m1", "p1", 1, "challenge.txt").await;

    const TOTAL: usize = 101;
    for i in 0..TOTAL {
        let task = format!("t_batch_{i}");
        let attempt = format!("a_batch_{i}");
        let report = format!("r_batch_{i}");
        let content = ReportContent {
            summary: format!("flag{{batch_{i}}}"),
            ..ReportContent::default()
        };
        h.seed_report(
            ReportSeed::new("p1", &task, &attempt, &report)
                .materials(&["m1"])
                .created_at(&ts(i as u64))
                .content(content),
        )
        .await;
    }

    let report = h.process().await;
    assert_eq!(
        report,
        ObserverProcessReport {
            reports_scanned: TOTAL,
            detections: TOTAL,
            new_candidates: TOTAL,
            merged_sources: 0,
            skipped_replays: 0,
        }
    );
    let state = h.state("p1").await;
    assert_eq!(state.candidates.len(), TOTAL);
    assert_eq!(h.event_count("p1", "candidate_detected").await, TOTAL);
    assert!(h.pending_ids().await.is_empty());
    assert_eq!(h.event_kinds("p1").await.len(), TOTAL);

    let second = h.process().await;
    assert_eq!(second, ObserverProcessReport::default());
    assert_eq!(h.event_kinds("p1").await.len(), TOTAL);
}

#[tokio::test]
async fn concurrent_observer_services_do_not_duplicate_alerts() {
    let h = Harness::new();
    h.problem("p1", "paused").await;
    h.material("m1", "p1", 1, "challenge.txt").await;
    let log_rel = "problems/p1/attempts/a1/attempt.log";
    h.write_log(log_rel, b"flag{concurrent}\n");
    h.seed_report(
        ReportSeed::new("p1", "t1", "a1", "r1")
            .materials(&["m1"])
            .log_path(log_rel)
            .created_at(&ts(1))
            .content(ReportContent::summary("flag{concurrent}")),
    )
    .await;

    let other = ObserverService::new(h.store.clone());
    let (first, second) = tokio::join!(h.service.process_pending(), other.process_pending());
    first.unwrap();
    second.unwrap();

    let state = h.state("p1").await;
    assert_eq!(state.candidates.len(), 1);
    let cand = &state.candidates[0];
    assert_eq!(cand.value, "flag{concurrent}");
    assert_eq!(cand.sources.len(), 2, "log line + report text");
    assert_eq!(h.event_count("p1", "candidate_detected").await, 1);
    assert_eq!(h.event_count("p1", "candidate_updated").await, 1);
    assert_eq!(h.event_kinds("p1").await.len(), 2);
    assert!(h.pending_ids().await.is_empty());
}

// ---------------------------------------------------------------------------
// Text helper sanity used by demos
// ---------------------------------------------------------------------------

#[test]
fn detect_helper_examples_match_documentation() {
    let values = super::detect_candidate_values(
        "example candidate: flag{demo_candidate}\nCTF{placeholder}\nDASCTF{test_flag_123}\n",
    );
    assert_eq!(
        values,
        vec![
            "flag{demo_candidate}".to_string(),
            "CTF{placeholder}".to_string(),
            "DASCTF{test_flag_123}".to_string(),
        ]
    );
    let found = super::detect_candidates_in_text("中文提示：尝试 flag{中文} 与 CTF{two}");
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].value, "flag{中文}");
    assert_eq!(found[0].line, 1);
    assert!(found[0].excerpt.contains("flag{中文}"));
    assert_eq!(found[1].value, "CTF{two}");
    assert_eq!(super::sanitize_excerpt("a\nb"), "a b");
}
