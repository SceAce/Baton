//! Offline integration tests for the Executor and its snapshot interplay.
//!
//! Every test uses a temporary data directory and a real SQLite store. Shell
//! tests use only POSIX `sh` builtins plus `sleep`/`env`/`pwd` and wait on files
//! or cancellation tokens instead of fixed sleeps wherever possible.

use super::*;
use crate::config::{AppConfig, FingerprintMode};
use crate::dialogue::DialogueService;
use crate::fingerprint::FingerprintService;
use crate::search::SearchService;
use crate::snapshots;
use crate::store::{BudgetState, NewMaterial, ProblemRecord, Store};
use crate::tools::store::{
    save_tool_layer_at, tools_config_path, CliToolConfig, SshHostsConfig, ToolLayerConfig,
    ToolScope, ToolSettings,
};
use crate::tools::ToolManager;
use crate::types::*;
use crate::util::{now_rfc3339, sha256_hex};
use rusqlite::params;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Harness helpers
// ---------------------------------------------------------------------------

struct Harness {
    _tmp: TempDir,
    store: Arc<Store>,
    config: Arc<AppConfig>,
    tools: Arc<ToolManager>,
    executor: Executor,
}

fn harness() -> Harness {
    harness_with(|_| {})
}

fn harness_with(tweak: impl FnOnce(&mut AppConfig)) -> Harness {
    harness_full(tweak, None, None)
}

fn harness_with_tools(
    tweak: impl FnOnce(&mut AppConfig),
    layer: ToolLayerConfig,
    hosts: SshHostsConfig,
) -> Harness {
    harness_full(tweak, Some(layer), Some(hosts))
}

fn harness_full(
    tweak: impl FnOnce(&mut AppConfig),
    layer: Option<ToolLayerConfig>,
    hosts: Option<SshHostsConfig>,
) -> Harness {
    let tmp = TempDir::new().unwrap();
    let mut cfg = AppConfig::for_tests(tmp.path().to_path_buf());
    cfg.shell_timeout_secs = 20;
    cfg.output_limit_bytes = 1024 * 1024;
    tweak(&mut cfg);
    if let Some(layer) = &layer {
        save_tool_layer_at(&tools_config_path(&cfg), layer).unwrap();
    }
    if let Some(hosts) = &hosts {
        crate::tools::store::save_ssh_hosts_at(
            &crate::tools::store::ssh_hosts_config_path(&cfg),
            hosts,
        )
        .unwrap();
    }
    let config = Arc::new(cfg);
    let store = Store::open(config.data_dir.as_path(), None).unwrap();
    let search = Arc::new(SearchService::new(&config.search));
    let dialogue = Arc::new(DialogueService::new(&config.dialogue));
    let fingerprint = Arc::new(FingerprintService::new(&config.fingerprint));
    let tools = Arc::new(ToolManager::from_config(&config));
    let executor = Executor::new(store.clone(), config.clone(), search, dialogue, fingerprint)
        .with_tools(tools.clone());
    Harness {
        _tmp: tmp,
        store,
        config,
        tools,
        executor,
    }
}

fn problem_record(pid: &str, target: &str, markers: Vec<&str>) -> ProblemRecord {
    let now = now_rfc3339();
    ProblemRecord {
        id: pid.to_string(),
        request_id: None,
        request_hash: None,
        title: "测试题".to_string(),
        target: target.to_string(),
        target_revision: 1,
        status: ProblemStatus::Running,
        control_version: 1,
        control_epoch: 0,
        waiting: None,
        outcome: None,
        completion: None,
        private_markers: markers.into_iter().map(str::to_string).collect(),
        budget: BudgetState::initial(None, None, &now),
        usage: UsageView::default(),
        state: FactState::default(),
        input_revision: 1,
        decided_revision: 0,
        retry_granted: false,
        created_at: now.clone(),
        updated_at: now,
        last_event_seq: 0,
        min_event_seq: 1,
    }
}

fn mime_for(kind: MaterialKind) -> &'static str {
    match kind {
        MaterialKind::Text => "text/plain",
        _ => "application/octet-stream",
    }
}

fn write_blob(store: &Store, sha: &str, bytes: &[u8]) {
    let path = store.blob_path(sha);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

fn material_with_probe(
    store: &Store,
    id: &str,
    filename: &str,
    bytes: &[u8],
    kind: MaterialKind,
    share_allowed: bool,
    probe: ProbeResult,
) -> NewMaterial {
    let sha = sha256_hex(bytes);
    write_blob(store, &sha, bytes);
    NewMaterial {
        id: id.to_string(),
        filename: filename.to_string(),
        sha256: sha,
        size: bytes.len() as u64,
        kind,
        mime: mime_for(kind).to_string(),
        encoding: None,
        share_allowed,
        probe,
    }
}

fn material_with(
    store: &Store,
    id: &str,
    filename: &str,
    bytes: &[u8],
    kind: MaterialKind,
    share_allowed: bool,
) -> NewMaterial {
    material_with_probe(
        store,
        id,
        filename,
        bytes,
        kind,
        share_allowed,
        ProbeResult::default(),
    )
}

fn material_without_blob(
    id: &str,
    filename: &str,
    bytes: &[u8],
    kind: MaterialKind,
) -> NewMaterial {
    NewMaterial {
        id: id.to_string(),
        filename: filename.to_string(),
        sha256: sha256_hex(bytes),
        size: bytes.len() as u64,
        kind,
        mime: mime_for(kind).to_string(),
        encoding: None,
        share_allowed: false,
        probe: ProbeResult::default(),
    }
}

fn req(name: &str, sha: Option<&str>) -> MaterialRequirement {
    MaterialRequirement {
        name: name.to_string(),
        sha256: sha.map(str::to_string),
    }
}

async fn create_problem(
    h: &Harness,
    pid: &str,
    target: &str,
    markers: Vec<&str>,
    materials: &[NewMaterial],
) {
    h.store
        .create_problem(&problem_record(pid, target, markers), materials)
        .await
        .unwrap();
}

fn workspace_rel(pid: &str, aid: &str) -> String {
    format!("problems/{pid}/attempts/{aid}/workspace")
}

fn log_rel(pid: &str, aid: &str) -> String {
    format!("problems/{pid}/attempts/{aid}/attempt.log")
}

fn ws_abs(h: &Harness, pid: &str, aid: &str) -> PathBuf {
    h.store.data_dir().join(workspace_rel(pid, aid))
}

fn log_abs(h: &Harness, pid: &str, aid: &str) -> PathBuf {
    h.store.data_dir().join(log_rel(pid, aid))
}

async fn insert_task(
    store: &Store,
    pid: &str,
    task_id: &str,
    kind: TaskKind,
    title: &str,
    input: Value,
    requirements: Vec<MaterialRequirement>,
) {
    let now = now_rfc3339();
    let tid = task_id.to_string();
    let pid = pid.to_string();
    let title = title.to_string();
    let input_json = serde_json::to_string(&input).unwrap();
    let req_json = serde_json::to_string(&requirements).unwrap();
    let dedupe = format!("dk_{task_id}");
    store
        .with_tx(move |tx| {
            tx.execute(
                "INSERT INTO tasks(id, problem_id, dedupe_key, kind, title, input_json, requirements_json, status, attempt_count, created_at, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,'queued',0,?8,?8)",
                params![tid, pid, dedupe, kind.as_str(), title, input_json, req_json, now],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn add_attempt(
    store: &Store,
    pid: &str,
    task_id: &str,
    attempt_id: &str,
    attempt_no: i64,
    restored_from: Option<&str>,
    material_versions: &[String],
    cancel_requested: bool,
    via_claim: bool,
) {
    add_attempt_with_paths(
        store,
        pid,
        task_id,
        attempt_id,
        attempt_no,
        &workspace_rel(pid, attempt_id),
        &log_rel(pid, attempt_id),
        restored_from,
        material_versions,
        cancel_requested,
        via_claim,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn add_attempt_with_paths(
    store: &Store,
    pid: &str,
    task_id: &str,
    attempt_id: &str,
    attempt_no: i64,
    ws_rel: &str,
    log_rel: &str,
    restored_from: Option<&str>,
    material_versions: &[String],
    cancel_requested: bool,
    via_claim: bool,
) {
    let now = now_rfc3339();
    let aid = attempt_id.to_string();
    let tid = task_id.to_string();
    let pid_s = pid.to_string();
    let ws = ws_rel.to_string();
    let log_path = log_rel.to_string();
    let restored = restored_from.map(str::to_string);
    let versions = serde_json::to_string(material_versions).unwrap();
    let cancel = if cancel_requested { 1i64 } else { 0 };
    let status = if via_claim { "queued" } else { "running" };
    let started: Option<String> = if via_claim { None } else { Some(now.clone()) };
    store
        .with_tx(move |tx| {
            tx.execute(
                "INSERT INTO task_attempts(id, task_id, problem_id, attempt_no, status, workspace_path, log_path, restored_from_snapshot_id, material_versions_json, cancel_requested, created_at, started_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![aid, tid, pid_s, attempt_no, status, ws, log_path, restored, versions, cancel, now, started],
            )?;
            tx.execute(
                "UPDATE tasks SET current_attempt_id=?1, status=?2, attempt_count=?3, updated_at=?4 WHERE id=?5",
                params![aid, status, attempt_no, now, tid],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    if via_claim {
        let claimed = store
            .claim_next_attempt(20)
            .await
            .unwrap()
            .expect("attempt must be claimable");
        assert_eq!(claimed.attempt_id, attempt_id);
        assert_eq!(claimed.problem_id, pid);
    }
}

async fn run_attempt(h: &Harness, pid: &str, tid: &str, aid: &str) -> FinalizeResult {
    h.executor
        .run_attempt(pid, tid, aid, CancellationToken::new())
        .await
        .expect("run_attempt should finalize and return Ok")
}

/// Insert and claim a single-attempt task.
#[allow(clippy::too_many_arguments)]
async fn start_task(
    h: &Harness,
    pid: &str,
    tid: &str,
    aid: &str,
    kind: TaskKind,
    title: &str,
    input: Value,
    requirements: Vec<MaterialRequirement>,
) {
    insert_task(&h.store, pid, tid, kind, title, input, requirements).await;
    add_attempt(&h.store, pid, tid, aid, 1, None, &[], false, true).await;
}

fn caps() -> CapabilitiesView {
    let module = || CapabilityModuleView {
        mode: "test".to_string(),
        configured: true,
        detail: None,
    };
    CapabilitiesView {
        version: API_VERSION.to_string(),
        workflow: module(),
        fingerprint: module(),
        search: module(),
        dialogue: module(),
        max_workers: 5,
        max_upload_bytes: 10 * 1024 * 1024,
        max_files_per_upload: 20,
        event_retention: None,
        supported_extensions: Vec::new(),
    }
}

async fn load_state(h: &Harness, pid: &str) -> ProblemState {
    h.store.load_state(pid, caps()).await.unwrap()
}

fn report<'a>(state: &'a ProblemState, aid: &str) -> &'a ReportView {
    state
        .reports
        .iter()
        .find(|r| r.attempt_id == aid)
        .unwrap_or_else(|| panic!("no report for attempt {aid}"))
}

fn task_view<'a>(state: &'a ProblemState, tid: &str) -> &'a TaskView {
    state
        .tasks
        .iter()
        .find(|t| t.id == tid)
        .unwrap_or_else(|| panic!("no task {tid}"))
}

fn attempt_view<'a>(state: &'a ProblemState, aid: &str) -> &'a AttemptView {
    state
        .tasks
        .iter()
        .flat_map(|t| t.attempts.iter())
        .find(|a| a.id == aid)
        .unwrap_or_else(|| panic!("no attempt {aid}"))
}

fn snapshot_view<'a>(state: &'a ProblemState, sid: &str) -> &'a SnapshotView {
    state
        .snapshots
        .iter()
        .find(|s| s.id == sid)
        .unwrap_or_else(|| panic!("no snapshot {sid}"))
}

fn validate_snapshot_row(h: &Harness, state: &ProblemState, sid: &str) -> SnapshotManifest {
    let view = snapshot_view(state, sid);
    assert!(view.recoverable, "snapshot {sid} should be recoverable");
    assert_eq!(view.status, "ready");
    snapshots::validate_snapshot(h.store.data_dir(), view)
        .unwrap_or_else(|err| panic!("snapshot {sid} failed validation: {err}"))
}

fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

async fn wait_for_file(path: &Path, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if path.exists() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn process_alive(pid: u32) -> bool {
    // Treat zombies as dead: an orphaned child may briefly wait for PID 1 to
    // reap it, which must not make the kill assertion flaky.
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        if let Some(idx) = stat.rfind(')') {
            if let Some(state) = stat[idx + 1..].trim_start().chars().next() {
                if state == 'Z' || state == 'X' {
                    return false;
                }
            }
        }
    }
    // SAFETY: signal 0 only checks for existence; no signal is delivered.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

async fn wait_until_dead(pid: u32, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if !process_alive(pid) {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn read_pid_file(path: &Path) -> u32 {
    read_text(path).trim().parse::<u32>().expect("pid file")
}

// ---------------------------------------------------------------------------
// text_analysis
// ---------------------------------------------------------------------------

#[tokio::test]
async fn text_analysis_m1_concurrent_attempts_persist_reports_snapshots_and_logs() {
    let h = harness();
    let text = b"alpha\nbeta\nalpha\n";
    let mat = material_with(
        &h.store,
        "m_notes",
        "notes.txt",
        text,
        MaterialKind::Text,
        false,
    );
    let sha = mat.sha256.clone();
    create_problem(&h, "p1", "统计文件内容", vec![], &[mat]).await;
    let requirements = vec![req("notes.txt", Some(&sha))];
    insert_task(
        &h.store,
        "p1",
        "t_lines",
        TaskKind::TextAnalysis,
        "统计行数",
        json!({"mode": "lines", "material_id": "m_notes", "filename": "notes.txt"}),
        requirements.clone(),
    )
    .await;
    insert_task(
        &h.store,
        "p1",
        "t_freq",
        TaskKind::TextAnalysis,
        "统计词频",
        json!({"mode": "token_frequencies", "material_id": "m_notes", "filename": "notes.txt"}),
        requirements,
    )
    .await;
    add_attempt(
        &h.store,
        "p1",
        "t_lines",
        "a_lines",
        1,
        None,
        &[],
        false,
        true,
    )
    .await;
    add_attempt(
        &h.store,
        "p1",
        "t_freq",
        "a_freq",
        1,
        None,
        &[],
        false,
        true,
    )
    .await;

    let (r_lines, r_freq) = tokio::join!(
        h.executor
            .run_attempt("p1", "t_lines", "a_lines", CancellationToken::new()),
        h.executor
            .run_attempt("p1", "t_freq", "a_freq", CancellationToken::new()),
    );
    let r_lines = r_lines.unwrap();
    let r_freq = r_freq.unwrap();
    assert!(!r_lines.late);
    assert!(!r_lines.replayed);
    assert!(!r_lines.stopped_transition);
    assert_eq!(r_lines.task_status, TaskStatus::Completed);
    assert_eq!(r_freq.task_status, TaskStatus::Completed);
    assert!(r_lines.snapshot_id.is_some());
    assert!(r_freq.snapshot_id.is_some());
    assert_ne!(r_lines.snapshot_id, r_freq.snapshot_id);

    let st = load_state(&h, "p1").await;
    let lines = report(&st, "a_lines");
    assert_eq!(lines.status, ReportStatus::Completed);
    assert_eq!(lines.known, vec!["line_count=3"]);
    assert_eq!(
        lines.summary,
        "文件 notes.txt 共 3 行（保留末尾换行语义）。"
    );
    assert_eq!(lines.task_title.as_deref(), Some("统计行数"));
    assert!(lines.error.is_none());
    assert!(lines.snapshot_id.is_some());

    let freq = report(&st, "a_freq");
    assert_eq!(freq.status, ReportStatus::Completed);
    assert_eq!(
        freq.known,
        vec![
            "token_count=3",
            "distinct_tokens=2",
            "distinct_lines=2",
            "alpha=2",
            "beta=1",
        ]
    );
    assert!(freq.summary.contains("alpha 2 次"));
    assert!(freq.summary.contains("beta 1 次"));
    assert!(freq.summary.contains("不同内容 2 种"));
    assert!(freq.error.is_none());

    // Task and attempt state.
    assert_eq!(task_view(&st, "t_lines").status, TaskStatus::Completed);
    assert_eq!(task_view(&st, "t_freq").status, TaskStatus::Completed);
    assert_eq!(
        attempt_view(&st, "a_lines").status,
        AttemptStatus::Completed
    );
    assert_eq!(attempt_view(&st, "a_freq").status, AttemptStatus::Completed);
    // The executor persisted the material versions it actually used.
    assert_eq!(
        attempt_view(&st, "a_lines").material_versions,
        vec!["m_notes".to_string()]
    );
    assert_eq!(
        attempt_view(&st, "a_freq").material_versions,
        vec!["m_notes".to_string()]
    );

    // Snapshot rows and files.
    assert_eq!(st.snapshots.len(), 2);
    for rid in [&lines.snapshot_id, &freq.snapshot_id] {
        let sid = rid.as_ref().unwrap();
        let manifest = validate_snapshot_row(&h, &st, sid);
        assert_eq!(manifest.problem_id, "p1");
        assert_eq!(manifest.format_version, 1);
        assert_eq!(manifest.material_versions, vec!["m_notes".to_string()]);
        assert_eq!(manifest.files.len(), 1);
        assert_eq!(manifest.files[0].path, "notes.txt");
        assert_eq!(manifest.files[0].sha256, sha);
        assert_eq!(manifest.files[0].size, text.len() as u64);
    }
    // Each attempt has its own copy; the blob is untouched.
    assert_eq!(
        std::fs::read(ws_abs(&h, "p1", "a_lines").join("notes.txt")).unwrap(),
        text
    );
    assert_eq!(
        std::fs::read(ws_abs(&h, "p1", "a_freq").join("notes.txt")).unwrap(),
        text
    );
    assert_eq!(std::fs::read(h.store.blob_path(&sha)).unwrap(), text);
    assert_eq!(
        sha256_hex(&std::fs::read(h.store.blob_path(&sha)).unwrap()),
        sha
    );

    // Logs hold the raw result values for the Observer.
    let lines_log = read_text(&log_abs(&h, "p1", "a_lines"));
    assert!(lines_log.contains("line_count=3"));
    assert!(lines_log.contains("=== Baton attempt log ==="));
    assert!(!lines_log.to_lowercase().contains("api_key"));
    let freq_log = read_text(&log_abs(&h, "p1", "a_freq"));
    assert!(freq_log.contains("alpha=2"));
    assert!(freq_log.contains("beta=1"));
    assert!(freq_log.contains("distinct_tokens=2"));

    // Nothing auto-solves the problem or creates candidates/conclusions.
    assert_eq!(st.problem.status, ProblemStatus::Running);
    assert!(st.problem.outcome.is_none());
    assert!(st.candidates.is_empty());
    assert!(st.conclusions.is_empty());
    assert_eq!(st.reports.len(), 2);
}

#[tokio::test]
async fn text_analysis_distinct_bom_and_invalid_utf8() {
    let h = harness();
    let distinct_bytes = b"a\nb\na\nc\n";
    let mut bom_bytes = vec![0xEF, 0xBB, 0xBF];
    bom_bytes.extend_from_slice(b"x\ny\n");
    let bad_bytes = b"\xff\xfe\x00\x01";
    let m_distinct = material_with(
        &h.store,
        "m_distinct",
        "distinct.txt",
        distinct_bytes,
        MaterialKind::Text,
        false,
    );
    let m_bom = material_with(
        &h.store,
        "m_bom",
        "bom.txt",
        &bom_bytes,
        MaterialKind::Text,
        false,
    );
    let m_bad = material_with(
        &h.store,
        "m_bad",
        "bad.txt",
        bad_bytes,
        MaterialKind::Text,
        false,
    );
    let sha_bom = m_bom.sha256.clone();
    create_problem(&h, "p1", "检查文本", vec![], &[m_distinct, m_bom, m_bad]).await;

    start_task(
        &h,
        "p1",
        "t_distinct",
        "a_distinct",
        TaskKind::TextAnalysis,
        "统计不同内容",
        json!({"mode": "distinct"}),
        vec![req("distinct.txt", None)],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_bom",
        "a_bom",
        TaskKind::TextAnalysis,
        "统计行数",
        json!({"mode": "lines"}),
        vec![req("bom.txt", None)],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_bad",
        "a_bad",
        TaskKind::TextAnalysis,
        "分析非法文本",
        json!({"mode": "lines"}),
        vec![req("bad.txt", None)],
    )
    .await;

    let (r1, r2, r3) = tokio::join!(
        h.executor
            .run_attempt("p1", "t_distinct", "a_distinct", CancellationToken::new()),
        h.executor
            .run_attempt("p1", "t_bom", "a_bom", CancellationToken::new()),
        h.executor
            .run_attempt("p1", "t_bad", "a_bad", CancellationToken::new()),
    );
    assert!(r1.is_ok() && r2.is_ok() && r3.is_ok());

    let st = load_state(&h, "p1").await;
    let distinct = report(&st, "a_distinct");
    assert_eq!(distinct.status, ReportStatus::Completed);
    assert_eq!(
        distinct.known,
        vec!["distinct_tokens=3", "distinct_lines=3"]
    );

    let bom = report(&st, "a_bom");
    assert_eq!(bom.status, ReportStatus::Completed);
    // BOM is stripped before analysis; the workspace copy keeps the original bytes.
    assert_eq!(bom.known, vec!["line_count=2"]);
    assert_eq!(
        std::fs::read(ws_abs(&h, "p1", "a_bom").join("bom.txt")).unwrap(),
        bom_bytes
    );
    assert_eq!(sha256_hex(&bom_bytes), sha_bom);

    let bad = report(&st, "a_bad");
    assert_eq!(bad.status, ReportStatus::Failed);
    assert!(bad.error.as_deref().unwrap().contains("UTF-8"));
    assert!(bad.summary.contains("文本分析失败"));
    assert!(bad.known.is_empty());
    let bad_snap = bad
        .snapshot_id
        .as_ref()
        .expect("failed text run still snapshots");
    let manifest = validate_snapshot_row(&h, &st, bad_snap);
    assert_eq!(
        manifest
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["bad.txt"]
    );
    let bad_log = read_text(&log_abs(&h, "p1", "a_bad"));
    assert!(bad_log.contains("UTF-8"));
    assert!(bad_log.contains("读取失败"));
    assert_eq!(task_view(&st, "t_bad").status, TaskStatus::Failed);
    assert_eq!(attempt_view(&st, "a_bad").status, AttemptStatus::Failed);
}

#[tokio::test]
async fn requirements_pin_versions_and_empty_requirements_copy_latest() {
    let h = harness();
    let old = b"old\n";
    let new = b"new\n";
    let other = b"other\n";
    let m_old = material_with(
        &h.store,
        "m_old",
        "notes.txt",
        old,
        MaterialKind::Text,
        false,
    );
    let m_new = material_with(
        &h.store,
        "m_new",
        "notes.txt",
        new,
        MaterialKind::Text,
        false,
    );
    let m_other = material_with(
        &h.store,
        "m_other",
        "other.txt",
        other,
        MaterialKind::Text,
        false,
    );
    let old_sha = m_old.sha256.clone();
    let new_sha = m_new.sha256.clone();
    create_problem(&h, "p1", "比较版本", vec![], &[m_old, m_new, m_other]).await;

    // Pinned to the old version even though a newer notes.txt exists.
    start_task(
        &h,
        "p1",
        "t_pinned",
        "a_pinned",
        TaskKind::TextAnalysis,
        "固定版本行数",
        json!({"mode": "lines"}),
        vec![req("notes.txt", Some(&old_sha))],
    )
    .await;
    // Unpinned requirement resolves to the latest version.
    start_task(
        &h,
        "p1",
        "t_latest",
        "a_latest",
        TaskKind::TextAnalysis,
        "最新版本词频",
        json!({"mode": "token_frequencies"}),
        vec![req("notes.txt", None)],
    )
    .await;
    // No requirements: copy the latest version of every filename.
    start_task(
        &h,
        "p1",
        "t_empty",
        "a_empty",
        TaskKind::TextAnalysis,
        "全部材料",
        json!({"mode": "lines"}),
        vec![],
    )
    .await;

    let (r1, r2, r3) = tokio::join!(
        h.executor
            .run_attempt("p1", "t_pinned", "a_pinned", CancellationToken::new()),
        h.executor
            .run_attempt("p1", "t_latest", "a_latest", CancellationToken::new()),
        h.executor
            .run_attempt("p1", "t_empty", "a_empty", CancellationToken::new()),
    );
    assert!(r1.is_ok() && r2.is_ok() && r3.is_ok());
    let st = load_state(&h, "p1").await;

    let pinned = report(&st, "a_pinned");
    assert_eq!(pinned.status, ReportStatus::Completed);
    assert_eq!(pinned.known, vec!["line_count=1"]);
    assert_eq!(
        read_text(&ws_abs(&h, "p1", "a_pinned").join("notes.txt")),
        "old\n"
    );
    assert_eq!(
        attempt_view(&st, "a_pinned").material_versions,
        vec!["m_old".to_string()]
    );
    assert!(
        validate_snapshot_row(&h, &st, pinned.snapshot_id.as_ref().unwrap())
            .material_versions
            .contains(&"m_old".to_string())
    );

    let latest = report(&st, "a_latest");
    assert_eq!(latest.status, ReportStatus::Completed);
    assert_eq!(
        latest.known,
        vec![
            "token_count=1",
            "distinct_tokens=1",
            "distinct_lines=1",
            "new=1",
        ]
    );
    assert_eq!(
        read_text(&ws_abs(&h, "p1", "a_latest").join("notes.txt")),
        "new\n"
    );
    assert_eq!(
        attempt_view(&st, "a_latest").material_versions,
        vec!["m_new".to_string()]
    );

    let empty = report(&st, "a_empty");
    assert_eq!(empty.status, ReportStatus::Completed);
    // Workspace files are sorted; notes.txt comes first and is the latest version.
    assert_eq!(empty.known, vec!["line_count=1"]);
    assert!(empty.summary.contains("notes.txt"));
    let empty_ws = ws_abs(&h, "p1", "a_empty");
    assert_eq!(read_text(&empty_ws.join("notes.txt")), "new\n");
    assert_eq!(read_text(&empty_ws.join("other.txt")), "other\n");
    let mut expected_versions = vec!["m_new".to_string(), "m_other".to_string()];
    expected_versions.sort();
    assert_eq!(
        attempt_view(&st, "a_empty").material_versions,
        expected_versions
    );
    let manifest = validate_snapshot_row(&h, &st, empty.snapshot_id.as_ref().unwrap());
    assert_eq!(
        manifest
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["notes.txt", "other.txt"]
    );
    assert_eq!(manifest.material_versions, expected_versions);
    // Blobs were never modified.
    assert_eq!(std::fs::read(h.store.blob_path(&old_sha)).unwrap(), old);
    assert_eq!(std::fs::read(h.store.blob_path(&new_sha)).unwrap(), new);
}

// ---------------------------------------------------------------------------
// Waiting material / conflicts / blob failures
// ---------------------------------------------------------------------------

#[tokio::test]
async fn waiting_material_reports_all_blockers_and_writes_valid_snapshot() {
    let h = harness();
    let existing = b"ok\n";
    let notes = b"v1\n";
    let m_existing = material_with(
        &h.store,
        "m_existing",
        "existing.txt",
        existing,
        MaterialKind::Text,
        false,
    );
    let m_notes = material_with(
        &h.store,
        "m_notes",
        "notes.txt",
        notes,
        MaterialKind::Text,
        false,
    );
    create_problem(&h, "p1", "等待材料", vec![], &[m_existing, m_notes]).await;
    let expected_sha = "a".repeat(64);
    let wrong_sha = "b".repeat(64);

    start_task(
        &h,
        "p1",
        "t_wait",
        "a_wait",
        TaskKind::TextAnalysis,
        "等待多个附件",
        json!({"mode": "lines"}),
        vec![
            req("existing.txt", None),
            req("missing.bin", Some(&expected_sha)),
            req("also_missing.dat", None),
        ],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_mismatch",
        "a_mismatch",
        TaskKind::TextAnalysis,
        "等待固定版本",
        json!({"mode": "lines"}),
        vec![req("notes.txt", Some(&wrong_sha))],
    )
    .await;

    let (r1, r2) = tokio::join!(
        h.executor
            .run_attempt("p1", "t_wait", "a_wait", CancellationToken::new()),
        h.executor
            .run_attempt("p1", "t_mismatch", "a_mismatch", CancellationToken::new()),
    );
    assert!(r1.is_ok() && r2.is_ok());
    let st = load_state(&h, "p1").await;

    let wait = report(&st, "a_wait");
    assert_eq!(wait.status, ReportStatus::WaitingMaterial);
    assert_eq!(wait.blockers.len(), 2);
    let b0 = &wait.blockers[0];
    assert_eq!(b0.code, "missing_material");
    assert_eq!(b0.name.as_deref(), Some("missing.bin"));
    assert_eq!(b0.sha256.as_deref(), Some(expected_sha.as_str()));
    assert_eq!(b0.expected_version.as_deref(), Some(expected_sha.as_str()));
    assert!(b0.message.contains("missing.bin"));
    let b1 = &wait.blockers[1];
    assert_eq!(b1.name.as_deref(), Some("also_missing.dat"));
    assert!(b1.sha256.is_none());
    assert!(wait.summary.contains("missing.bin"));
    assert!(wait.summary.contains("also_missing.dat"));
    assert!(wait.summary.contains("缺少"));
    assert!(wait.error.is_none());
    assert!(wait.known.is_empty());
    // The satisfiable requirement was copied and the snapshot is valid.
    let wait_ws = ws_abs(&h, "p1", "a_wait");
    assert_eq!(read_text(&wait_ws.join("existing.txt")), "ok\n");
    assert!(!wait_ws.join("missing.bin").exists());
    assert_eq!(
        attempt_view(&st, "a_wait").material_versions,
        vec!["m_existing".to_string()]
    );
    let wait_sid = wait
        .snapshot_id
        .as_ref()
        .expect("waiting report keeps a snapshot");
    let manifest = validate_snapshot_row(&h, &st, wait_sid);
    assert_eq!(
        manifest
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["existing.txt"]
    );
    assert_eq!(manifest.material_versions, vec!["m_existing".to_string()]);
    assert_eq!(task_view(&st, "t_wait").status, TaskStatus::WaitingMaterial);
    assert_eq!(
        attempt_view(&st, "a_wait").status,
        AttemptStatus::WaitingMaterial
    );
    let wait_log = read_text(&log_abs(&h, "p1", "a_wait"));
    assert!(wait_log.contains("missing.bin"));
    assert!(wait_log.contains("also_missing.dat"));
    assert!(wait_log.contains("已复制附件"));
    // The waiting branch must not run the text analysis.
    assert!(!wait_log.contains("line_count="));

    let mismatch = report(&st, "a_mismatch");
    assert_eq!(mismatch.status, ReportStatus::WaitingMaterial);
    assert_eq!(mismatch.blockers.len(), 1);
    assert_eq!(mismatch.blockers[0].name.as_deref(), Some("notes.txt"));
    assert_eq!(
        mismatch.blockers[0].sha256.as_deref(),
        Some(wrong_sha.as_str())
    );
    assert!(mismatch.summary.contains("notes.txt"));
    let mm_ws = ws_abs(&h, "p1", "a_mismatch");
    assert!(mm_ws.is_dir());
    assert_eq!(std::fs::read_dir(&mm_ws).unwrap().count(), 0);
    assert!(attempt_view(&st, "a_mismatch").material_versions.is_empty());
    let mm_manifest = validate_snapshot_row(&h, &st, mismatch.snapshot_id.as_ref().unwrap());
    assert!(mm_manifest.files.is_empty());
    assert_eq!(
        task_view(&st, "t_mismatch").status,
        TaskStatus::WaitingMaterial
    );
    // No task content was executed in either attempt.
    let mm_log = read_text(&log_abs(&h, "p1", "a_mismatch"));
    assert!(!mm_log.contains("line_count="));
}

#[tokio::test]
async fn conflicting_same_name_requirements_fail_without_silent_overwrite() {
    let h = harness();
    let m_old = material_with(
        &h.store,
        "m_old",
        "notes.txt",
        b"old\n",
        MaterialKind::Text,
        false,
    );
    let m_new = material_with(
        &h.store,
        "m_new",
        "notes.txt",
        b"new\n",
        MaterialKind::Text,
        false,
    );
    let sha_old = m_old.sha256.clone();
    let sha_new = m_new.sha256.clone();
    create_problem(&h, "p1", "版本冲突", vec![], &[m_old, m_new]).await;
    start_task(
        &h,
        "p1",
        "t_conflict",
        "a_conflict",
        TaskKind::TextAnalysis,
        "冲突需求",
        json!({"mode": "lines"}),
        vec![
            req("notes.txt", Some(&sha_old)),
            req("notes.txt", Some(&sha_new)),
        ],
    )
    .await;
    let result = run_attempt(&h, "p1", "t_conflict", "a_conflict").await;
    assert_eq!(result.task_status, TaskStatus::Failed);

    let st = load_state(&h, "p1").await;
    let rep = report(&st, "a_conflict");
    assert_eq!(rep.status, ReportStatus::Failed);
    let error = rep.error.as_deref().unwrap_or_default();
    assert!(
        error.contains("冲突"),
        "error should mention conflict: {error}"
    );
    assert!(error.contains("notes.txt"));
    assert!(rep.summary.contains("准备附件失败"));
    assert!(rep.known.is_empty());
    assert!(rep.blockers.is_empty());
    // Nothing was copied (no silent overwrite of either version).
    let ws = ws_abs(&h, "p1", "a_conflict");
    assert!(ws.is_dir());
    assert_eq!(std::fs::read_dir(&ws).unwrap().count(), 0);
    // Resolved versions are recorded (both pinned versions).
    let mut expected = vec!["m_new".to_string(), "m_old".to_string()];
    expected.sort();
    assert_eq!(attempt_view(&st, "a_conflict").material_versions, expected);
    // A failed run still produces a valid snapshot of the (empty) workspace.
    let manifest = validate_snapshot_row(&h, &st, rep.snapshot_id.as_ref().unwrap());
    assert!(manifest.files.is_empty());
    assert_eq!(manifest.material_versions, expected);
    let log = read_text(&log_abs(&h, "p1", "a_conflict"));
    assert!(log.contains("冲突"));
    assert!(!log.contains("line_count="));
}

#[tokio::test]
async fn missing_blob_fails_clearly_and_still_snapshots() {
    let h = harness();
    // Material row exists but its blob is never written.
    let m = material_without_blob("m_noblob", "notes.txt", b"ghost\n", MaterialKind::Text);
    let sha = m.sha256.clone();
    create_problem(&h, "p1", "缺失原件", vec![], &[m]).await;
    start_task(
        &h,
        "p1",
        "t_missing_blob",
        "a_missing_blob",
        TaskKind::TextAnalysis,
        "读取缺失原件",
        json!({"mode": "lines"}),
        vec![req("notes.txt", Some(&sha))],
    )
    .await;
    let result = run_attempt(&h, "p1", "t_missing_blob", "a_missing_blob").await;
    assert_eq!(result.task_status, TaskStatus::Failed);
    let st = load_state(&h, "p1").await;
    let rep = report(&st, "a_missing_blob");
    assert_eq!(rep.status, ReportStatus::Failed);
    let error = rep.error.as_deref().unwrap_or_default();
    assert!(error.contains("原始附件缺失"), "error: {error}");
    assert!(error.contains("blob"));
    assert!(error.contains("notes.txt"));
    assert!(rep.summary.contains("准备附件失败"));
    assert!(rep.known.is_empty());
    assert!(rep.unknown.iter().any(|u| u.contains("附件复制失败")));
    assert_eq!(
        attempt_view(&st, "a_missing_blob").material_versions,
        vec!["m_noblob".to_string()]
    );
    // Snapshot is still attempted: valid, but the workspace is empty.
    let manifest = validate_snapshot_row(&h, &st, rep.snapshot_id.as_ref().unwrap());
    assert!(manifest.files.is_empty());
    let ws = ws_abs(&h, "p1", "a_missing_blob");
    assert!(ws.is_dir());
    assert_eq!(std::fs::read_dir(&ws).unwrap().count(), 0);
    let log = read_text(&log_abs(&h, "p1", "a_missing_blob"));
    assert!(log.contains("复制附件失败"));
    assert!(log.contains("blob"));
    assert!(!log.contains("line_count="));
}

// ---------------------------------------------------------------------------
// Snapshot failure injection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn injected_snapshot_failure_marks_failed_and_keeps_results_and_blockers() {
    let h = harness();
    let text = b"alpha\nbeta\nalpha\n";
    let m = material_with(
        &h.store,
        "m_notes",
        "notes.txt",
        text,
        MaterialKind::Text,
        false,
    );
    let sha = m.sha256.clone();
    create_problem(&h, "p1", "快照故障", vec![], &[m]).await;

    start_task(
        &h,
        "p1",
        "t_first",
        "a_first",
        TaskKind::TextAnalysis,
        "首次失败",
        json!({"mode": "lines"}),
        vec![req("notes.txt", Some(&sha))],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_second",
        "a_second",
        TaskKind::TextAnalysis,
        "随后成功",
        json!({"mode": "lines"}),
        vec![req("notes.txt", Some(&sha))],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_waiting",
        "a_waiting",
        TaskKind::TextAnalysis,
        "等待并失败",
        json!({"mode": "lines"}),
        vec![req("missing.txt", Some(&"c".repeat(64)))],
    )
    .await;

    // First attempt: injected snapshot failure on a completed result.
    h.config.faults.fail_next_snapshot_writes(1);
    let r_first = run_attempt(&h, "p1", "t_first", "a_first").await;
    assert_eq!(r_first.task_status, TaskStatus::Failed);
    assert!(r_first.snapshot_id.is_none());

    let st = load_state(&h, "p1").await;
    let first = report(&st, "a_first");
    assert_eq!(first.status, ReportStatus::Failed);
    let error = first.error.as_deref().unwrap_or_default();
    assert!(
        error.starts_with("快照写入失败: "),
        "error must be prefixed: {error}"
    );
    assert!(error.contains("注入故障") || error.contains("模拟"));
    // Known results from the successful text analysis are preserved.
    assert_eq!(first.known, vec!["line_count=3"]);
    assert!(first.snapshot_id.is_none());
    assert!(first.summary.contains("快照写入失败"));
    assert!(first.summary.contains("文件 notes.txt 共 3 行"));
    assert!(attempt_view(&st, "a_first").snapshot_id.is_none());
    // No snapshot row and no final snapshot directory; the workspace remains.
    assert_eq!(st.snapshots.len(), 0);
    let snapshots_dir = h.store.data_dir().join("problems/p1/snapshots");
    if snapshots_dir.exists() {
        assert_eq!(
            std::fs::read_dir(&snapshots_dir).unwrap().count(),
            0,
            "injected failure must not leave temp or final snapshot directories"
        );
    }
    assert_eq!(
        read_text(&ws_abs(&h, "p1", "a_first").join("notes.txt")),
        "alpha\nbeta\nalpha\n"
    );
    let first_log = read_text(&log_abs(&h, "p1", "a_first"));
    assert!(first_log.contains("快照写入失败"));
    assert!(first_log.contains("line_count=3"));
    assert!(first_log.contains("报告状态改为 failed"));
    assert_eq!(read_text(&h.store.blob_path(&sha)).as_bytes(), text);

    // Second attempt: the injected failure was consumed, so this one succeeds.
    let r_second = run_attempt(&h, "p1", "t_second", "a_second").await;
    assert_eq!(r_second.task_status, TaskStatus::Completed);
    let second_sid = r_second
        .snapshot_id
        .clone()
        .expect("snapshot should be published");
    let st = load_state(&h, "p1").await;
    let second = report(&st, "a_second");
    assert_eq!(second.status, ReportStatus::Completed);
    assert_eq!(second.known, vec!["line_count=3"]);
    let manifest = validate_snapshot_row(&h, &st, &second_sid);
    assert_eq!(manifest.files.len(), 1);

    // Third attempt: waiting for material, snapshot failure -> failed while
    // preserving blockers and the waiting explanation.
    h.config.faults.fail_next_snapshot_writes(1);
    let r_wait = run_attempt(&h, "p1", "t_waiting", "a_waiting").await;
    assert_eq!(r_wait.task_status, TaskStatus::Failed);
    assert!(r_wait.snapshot_id.is_none());
    let st = load_state(&h, "p1").await;
    let waiting = report(&st, "a_waiting");
    assert_eq!(waiting.status, ReportStatus::Failed);
    let error = waiting.error.as_deref().unwrap_or_default();
    assert!(error.starts_with("快照写入失败: "), "error: {error}");
    assert!(
        error.contains("原等待原因"),
        "error should keep the waiting reason: {error}"
    );
    assert!(error.contains("missing.txt"));
    assert_eq!(waiting.blockers.len(), 1);
    assert_eq!(waiting.blockers[0].name.as_deref(), Some("missing.txt"));
    assert_eq!(
        waiting.blockers[0].sha256.as_deref(),
        Some("c".repeat(64).as_str())
    );
    assert!(waiting.summary.contains("快照写入失败"));
    assert!(waiting.summary.contains("missing.txt"));
    assert!(waiting.snapshot_id.is_none());
    assert_eq!(
        st.snapshots.len(),
        1,
        "only the second attempt published a snapshot"
    );
    // The waiting workspace still exists and still lacks the missing file.
    let wait_ws = ws_abs(&h, "p1", "a_waiting");
    assert!(wait_ws.is_dir());
    assert_eq!(std::fs::read_dir(&wait_ws).unwrap().count(), 0);
    let wait_log = read_text(&log_abs(&h, "p1", "a_waiting"));
    assert!(wait_log.contains("快照写入失败"));
    assert!(wait_log.contains("missing.txt"));
}

#[tokio::test]
async fn snapshot_too_large_skips_snapshot_and_keeps_completed_result() {
    let h = harness();
    create_problem(&h, "p1", "超大大文件", vec![], &[]).await;
    start_task(
        &h,
        "p1",
        "t_big",
        "a_big",
        TaskKind::Shell,
        "生成超大工作区",
        json!({"command": "truncate -s 600M big.img && printf done", "timeout_secs": 20}),
        Vec::new(),
    )
    .await;

    let result = run_attempt(&h, "p1", "t_big", "a_big").await;
    assert_eq!(result.task_status, TaskStatus::Completed);
    assert!(result.snapshot_id.is_none());

    let st = load_state(&h, "p1").await;
    let rep = report(&st, "a_big");
    assert_eq!(rep.status, ReportStatus::Completed);
    assert!(rep.error.is_none());
    assert!(rep.snapshot_id.is_none());
    assert!(
        rep.known
            .iter()
            .any(|k| k.starts_with("stdout: ") && k.contains("done")),
        "shell stdout must be preserved: {:?}",
        rep.known
    );
    assert!(
        rep.unknown.iter().any(|u| {
            u.contains("快照未生成") && u.contains("超过快照大小上限") && u.contains("结果仍已保留")
        }),
        "unknown must explain the skipped snapshot: {:?}",
        rep.unknown
    );
    assert!(
        rep.summary.contains("生成超大工作区") || !rep.summary.is_empty(),
        "summary must be preserved"
    );

    let log = read_text(&log_abs(&h, "p1", "a_big"));
    assert!(
        log.contains("[snapshot] 工作区超过快照大小上限，跳过快照（原任务结果保留）"),
        "log should record the skipped snapshot: {log}"
    );
    assert!(!log.contains("报告状态改为 failed"));

    assert_eq!(st.snapshots.len(), 0);
    let snaps = h.store.data_dir().join("problems/p1/snapshots");
    if snaps.exists() {
        assert_eq!(
            std::fs::read_dir(&snaps).unwrap().count(),
            0,
            "skipped snapshot must not leave temp/final directories"
        );
    }
    let big = ws_abs(&h, "p1", "a_big").join("big.img");
    assert_eq!(
        std::fs::metadata(&big).unwrap().len(),
        600 * 1024 * 1024,
        "workspace file should exceed the 512 MiB snapshot limit"
    );
}

// ---------------------------------------------------------------------------
// shell
// ---------------------------------------------------------------------------

#[tokio::test]
async fn shell_success_failure_flag_output_and_snapshot_restore() {
    let h = harness();
    let original = b"data\n";
    let m = material_with(
        &h.store,
        "m_sample",
        "sample.txt",
        original,
        MaterialKind::Text,
        false,
    );
    let sha = m.sha256.clone();
    create_problem(&h, "p1", "shell 任务", vec![], &[m]).await;
    let requirements = vec![req("sample.txt", None)];

    let ok_cmd = "printf 'flag{shell_candidate_123}\\n'; printf 'err-line\\n' >&2; printf 'changed\\n' > result.txt; printf 'x' >> sample.txt";
    start_task(
        &h,
        "p1",
        "t_ok",
        "a_ok",
        TaskKind::Shell,
        "成功命令",
        json!({"command": ok_cmd, "timeout_secs": 10}),
        requirements.clone(),
    )
    .await;
    let fail_cmd = "printf 'partial-out\\n'; printf 'bad-news\\n' >&2; exit 7";
    start_task(
        &h,
        "p1",
        "t_fail",
        "a_fail",
        TaskKind::Shell,
        "非零退出",
        json!({"command": fail_cmd}),
        requirements,
    )
    .await;

    let (r_ok, r_fail) = tokio::join!(
        h.executor
            .run_attempt("p1", "t_ok", "a_ok", CancellationToken::new()),
        h.executor
            .run_attempt("p1", "t_fail", "a_fail", CancellationToken::new()),
    );
    let r_ok = r_ok.unwrap();
    let r_fail = r_fail.unwrap();
    assert_eq!(r_ok.task_status, TaskStatus::Completed);
    assert_eq!(r_fail.task_status, TaskStatus::Failed);

    let st = load_state(&h, "p1").await;
    let ok = report(&st, "a_ok");
    assert_eq!(ok.status, ReportStatus::Completed);
    assert!(ok.error.is_none());
    assert!(ok.summary.contains("成功"));
    let stdout_entry = ok
        .known
        .iter()
        .find(|k| k.starts_with("stdout: "))
        .expect("stdout summary in known");
    assert!(stdout_entry.contains("flag{shell_candidate_123}"));
    assert!(stdout_entry.ends_with('）'));
    let stderr_entry = ok
        .known
        .iter()
        .find(|k| k.starts_with("stderr: "))
        .expect("stderr summary in known");
    assert!(stderr_entry.contains("err-line"));
    assert!(ok.known.iter().all(|k| {
        k.rsplit_once('=')
            .map(|(_, v)| v.parse::<i64>().is_err())
            .unwrap_or(true)
    }));

    // Workspace modifications are isolated to this attempt's copy.
    let ok_ws = ws_abs(&h, "p1", "a_ok");
    assert_eq!(read_text(&ok_ws.join("result.txt")), "changed\n");
    assert_eq!(read_text(&ok_ws.join("sample.txt")), "data\nx");
    assert_eq!(std::fs::read(h.store.blob_path(&sha)).unwrap(), original);
    assert_eq!(
        attempt_view(&st, "a_ok").material_versions,
        vec!["m_sample".to_string()]
    );

    // Flag candidate is present raw in the attempt log between section headers.
    let ok_log = read_text(&log_abs(&h, "p1", "a_ok"));
    assert!(ok_log.contains("flag{shell_candidate_123}"));
    assert!(ok_log.contains("err-line"));
    assert!(ok_log.contains("----- stdout"));
    assert!(ok_log.contains("----- stderr"));
    assert!(ok_log.contains("退出码 0"));

    // Snapshot captures the modified workspace and restores it exactly.
    let ok_sid = ok.snapshot_id.as_ref().unwrap();
    let manifest = validate_snapshot_row(&h, &st, ok_sid);
    let paths: Vec<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, vec!["result.txt", "sample.txt"]);
    let restore_rel = "problems/p1/attempts/a_ok_restored/workspace";
    let restored = snapshots::restore_into_workspace(
        h.store.data_dir(),
        snapshot_view(&st, ok_sid),
        restore_rel,
    )
    .unwrap();
    assert_eq!(restored.snapshot_id, *ok_sid);
    let restored_ws = h.store.data_dir().join(restore_rel);
    assert_eq!(read_text(&restored_ws.join("result.txt")), "changed\n");
    assert_eq!(read_text(&restored_ws.join("sample.txt")), "data\nx");
    // The original attempt workspace is untouched by the restore.
    assert_eq!(read_text(&ok_ws.join("result.txt")), "changed\n");

    // Non-zero exit: failed report with exit code, output retained, snapshot kept.
    let fail = report(&st, "a_fail");
    assert_eq!(fail.status, ReportStatus::Failed);
    let error = fail.error.as_deref().unwrap_or_default();
    assert!(error.contains("退出码"), "error: {error}");
    assert!(error.contains('7'), "error: {error}");
    assert!(fail.summary.contains("失败"));
    assert!(fail
        .known
        .iter()
        .any(|k| k.starts_with("stdout: ") && k.contains("partial-out")));
    assert!(fail
        .known
        .iter()
        .any(|k| k.starts_with("stderr: ") && k.contains("bad-news")));
    let fail_sid = fail
        .snapshot_id
        .as_ref()
        .expect("failed shell still snapshots");
    let fail_manifest = validate_snapshot_row(&h, &st, fail_sid);
    assert_eq!(
        fail_manifest
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["sample.txt"]
    );
    assert_eq!(
        read_text(&ws_abs(&h, "p1", "a_fail").join("sample.txt")),
        "data\n"
    );
    let fail_log = read_text(&log_abs(&h, "p1", "a_fail"));
    assert!(fail_log.contains("bad-news"));
    assert!(fail_log.contains("退出码 7"));
    assert!(!fail_log.contains("flag{shell_candidate_123}"));
    // No candidate/conclusion auto-created by the executor.
    assert!(st.candidates.is_empty());
    assert!(st.conclusions.is_empty());
}

#[tokio::test]
async fn concurrent_shell_attempts_isolate_material_copies_and_restore_independently() {
    let h = harness();
    let original = b"base\n";
    let m = material_with(
        &h.store,
        "m_data",
        "data.txt",
        original,
        MaterialKind::Text,
        false,
    );
    let sha = m.sha256.clone();
    create_problem(&h, "p1", "并发隔离", vec![], &[m]).await;

    // Empty requirements + uses_materials copies the latest material versions.
    start_task(
        &h,
        "p1",
        "t_a",
        "a_a",
        TaskKind::Shell,
        "写入 A",
        json!({"command": "printf 'A\\n' > marker.txt; printf 'A' >> data.txt"}),
        vec![],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_b",
        "a_b",
        TaskKind::Shell,
        "写入 B",
        json!({"command": "printf 'B\\n' > marker.txt; printf 'B' >> data.txt"}),
        vec![],
    )
    .await;

    let (ra, rb) = tokio::join!(
        h.executor
            .run_attempt("p1", "t_a", "a_a", CancellationToken::new()),
        h.executor
            .run_attempt("p1", "t_b", "a_b", CancellationToken::new()),
    );
    assert!(ra.is_ok() && rb.is_ok());
    let st = load_state(&h, "p1").await;

    let ws_a = ws_abs(&h, "p1", "a_a");
    let ws_b = ws_abs(&h, "p1", "a_b");
    assert_eq!(read_text(&ws_a.join("data.txt")), "base\nA");
    assert_eq!(read_text(&ws_a.join("marker.txt")), "A\n");
    assert_eq!(read_text(&ws_b.join("data.txt")), "base\nB");
    assert_eq!(read_text(&ws_b.join("marker.txt")), "B\n");
    // Original attachment unchanged.
    assert_eq!(std::fs::read(h.store.blob_path(&sha)).unwrap(), original);
    assert_eq!(read_text(&ws_b.join("marker.txt")), "B\n");

    // Each snapshot restores its own workspace without touching the other.
    let rep_a = report(&st, "a_a");
    let rep_b = report(&st, "a_b");
    assert_eq!(rep_a.status, ReportStatus::Completed);
    assert_eq!(rep_b.status, ReportStatus::Completed);
    let sid_a = rep_a.snapshot_id.as_ref().unwrap();
    let sid_b = rep_b.snapshot_id.as_ref().unwrap();
    validate_snapshot_row(&h, &st, sid_a);
    validate_snapshot_row(&h, &st, sid_b);
    assert_eq!(
        attempt_view(&st, "a_a").material_versions,
        vec!["m_data".to_string()]
    );
    assert_eq!(
        attempt_view(&st, "a_b").material_versions,
        vec!["m_data".to_string()]
    );

    let restore_a = "problems/p1/attempts/a_a2/workspace";
    let restore_b = "problems/p1/attempts/a_b2/workspace";
    snapshots::restore_into_workspace(h.store.data_dir(), snapshot_view(&st, sid_a), restore_a)
        .unwrap();
    snapshots::restore_into_workspace(h.store.data_dir(), snapshot_view(&st, sid_b), restore_b)
        .unwrap();
    let ra_ws = h.store.data_dir().join(restore_a);
    let rb_ws = h.store.data_dir().join(restore_b);
    assert_eq!(read_text(&ra_ws.join("data.txt")), "base\nA");
    assert_eq!(read_text(&ra_ws.join("marker.txt")), "A\n");
    assert_eq!(read_text(&rb_ws.join("data.txt")), "base\nB");
    assert_eq!(read_text(&rb_ws.join("marker.txt")), "B\n");
    // Old attempt workspaces and snapshots still intact.
    assert_eq!(read_text(&ws_a.join("data.txt")), "base\nA");
    assert_eq!(read_text(&ws_b.join("data.txt")), "base\nB");
    validate_snapshot_row(&h, &st, sid_a);
    validate_snapshot_row(&h, &st, sid_b);
}

#[tokio::test]
async fn shell_timeout_kills_process_group_and_snapshots_current_workspace() {
    let h = harness();
    create_problem(&h, "p1", "超时任务", vec![], &[]).await;
    let command = "echo $$ > shell.pid; echo before-timeout > started.txt; sleep 30 & echo $! > child.pid; wait";
    start_task(
        &h,
        "p1",
        "t_timeout",
        "a_timeout",
        TaskKind::Shell,
        "超时命令",
        json!({"command": command, "timeout_secs": 1}),
        vec![],
    )
    .await;

    let started = std::time::Instant::now();
    let result = run_attempt(&h, "p1", "t_timeout", "a_timeout").await;
    let elapsed = started.elapsed();
    assert_eq!(result.task_status, TaskStatus::Failed);
    assert!(
        elapsed < Duration::from_secs(10),
        "timeout must fire promptly, took {elapsed:?}"
    );

    let st = load_state(&h, "p1").await;
    let rep = report(&st, "a_timeout");
    assert_eq!(rep.status, ReportStatus::Failed);
    let error = rep.error.as_deref().unwrap_or_default();
    assert_eq!(error, "命令执行超时（1 秒）");
    assert!(rep.summary.contains("超时"));
    assert!(rep.summary.contains("1 秒"));
    // The workspace state at timeout is snapshotted.
    let sid = rep
        .snapshot_id
        .as_ref()
        .expect("timed-out shell run keeps a snapshot");
    let manifest = validate_snapshot_row(&h, &st, sid);
    let paths: Vec<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    assert!(paths.contains(&"started.txt"));
    assert!(paths.contains(&"child.pid"));
    assert!(paths.contains(&"shell.pid"));
    let ws = ws_abs(&h, "p1", "a_timeout");
    assert_eq!(read_text(&ws.join("started.txt")), "before-timeout\n");
    let log = read_text(&log_abs(&h, "p1", "a_timeout"));
    assert!(log.contains("超时"));
    assert!(log.contains("执行超时被终止"));
    assert!(log.contains("----- stdout"));
    assert_eq!(task_view(&st, "t_timeout").status, TaskStatus::Failed);

    // Both the shell (process-group leader) and its background child are gone.
    let shell_pid = read_pid_file(&ws.join("shell.pid"));
    let child_pid = read_pid_file(&ws.join("child.pid"));
    assert_ne!(shell_pid, child_pid);
    assert!(
        wait_until_dead(child_pid, Duration::from_secs(5)).await,
        "background child {child_pid} should be killed with the process group"
    );
    assert!(
        wait_until_dead(shell_pid, Duration::from_secs(5)).await,
        "shell {shell_pid} should be dead"
    );
}

#[tokio::test]
async fn shell_cancel_kills_process_group_and_publishes_no_snapshot() {
    let h = harness();
    create_problem(&h, "p1", "取消任务", vec![], &[]).await;
    let command =
        "echo $$ > shell.pid; echo started > started.txt; while true; do sleep 0.05; done";
    start_task(
        &h,
        "p1",
        "t_cancel",
        "a_cancel",
        TaskKind::Shell,
        "可取消命令",
        json!({"command": command, "timeout_secs": 30}),
        vec![],
    )
    .await;

    let token = CancellationToken::new();
    let watcher_token = token.clone();
    let started_marker = ws_abs(&h, "p1", "a_cancel").join("started.txt");
    let watcher = tokio::spawn(async move {
        let appeared = wait_for_file(&started_marker, Duration::from_secs(10)).await;
        if appeared {
            watcher_token.cancel();
        }
        appeared
    });
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        h.executor
            .run_attempt("p1", "t_cancel", "a_cancel", token.clone()),
    )
    .await
    .expect("cancelled run must finish")
    .expect("cancelled run still finalizes with Ok");
    assert!(
        watcher.await.unwrap(),
        "shell command should have started before cancel"
    );

    assert_eq!(result.task_status, TaskStatus::Cancelled);
    assert!(result.snapshot_id.is_none());
    let st = load_state(&h, "p1").await;
    let rep = report(&st, "a_cancel");
    assert_eq!(rep.status, ReportStatus::Cancelled);
    let error = rep.error.as_deref().unwrap_or_default();
    assert!(error.contains("取消"), "error: {error}");
    assert!(rep.summary.contains("取消"));
    assert!(rep.snapshot_id.is_none());
    // Cancelled runs never publish a snapshot row or directory.
    assert!(st.snapshots.is_empty());
    let snapshots_dir = h.store.data_dir().join("problems/p1/snapshots");
    if snapshots_dir.exists() {
        assert_eq!(std::fs::read_dir(&snapshots_dir).unwrap().count(), 0);
    }
    assert_eq!(
        attempt_view(&st, "a_cancel").status,
        AttemptStatus::Cancelled
    );
    assert_eq!(task_view(&st, "t_cancel").status, TaskStatus::Cancelled);
    assert_eq!(st.problem.status, ProblemStatus::Running);

    let ws = ws_abs(&h, "p1", "a_cancel");
    assert_eq!(read_text(&ws.join("started.txt")), "started\n");
    let log = read_text(&log_abs(&h, "p1", "a_cancel"));
    assert!(log.contains("取消"));
    assert!(log.contains("命令已被终止") || log.contains("已终止"));
    assert!(!log.contains("命令执行超时"));

    let shell_pid = read_pid_file(&ws.join("shell.pid"));
    assert!(
        wait_until_dead(shell_pid, Duration::from_secs(5)).await,
        "cancelled shell {shell_pid} should be killed"
    );
}

#[tokio::test]
async fn cancel_before_start_finalizes_cancelled_without_workspace_or_snapshot() {
    let h = harness();
    create_problem(&h, "p1", "未启动取消", vec![], &[]).await;

    // Case 1: the attempt row is already marked cancel_requested.
    start_task(
        &h,
        "p1",
        "t_pre",
        "a_pre",
        TaskKind::Shell,
        "记录已取消",
        json!({"command": "echo ran > ran.txt"}),
        vec![],
    )
    .await;
    // Overwrite the pre-created attempt row with cancel_requested=1 (simulating a
    // stop request that raced between claim and execution).
    h.store
        .with_tx(|tx| {
            tx.execute(
                "UPDATE task_attempts SET cancel_requested=1, status='running', started_at=?1 WHERE id=?2",
                params![now_rfc3339(), "a_pre"],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let r_pre = run_attempt(&h, "p1", "t_pre", "a_pre").await;
    assert_eq!(r_pre.task_status, TaskStatus::Cancelled);
    assert!(r_pre.snapshot_id.is_none());

    // Case 2: the cancellation token is already fired when run_attempt starts.
    start_task(
        &h,
        "p1",
        "t_token",
        "a_token",
        TaskKind::Shell,
        "令牌已取消",
        json!({"command": "echo ran > ran2.txt"}),
        vec![],
    )
    .await;
    let token = CancellationToken::new();
    token.cancel();
    let r_token = h
        .executor
        .run_attempt("p1", "t_token", "a_token", token)
        .await
        .unwrap();
    assert_eq!(r_token.task_status, TaskStatus::Cancelled);
    assert!(r_token.snapshot_id.is_none());

    let st = load_state(&h, "p1").await;
    assert_eq!(st.snapshots.len(), 0);
    for (aid, marker) in [("a_pre", "ran.txt"), ("a_token", "ran2.txt")] {
        let rep = report(&st, aid);
        assert_eq!(rep.status, ReportStatus::Cancelled);
        assert!(rep.error.as_deref().unwrap_or_default().contains("取消"));
        assert!(rep.summary.contains("取消"));
        assert!(rep.snapshot_id.is_none());
        assert_eq!(attempt_view(&st, aid).status, AttemptStatus::Cancelled);
        let ws = ws_abs(&h, "p1", aid);
        assert!(
            !ws.exists(),
            "workspace must not be created for a cancelled-before-start run"
        );
        assert!(!ws.join(marker).exists());
        let log = read_text(&log_abs(&h, "p1", aid));
        assert!(log.contains("取消"));
        assert!(!log.contains("echo ran"));
    }
    assert_eq!(task_view(&st, "t_pre").status, TaskStatus::Cancelled);
    assert_eq!(task_view(&st, "t_token").status, TaskStatus::Cancelled);
}

#[tokio::test]
async fn shell_environment_is_clean_and_output_is_bounded() {
    let h = harness_with(|cfg| {
        // Keep the limit small enough to force truncation but large enough that
        // the clean env output is visible even with a long host PATH.
        cfg.output_limit_bytes = 4096;
    });
    // A unique variable in the parent process must never reach the child.
    let leak_name = "BATON_EXEC_TEST_LEAK_TOKEN";
    let leak_value = "super-secret-env-value";
    std::env::set_var(leak_name, leak_value);

    create_problem(&h, "p1", "环境与输出上限", vec![], &[]).await;
    let command = r#"env; pwd > cwd.txt; printf '%s\n' "$HOME" > home.txt; printf '%s\n' "$TMPDIR" > tmpdir.txt; printf '%s/%s\n' "$LANG" "$LC_ALL" > lang.txt; i=0; while [ $i -lt 5000 ]; do printf A; i=$((i+1)); done; echo"#;
    start_task(
        &h,
        "p1",
        "t_env",
        "a_env",
        TaskKind::Shell,
        "环境检查",
        json!({"command": command}),
        vec![],
    )
    .await;
    let result = run_attempt(&h, "p1", "t_env", "a_env").await;
    assert_eq!(result.task_status, TaskStatus::Completed);

    let st = load_state(&h, "p1").await;
    let rep = report(&st, "a_env");
    assert_eq!(rep.status, ReportStatus::Completed);
    let stdout_entry = rep
        .known
        .iter()
        .find(|k| k.starts_with("stdout: "))
        .expect("stdout summary");
    assert!(
        stdout_entry.contains("原始输出超过上限已截断"),
        "stdout must be marked truncated: {stdout_entry}"
    );
    // Known summaries are bounded (first 2000 chars + metadata).
    assert!(stdout_entry.chars().count() < 2300);
    assert!(stdout_entry.ends_with('）'));
    // Secret environment variable and its value never appear.
    assert!(!stdout_entry.contains(leak_name));
    assert!(!stdout_entry.contains(leak_value));
    let log = read_text(&log_abs(&h, "p1", "a_env"));
    assert!(log.contains("已截断"));
    assert!(log.contains("已按上限") || log.contains("超过上限"));
    assert!(
        !log.contains(leak_name),
        "parent env leaked into attempt log"
    );
    assert!(
        !log.contains(leak_value),
        "parent env leaked into attempt log"
    );
    // The safe environment is present in the captured `env` output.
    assert!(stdout_entry.contains("HOME="));
    assert!(stdout_entry.contains("TMPDIR="));
    assert!(stdout_entry.contains("LANG=C.UTF-8"));
    assert!(!stdout_entry.contains("API_KEY"));
    assert!(!stdout_entry.contains("SECRET"));

    // HOME, cwd and TMPDIR are workspace/attempt scoped and TMPDIR is outside
    // the workspace so it can never pollute a snapshot.
    let ws = ws_abs(&h, "p1", "a_env");
    let canonical_root = std::fs::canonicalize(h.store.data_dir()).unwrap();
    let canonical_ws = canonical_root.join(workspace_rel("p1", "a_env"));
    let cwd = read_text(&ws.join("cwd.txt")).trim().to_string();
    let home = read_text(&ws.join("home.txt")).trim().to_string();
    let tmpdir = read_text(&ws.join("tmpdir.txt")).trim().to_string();
    assert_eq!(cwd, canonical_ws.to_string_lossy());
    assert_eq!(home, canonical_ws.to_string_lossy());
    let attempt_tmp = canonical_root
        .join("problems/p1/attempts/a_env")
        .join("tmp");
    assert_eq!(tmpdir, attempt_tmp.to_string_lossy());
    assert!(
        !PathBuf::from(&tmpdir).starts_with(&canonical_ws),
        "TMPDIR must be outside the workspace"
    );
    assert_eq!(read_text(&ws.join("lang.txt")).trim(), "C.UTF-8/C.UTF-8");

    let manifest = validate_snapshot_row(&h, &st, rep.snapshot_id.as_ref().unwrap());
    let paths: Vec<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["cwd.txt", "home.txt", "lang.txt", "tmpdir.txt"],
        "attempt tmp files must not be snapshotted"
    );
    assert!(!ws.join("tmp").exists());
    std::env::remove_var(leak_name);
}

// ---------------------------------------------------------------------------
// inspect
// ---------------------------------------------------------------------------

#[tokio::test]
async fn inspect_reports_probe_unknown_fields_and_printable_strings() {
    let h = harness();
    let bytes1 = b"\x7fELF\x02\x01\x01\x00junk flag{inspect_candidate} trailing printable\x00";
    let sha1 = sha256_hex(bytes1);
    write_blob(&h.store, &sha1, bytes1);
    let probe1 = ProbeResult {
        material_version_id: "m_bin1".into(),
        filename: "bin1.bin".into(),
        size: bytes1.len() as u64,
        sha256: sha1.clone(),
        kind: MaterialKind::Binary,
        mime: "application/octet-stream".into(),
        extension: Some("bin".into()),
        unknown_fields: vec!["packer".into(), "compiler".into()],
        notes: vec!["压缩壳信息待确认".into()],
        ..Default::default()
    };
    let m_bin1 = material_with_probe(
        &h.store,
        "m_bin1",
        "bin1.bin",
        bytes1,
        MaterialKind::Binary,
        false,
        probe1,
    );
    let bytes2 = b"second binary flag{second_candidate}\x00";
    let m_bin2 = material_with(
        &h.store,
        "m_bin2",
        "bin2.bin",
        bytes2,
        MaterialKind::Binary,
        false,
    );
    create_problem(&h, "p1", "检查二进制", vec![], &[m_bin1, m_bin2]).await;

    // Default targets: all used materials (the requirement was copied).
    start_task(
        &h,
        "p1",
        "t_inspect",
        "a_inspect",
        TaskKind::Inspect,
        "检查附件",
        json!({}),
        vec![req("bin1.bin", None)],
    )
    .await;
    // Explicit material_ids: bin2 is not copied, so it is read from the blob.
    start_task(
        &h,
        "p1",
        "t_inspect2",
        "a_inspect2",
        TaskKind::Inspect,
        "按编号检查",
        json!({"material_ids": ["m_bin2"]}),
        vec![req("bin1.bin", None)],
    )
    .await;

    let (r1, r2) = tokio::join!(
        h.executor
            .run_attempt("p1", "t_inspect", "a_inspect", CancellationToken::new()),
        h.executor
            .run_attempt("p1", "t_inspect2", "a_inspect2", CancellationToken::new()),
    );
    assert!(r1.is_ok() && r2.is_ok());
    let st = load_state(&h, "p1").await;

    let rep = report(&st, "a_inspect");
    assert_eq!(rep.status, ReportStatus::Completed);
    let known = rep.known.join("\n");
    let unknown = rep.unknown.join("\n");
    assert!(known.contains("bin1.bin"));
    assert!(known.contains("material_id=m_bin1"));
    assert!(known.contains("kind=binary"));
    assert!(known.contains("sha256="));
    assert!(known.contains("size="));
    assert!(known.contains("flag{inspect_candidate}"));
    assert!(known.contains("trailing printable"));
    // Unknown probe fields are preserved as unknown, not guessed.
    assert!(unknown.contains("packer"));
    assert!(unknown.contains("compiler"));
    assert!(unknown.contains("未知字段"));
    assert!(known.contains("压缩壳信息待确认"));
    assert!(rep.summary.contains("共检查 1 份材料"));
    assert!(rep.summary.contains("bin1.bin"));
    assert!(rep.error.is_none());
    // No raw binary bytes / large blob contents in the report.
    assert!(!known.contains('\u{0}'));
    assert!(rep.known.iter().all(|k| k.chars().count() < 600));
    for entry in &rep.known {
        if let Some((_, value)) = entry.rsplit_once('=') {
            assert!(value.parse::<i64>().is_err(), "unsafe known entry: {entry}");
        }
    }
    // Strings also land in the log; blob is unchanged.
    let log = read_text(&log_abs(&h, "p1", "a_inspect"));
    assert!(log.contains("flag{inspect_candidate}"));
    assert!(log.contains("未知："));
    assert!(log.contains("packer"));
    assert_eq!(std::fs::read(h.store.blob_path(&sha1)).unwrap(), bytes1);
    let manifest = validate_snapshot_row(&h, &st, rep.snapshot_id.as_ref().unwrap());
    assert_eq!(
        manifest
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["bin1.bin"]
    );
    assert_eq!(
        attempt_view(&st, "a_inspect").material_versions,
        vec!["m_bin1".to_string()]
    );

    // Explicit material id: inspects the un-copied material from the blob,
    // while the snapshot still only holds the required workspace files.
    let rep2 = report(&st, "a_inspect2");
    assert_eq!(rep2.status, ReportStatus::Completed);
    let known2 = rep2.known.join("\n");
    assert!(known2.contains("flag{second_candidate}"));
    assert!(known2.contains("bin2.bin"));
    assert!(known2.contains("material_id=m_bin2"));
    assert!(!known2.contains("bin1.bin"));
    let manifest2 = validate_snapshot_row(&h, &st, rep2.snapshot_id.as_ref().unwrap());
    assert_eq!(
        manifest2
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["bin1.bin"]
    );
    assert_eq!(
        attempt_view(&st, "a_inspect2").material_versions,
        vec!["m_bin1".to_string()]
    );
    // bin2 was never copied into the attempt workspace.
    assert!(!ws_abs(&h, "p1", "a_inspect2").join("bin2.bin").exists());
}

// ---------------------------------------------------------------------------
// fingerprint / search / dialogue (unconfigured paths)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fingerprint_unconfigured_and_no_material_paths() {
    let h = harness_with(|cfg| {
        cfg.fingerprint.mode = FingerprintMode::Unconfigured;
    });
    let m = material_with(
        &h.store,
        "m_notes",
        "notes.txt",
        b"alpha\nbeta\n",
        MaterialKind::Text,
        false,
    );
    create_problem(&h, "p1", "指纹匹配", vec![], &[m]).await;
    create_problem(&h, "p2", "无材料指纹", vec![], &[]).await;

    start_task(
        &h,
        "p1",
        "t_fp",
        "a_fp",
        TaskKind::Fingerprint,
        "指纹任务",
        json!({}),
        vec![req("notes.txt", None)],
    )
    .await;
    start_task(
        &h,
        "p2",
        "t_fp_none",
        "a_fp_none",
        TaskKind::Fingerprint,
        "无材料指纹",
        json!({}),
        vec![],
    )
    .await;

    let (r1, r2) = tokio::join!(
        h.executor
            .run_attempt("p1", "t_fp", "a_fp", CancellationToken::new()),
        h.executor
            .run_attempt("p2", "t_fp_none", "a_fp_none", CancellationToken::new()),
    );
    assert!(r1.is_ok() && r2.is_ok());
    assert_eq!(r1.unwrap().task_status, TaskStatus::Failed);
    assert_eq!(r2.unwrap().task_status, TaskStatus::Failed);

    let st1 = load_state(&h, "p1").await;
    let rep = report(&st1, "a_fp");
    assert_eq!(rep.status, ReportStatus::Failed);
    let error = rep.error.as_deref().unwrap_or_default();
    assert!(error.contains("指纹服务未配置"), "error: {error}");
    assert!(error.contains("notes.txt"));
    assert!(rep.summary.contains("指纹匹配未完成"));
    assert!(rep.summary.contains("1 项失败"));
    assert!(rep.known.is_empty());
    // One fingerprint record per material, traceable to the attempt, written
    // before finalize.
    assert_eq!(st1.fingerprints.len(), 1);
    let fp = &st1.fingerprints[0];
    assert_eq!(fp.material_id.as_deref(), Some("m_notes"));
    assert_eq!(fp.kind, "task");
    assert_eq!(fp.task_id.as_deref(), Some("t_fp"));
    assert_eq!(fp.attempt_id.as_deref(), Some("a_fp"));
    assert!(matches!(
        fp.status,
        ModuleStatus::Unconfigured | ModuleStatus::Error | ModuleStatus::Timeout
    ));
    // Unconfigured fingerprint makes no HTTP call, so external_calls stays 0.
    assert_eq!(st1.usage.external_calls, 0);
    // Failed fingerprint runs still snapshot.
    validate_snapshot_row(&h, &st1, rep.snapshot_id.as_ref().unwrap());
    assert_eq!(
        attempt_view(&st1, "a_fp").material_versions,
        vec!["m_notes".to_string()]
    );
    let log = read_text(&log_abs(&h, "p1", "a_fp"));
    assert!(log.contains("指纹服务未配置") || log.contains("指纹匹配未完成"));
    assert!(log.contains("状态="));

    let st2 = load_state(&h, "p2").await;
    let rep2 = report(&st2, "a_fp_none");
    assert_eq!(rep2.status, ReportStatus::Failed);
    let error2 = rep2.error.as_deref().unwrap_or_default();
    assert!(error2.contains("没有可匹配的材料"), "error: {error2}");
    assert!(st2.fingerprints.is_empty());
    assert_eq!(st2.usage.external_calls, 0);
    assert!(rep2.known.is_empty());
    let manifest2 = validate_snapshot_row(&h, &st2, rep2.snapshot_id.as_ref().unwrap());
    assert!(manifest2.files.is_empty());
    let log2 = read_text(&log_abs(&h, "p2", "a_fp_none"));
    assert!(log2.contains("没有可匹配的材料"));
}

#[tokio::test]
async fn unconfigured_search_and_dialogue_fail_clearly_without_leaking_secrets() {
    let h = harness();
    let notes = b"alpha\nbeta\nalpha\n";
    let m = material_with(
        &h.store,
        "m_notes",
        "notes.txt",
        notes,
        MaterialKind::Text,
        false,
    );
    create_problem(
        &h,
        "p1",
        "请分析题目中的隐藏信息",
        vec!["PRIVATE_MARK"],
        &[m],
    )
    .await;

    // Blank query falls back to the problem target; the query itself contains
    // a candidate-shaped token and a private marker that must not reach logs.
    start_task(
        &h,
        "p1",
        "t_search",
        "a_search",
        TaskKind::Search,
        "公开搜索",
        json!({"query": "flag{search_secret} PRIVATE_MARK notes"}),
        vec![],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_dialogue",
        "a_dialogue",
        TaskKind::Dialogue,
        "对话建议",
        json!({"question": "请分析 flag{dialogue_secret} 与 PRIVATE_MARK 的线索"}),
        vec![req("notes.txt", None)],
    )
    .await;

    let (r_search, r_dialogue) = tokio::join!(
        h.executor
            .run_attempt("p1", "t_search", "a_search", CancellationToken::new()),
        h.executor
            .run_attempt("p1", "t_dialogue", "a_dialogue", CancellationToken::new()),
    );
    assert!(r_search.is_ok() && r_dialogue.is_ok());
    assert_eq!(r_search.unwrap().task_status, TaskStatus::Failed);
    assert_eq!(r_dialogue.unwrap().task_status, TaskStatus::Failed);
    let st = load_state(&h, "p1").await;

    // Search: unconfigured -> failed, no external call counted, no results.
    let search = report(&st, "a_search");
    assert_eq!(search.status, ReportStatus::Failed);
    let error = search.error.as_deref().unwrap_or_default();
    assert!(error.contains("搜索服务未配置"), "error: {error}");
    assert!(search.summary.contains("未配置"));
    assert!(search.known.is_empty());
    assert_eq!(st.usage.external_calls, 0);
    let search_ws = ws_abs(&h, "p1", "a_search");
    assert!(search_ws.is_dir());
    assert_eq!(std::fs::read_dir(&search_ws).unwrap().count(), 0);
    let search_manifest = validate_snapshot_row(&h, &st, search.snapshot_id.as_ref().unwrap());
    assert!(search_manifest.files.is_empty());
    assert!(search_manifest.material_versions.is_empty());
    assert!(attempt_view(&st, "a_search").material_versions.is_empty());
    let search_log = read_text(&log_abs(&h, "p1", "a_search"));
    assert!(search_log.contains("查询（脱敏）"));
    assert!(search_log.contains("[REDACTED_CANDIDATE]"));
    assert!(search_log.contains("[REDACTED_PRIVATE]"));
    assert!(!search_log.contains("search_secret"));
    assert!(!search_log.contains("PRIVATE_MARK"));
    assert!(!search_log.contains("flag{search_secret}"));

    // Dialogue: unconfigured -> failed, no fabricated suggestions, steps kept.
    let dialogue = report(&st, "a_dialogue");
    assert_eq!(dialogue.status, ReportStatus::Failed);
    let error = dialogue.error.as_deref().unwrap_or_default();
    assert!(error.contains("对话服务未配置"), "error: {error}");
    assert!(dialogue.summary.contains("未配置"));
    assert!(
        dialogue.known.is_empty(),
        "no suggestions may be fabricated"
    );
    assert!(
        dialogue.unknown.iter().any(|u| u.contains("未配置")),
        "failed steps should be preserved in unknown: {:?}",
        dialogue.unknown
    );
    assert_eq!(
        st.usage.external_calls, 0,
        "unconfigured search/dialogue make no external call"
    );
    let dialogue_ws = ws_abs(&h, "p1", "a_dialogue");
    assert_eq!(
        read_text(&dialogue_ws.join("notes.txt")),
        "alpha\nbeta\nalpha\n"
    );
    let dialogue_manifest = validate_snapshot_row(&h, &st, dialogue.snapshot_id.as_ref().unwrap());
    assert_eq!(
        dialogue_manifest
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["notes.txt"]
    );
    assert_eq!(
        attempt_view(&st, "a_dialogue").material_versions,
        vec!["m_notes".to_string()]
    );
    let dialogue_log = read_text(&log_abs(&h, "p1", "a_dialogue"));
    assert!(dialogue_log.contains("问题（脱敏）"));
    assert!(dialogue_log.contains("[REDACTED_CANDIDATE]"));
    assert!(dialogue_log.contains("[REDACTED_PRIVATE]"));
    assert!(!dialogue_log.contains("dialogue_secret"));
    assert!(!dialogue_log.contains("PRIVATE_MARK"));
    // The unshared attachment text must not be read into the log.
    assert!(!dialogue_log.contains("alpha\nbeta"));
    assert!(dialogue_log.contains("步骤"));
}

// ---------------------------------------------------------------------------
// Restored attempts and replay
// ---------------------------------------------------------------------------

#[tokio::test]
async fn restored_attempt_uses_existing_workspace_and_preserves_old_snapshot() {
    let h = harness();
    let original = b"base\n";
    let m = material_with(
        &h.store,
        "m_data",
        "data.txt",
        original,
        MaterialKind::Text,
        false,
    );
    let sha = m.sha256.clone();
    create_problem(&h, "p1", "恢复运行", vec![], &[m]).await;

    let command = "printf 'x' >> counter.txt; printf 'A' >> data.txt";
    start_task(
        &h,
        "p1",
        "t_shell",
        "a1",
        TaskKind::Shell,
        "追加写入",
        json!({"command": command, "timeout_secs": 10}),
        vec![],
    )
    .await;
    let r1 = run_attempt(&h, "p1", "t_shell", "a1").await;
    assert_eq!(r1.task_status, TaskStatus::Completed);
    let sid1 = r1.snapshot_id.clone().expect("first attempt snapshot");

    let st = load_state(&h, "p1").await;
    let rep1 = report(&st, "a1");
    assert_eq!(rep1.status, ReportStatus::Completed);
    let manifest1 = validate_snapshot_row(&h, &st, &sid1);
    assert_eq!(manifest1.material_versions, vec!["m_data".to_string()]);
    assert_eq!(
        manifest1
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["counter.txt", "data.txt"]
    );
    let ws_a1 = ws_abs(&h, "p1", "a1");
    assert_eq!(read_text(&ws_a1.join("counter.txt")), "x");
    assert_eq!(read_text(&ws_a1.join("data.txt")), "base\nA");
    assert_eq!(std::fs::read(h.store.blob_path(&sha)).unwrap(), original);

    // Main-program restore flow: restore the snapshot into the new attempt's
    // workspace before inserting/claiming the attempt.
    let view1 = h
        .store
        .get_snapshot("p1", &sid1)
        .await
        .unwrap()
        .expect("snapshot row");
    let ws_rel_a2 = workspace_rel("p1", "a2");
    let restored_manifest =
        snapshots::restore_into_workspace(h.store.data_dir(), &view1, &ws_rel_a2).unwrap();
    assert_eq!(
        restored_manifest.material_versions,
        vec!["m_data".to_string()]
    );

    // Restored attempt keeps the same task, gets a new attempt id, and carries
    // the material versions from the snapshot.
    add_attempt(
        &h.store,
        "p1",
        "t_shell",
        "a2",
        2,
        Some(&sid1),
        &["m_data".to_string()],
        false,
        false,
    )
    .await;
    let r2 = run_attempt(&h, "p1", "t_shell", "a2").await;
    assert_eq!(r2.task_status, TaskStatus::Completed);
    assert!(!r2.late);
    let sid2 = r2.snapshot_id.clone().expect("restored attempt snapshot");
    assert_ne!(sid1, sid2);

    // The restored workspace was used as-is and modified in place.
    let ws_a2 = ws_abs(&h, "p1", "a2");
    assert_eq!(read_text(&ws_a2.join("counter.txt")), "xx");
    assert_eq!(read_text(&ws_a2.join("data.txt")), "base\nAA");
    // The old attempt workspace and old snapshot were not overwritten.
    assert_eq!(read_text(&ws_a1.join("counter.txt")), "x");
    assert_eq!(read_text(&ws_a1.join("data.txt")), "base\nA");
    assert_eq!(std::fs::read(h.store.blob_path(&sha)).unwrap(), original);

    let st2 = load_state(&h, "p1").await;
    assert_eq!(st2.reports.len(), 2, "old report must be preserved");
    assert_eq!(st2.snapshots.len(), 2, "old snapshot must be preserved");
    validate_snapshot_row(&h, &st2, &sid1);
    let manifest2 = validate_snapshot_row(&h, &st2, &sid2);
    assert_eq!(manifest2.material_versions, vec!["m_data".to_string()]);
    assert_eq!(
        manifest2
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        vec!["counter.txt", "data.txt"]
    );
    // Restoring the first snapshot again still yields the old workspace state.
    let restore_again = "problems/p1/attempts/a1_copy/workspace";
    snapshots::restore_into_workspace(h.store.data_dir(), &view1, restore_again).unwrap();
    assert_eq!(
        read_text(&h.store.data_dir().join(restore_again).join("counter.txt")),
        "x"
    );
    // Task/attempt bookkeeping: current attempt is the new one.
    let task = task_view(&st2, "t_shell");
    assert_eq!(task.current_attempt_id.as_deref(), Some("a2"));
    assert_eq!(task.attempt_count, 2);
    assert_eq!(
        attempt_view(&st2, "a2").material_versions,
        vec!["m_data".to_string()]
    );
    assert_eq!(
        attempt_view(&st2, "a2")
            .restored_from_snapshot_id
            .as_deref(),
        Some(sid1.as_str())
    );
}

#[tokio::test]
async fn repeated_run_attempt_returns_existing_result_and_finalizes_once() {
    let h = harness();
    let m = material_with(
        &h.store,
        "m_notes",
        "notes.txt",
        b"alpha\nbeta\nalpha\n",
        MaterialKind::Text,
        false,
    );
    let sha = m.sha256.clone();
    create_problem(&h, "p1", "重复调用", vec![], &[m]).await;
    start_task(
        &h,
        "p1",
        "t_lines",
        "a_lines",
        TaskKind::TextAnalysis,
        "统计行数",
        json!({"mode": "lines"}),
        vec![req("notes.txt", Some(&sha))],
    )
    .await;

    let first = run_attempt(&h, "p1", "t_lines", "a_lines").await;
    let log_after_first = read_text(&log_abs(&h, "p1", "a_lines"));
    let second = run_attempt(&h, "p1", "t_lines", "a_lines").await;
    assert!(second.replayed, "second call must be a replay");
    assert_eq!(first.report_id, second.report_id);
    assert_eq!(first.snapshot_id, second.snapshot_id);

    let st = load_state(&h, "p1").await;
    assert_eq!(st.reports.len(), 1);
    assert_eq!(st.snapshots.len(), 1);
    assert_eq!(report(&st, "a_lines").status, ReportStatus::Completed);
    assert_eq!(
        attempt_view(&st, "a_lines").material_versions,
        vec!["m_notes".to_string()]
    );
    // The snapshot directory was not duplicated or rewritten, and the second
    // call did not truncate the attempt log.
    let sid = first.snapshot_id.clone().unwrap();
    let snapshot_dirs: Vec<_> = std::fs::read_dir(h.store.data_dir().join("problems/p1/snapshots"))
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(snapshot_dirs.len(), 1);
    validate_snapshot_row(&h, &st, &sid);
    assert_eq!(read_text(&log_abs(&h, "p1", "a_lines")), log_after_first);
    assert!(read_text(&log_abs(&h, "p1", "a_lines")).contains("line_count=3"));
}

// ---------------------------------------------------------------------------
// Internal failure handling / input validation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unsafe_workspace_path_finalizes_failed_without_touching_outside() {
    let h = harness();
    create_problem(&h, "p1", "非法路径", vec![], &[]).await;
    let canonical_root = std::fs::canonicalize(h.store.data_dir()).unwrap();
    let root_name = canonical_root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let escape_component = format!("{root_name}_escape");
    let escape_dir = canonical_root.parent().unwrap().join(&escape_component);
    let bad_escape_ws = format!("../{escape_component}/workspace");

    for (tid, aid, bad_ws, token) in [
        ("t_escape", "a_escape", bad_escape_ws, "escape"),
        (
            "t_blobs",
            "a_blobs",
            "blobs/evil/workspace".to_string(),
            "blobs",
        ),
    ] {
        insert_task(
            &h.store,
            "p1",
            tid,
            TaskKind::Shell,
            "非法工作区",
            json!({"command": "echo hi"}),
            vec![],
        )
        .await;
        add_attempt_with_paths(
            &h.store,
            "p1",
            tid,
            aid,
            1,
            &bad_ws,
            &log_rel("p1", aid),
            None,
            &[],
            false,
            false,
        )
        .await;
        let result = run_attempt(&h, "p1", tid, aid).await;
        assert_eq!(result.task_status, TaskStatus::Failed);
        assert!(result.snapshot_id.is_none());
        let st = load_state(&h, "p1").await;
        let rep = report(&st, aid);
        assert_eq!(rep.status, ReportStatus::Failed);
        let error = rep.error.as_deref().unwrap_or_default();
        assert!(error.contains("工作区路径无效"), "error: {error}");
        assert!(
            error.contains(token),
            "error should mention the bad path: {error}"
        );
        assert!(rep.snapshot_id.is_none());
        assert_eq!(attempt_view(&st, aid).status, AttemptStatus::Failed);
        assert_eq!(task_view(&st, tid).status, TaskStatus::Failed);
    }
    assert_eq!(load_state(&h, "p1").await.snapshots.len(), 0);
    assert!(
        !escape_dir.exists(),
        "path traversal target must not be created"
    );
    assert!(!h.store.data_dir().join("blobs/evil").exists());
    assert!(!h
        .store
        .data_dir()
        .join("problems/p1/attempts/a_escape")
        .exists());
    assert!(!ws_abs(&h, "p1", "a_escape").exists());
}

#[tokio::test]
async fn text_analysis_input_validation_errors_are_reported_with_snapshots() {
    let h = harness();
    let notes = b"alpha\nbeta\n";
    let m = material_with(
        &h.store,
        "m_notes",
        "notes.txt",
        notes,
        MaterialKind::Text,
        false,
    );
    create_problem(&h, "p1", "输入校验", vec![], &[m]).await;
    create_problem(&h, "p2", "空工作区", vec![], &[]).await;

    start_task(
        &h,
        "p1",
        "t_mode",
        "a_mode",
        TaskKind::TextAnalysis,
        "未知模式",
        json!({"mode": "bogus"}),
        vec![req("notes.txt", None)],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_missing_mode",
        "a_missing_mode",
        TaskKind::TextAnalysis,
        "缺少模式",
        json!({}),
        vec![req("notes.txt", None)],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_bad_id",
        "a_bad_id",
        TaskKind::TextAnalysis,
        "未知材料",
        json!({"mode": "lines", "material_id": "nope"}),
        vec![req("notes.txt", None)],
    )
    .await;
    start_task(
        &h,
        "p2",
        "t_no_files",
        "a_no_files",
        TaskKind::TextAnalysis,
        "无文件",
        json!({"mode": "lines"}),
        vec![],
    )
    .await;

    let (r1, r2, r3, r4) = tokio::join!(
        h.executor
            .run_attempt("p1", "t_mode", "a_mode", CancellationToken::new()),
        h.executor.run_attempt(
            "p1",
            "t_missing_mode",
            "a_missing_mode",
            CancellationToken::new()
        ),
        h.executor
            .run_attempt("p1", "t_bad_id", "a_bad_id", CancellationToken::new()),
        h.executor
            .run_attempt("p2", "t_no_files", "a_no_files", CancellationToken::new()),
    );
    assert!(r1.is_ok() && r2.is_ok() && r3.is_ok() && r4.is_ok());

    let st1 = load_state(&h, "p1").await;
    for (aid, needle) in [
        ("a_mode", "不支持的文本分析模式"),
        ("a_missing_mode", "缺少分析模式"),
        ("a_bad_id", "未找到指定材料"),
    ] {
        let rep = report(&st1, aid);
        assert_eq!(rep.status, ReportStatus::Failed, "{aid}");
        let error = rep.error.as_deref().unwrap_or_default();
        assert!(error.contains(needle), "{aid} error: {error}");
        assert!(rep.known.is_empty());
        // The workspace was still prepared and snapshotted.
        let manifest = validate_snapshot_row(&h, &st1, rep.snapshot_id.as_ref().unwrap());
        assert_eq!(
            manifest
                .files
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>(),
            vec!["notes.txt"],
            "{aid} snapshot should contain the copied material"
        );
        assert_eq!(
            attempt_view(&st1, aid).material_versions,
            vec!["m_notes".to_string()]
        );
    }

    let st2 = load_state(&h, "p2").await;
    let rep = report(&st2, "a_no_files");
    assert_eq!(rep.status, ReportStatus::Failed);
    assert!(rep
        .error
        .as_deref()
        .unwrap_or_default()
        .contains("工作区中没有可分析的文本文件"));
    let manifest = validate_snapshot_row(&h, &st2, rep.snapshot_id.as_ref().unwrap());
    assert!(manifest.files.is_empty());
    assert!(attempt_view(&st2, "a_no_files")
        .material_versions
        .is_empty());
}

#[tokio::test]
async fn fingerprint_local_mode_aggregates_real_module_ok_and_no_match() {
    // Default test config uses the local fingerprint backend with the embedded
    // repository knowledge base, so this exercises the real module end to end.
    let h = harness();
    let notes = b"base64 hex unicode bom text analysis notes\n";
    // A neutral material with no KB keywords in filename, kind, probe or text.
    let plain = b"zzz qqq\n";
    let m_notes = material_with(
        &h.store,
        "m_notes",
        "notes.txt",
        notes,
        MaterialKind::Text,
        false,
    );
    let m_plain = material_with(
        &h.store,
        "m_plain",
        "qwerty.dat",
        plain,
        MaterialKind::Other,
        false,
    );
    create_problem(&h, "p1", "本地指纹", vec![], &[m_notes, m_plain]).await;
    start_task(
        &h,
        "p1",
        "t_fp",
        "a_fp",
        TaskKind::Fingerprint,
        "本地指纹匹配",
        json!({}),
        vec![req("notes.txt", None), req("qwerty.dat", None)],
    )
    .await;

    let result = run_attempt(&h, "p1", "t_fp", "a_fp").await;
    assert_eq!(result.task_status, TaskStatus::Completed);
    let st = load_state(&h, "p1").await;
    let rep = report(&st, "a_fp");
    assert_eq!(rep.status, ReportStatus::Completed);
    assert!(rep.error.is_none(), "error: {:?}", rep.error);
    let known = rep.known.join("\n");
    assert!(known.contains("kb_id=misc-text-encoding"), "known: {known}");
    assert!(known.contains("title="));
    assert!(known.contains("score="));
    assert!(known.contains("source="));
    assert!(known.contains("material_version_id=m_notes"));
    assert!(known.contains("（记录 1）"));
    assert!(
        rep.summary.contains("共检查 2 份材料"),
        "summary: {}",
        rep.summary
    );
    assert!(rep.summary.contains("1 份命中"), "summary: {}", rep.summary);
    assert!(
        rep.summary.contains("1 份未命中"),
        "summary: {}",
        rep.summary
    );
    for entry in &rep.known {
        if let Some((_, value)) = entry.rsplit_once('=') {
            assert!(value.parse::<i64>().is_err(), "unsafe known entry: {entry}");
        }
    }

    // One fingerprint row per material, both traceable to this attempt.
    assert_eq!(st.fingerprints.len(), 2);
    let mut statuses: Vec<ModuleStatus> = st.fingerprints.iter().map(|f| f.status).collect();
    statuses.sort_by_key(|s| s.as_str());
    assert_eq!(statuses, vec![ModuleStatus::NoMatch, ModuleStatus::Ok]);
    for fp in &st.fingerprints {
        assert_eq!(fp.kind, "task");
        assert_eq!(fp.task_id.as_deref(), Some("t_fp"));
        assert_eq!(fp.attempt_id.as_deref(), Some("a_fp"));
        assert!(
            fp.material_id.as_deref() == Some("m_notes")
                || fp.material_id.as_deref() == Some("m_plain")
        );
        assert!(fp.backend.contains("local"));
    }
    // Local keyword matching performs no HTTP call.
    assert_eq!(st.usage.external_calls, 0);
    // Fingerprint candidates must not be auto-promoted to confirmed candidates.
    assert!(st.candidates.is_empty());

    let manifest = validate_snapshot_row(&h, &st, rep.snapshot_id.as_ref().unwrap());
    let mut expected_files = vec!["notes.txt", "qwerty.dat"];
    expected_files.sort();
    assert_eq!(
        manifest
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        expected_files
    );
    let mut expected_versions = vec!["m_notes".to_string(), "m_plain".to_string()];
    expected_versions.sort();
    assert_eq!(manifest.material_versions, expected_versions);
    assert_eq!(
        attempt_view(&st, "a_fp").material_versions,
        expected_versions
    );
    let log = read_text(&log_abs(&h, "p1", "a_fp"));
    assert!(log.contains("材料 notes.txt"));
    assert!(log.contains("状态=ok"));
    assert!(log.contains("状态=no_match"));
    assert!(log.contains("misc-text-encoding"));
}

#[cfg(unix)]
#[tokio::test]
async fn material_copy_preserves_executable_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let h = harness();
    let m = material_with(
        &h.store,
        "m_exec",
        "run.sh",
        b"#!/bin/sh\necho ok\n",
        MaterialKind::Text,
        false,
    );
    let sha = m.sha256.clone();
    let blob = h.store.blob_path(&sha);
    std::fs::set_permissions(&blob, std::fs::Permissions::from_mode(0o755)).unwrap();
    create_problem(&h, "p1", "可执行位", vec![], &[m]).await;
    start_task(
        &h,
        "p1",
        "t_lines",
        "a_lines",
        TaskKind::TextAnalysis,
        "统计行数",
        json!({"mode": "lines", "material_id": "m_exec"}),
        vec![req("run.sh", None)],
    )
    .await;
    let result = run_attempt(&h, "p1", "t_lines", "a_lines").await;
    assert_eq!(result.task_status, TaskStatus::Completed);
    let copy = ws_abs(&h, "p1", "a_lines").join("run.sh");
    let mode = std::fs::symlink_metadata(&copy)
        .unwrap()
        .permissions()
        .mode();
    assert_ne!(
        mode & 0o111,
        0,
        "workspace copy must be executable: {mode:o}"
    );
    assert_eq!(mode & 0o777, 0o755);
    assert_eq!(read_text(&copy), "#!/bin/sh\necho ok\n");
}

#[tokio::test]
async fn text_analysis_selected_old_version_does_not_read_newer_workspace_copy() {
    let h = harness();
    let v1 = material_with(
        &h.store,
        "m_v1",
        "notes.txt",
        b"alpha\nbeta\nalpha\n",
        MaterialKind::Text,
        false,
    );
    let v2 = material_with(
        &h.store,
        "m_v2",
        "notes.txt",
        b"x\ny\n",
        MaterialKind::Text,
        false,
    );
    create_problem(&h, "p1", "版本一致性", vec![], &[v1, v2]).await;
    // The task pins material_id m_v1 but has no requirements, so the workspace
    // receives the latest version (m_v2). text_analysis must still read m_v1.
    start_task(
        &h,
        "p1",
        "t_lines",
        "a_lines",
        TaskKind::TextAnalysis,
        "统计 v1 行数",
        json!({"mode": "lines", "material_id": "m_v1"}),
        vec![],
    )
    .await;
    let result = run_attempt(&h, "p1", "t_lines", "a_lines").await;
    assert_eq!(result.task_status, TaskStatus::Completed);
    let st = load_state(&h, "p1").await;
    let rep = report(&st, "a_lines");
    assert_eq!(rep.status, ReportStatus::Completed);
    assert_eq!(
        rep.known,
        vec!["line_count=3"],
        "must read the selected v1 blob, not the v2 workspace copy"
    );
    assert!(rep.summary.contains("共 3 行"));
    // The workspace still holds the copied latest version (v2).
    assert_eq!(
        read_text(&ws_abs(&h, "p1", "a_lines").join("notes.txt")),
        "x\ny\n"
    );
}

#[tokio::test]
async fn fingerprint_selected_old_version_reads_matching_blob_not_newer_workspace_copy() {
    let kb_dir = TempDir::new().unwrap();
    let kb_path = kb_dir.path().join("kb.jsonl");
    std::fs::write(
        &kb_path,
        format!(
            "{}\n",
            json!({
                "id": "kb-alpha",
                "title": "Alpha 条目",
                "summary": "s",
                "source": "https://example.invalid/alpha",
                "keywords": ["alpha"],
                "excerpt": "e"
            })
        ),
    )
    .unwrap();
    let kb_for_cfg = kb_path.clone();
    let h = harness_with(move |cfg| {
        cfg.fingerprint.kb_path = kb_for_cfg;
    });
    let v1 = material_with(
        &h.store,
        "m_v1",
        "notes.txt",
        b"alpha alpha alpha\n",
        MaterialKind::Text,
        false,
    );
    let v2 = material_with(
        &h.store,
        "m_v2",
        "notes.txt",
        b"zzz qqq\n",
        MaterialKind::Text,
        false,
    );
    create_problem(&h, "p1", "指纹版本一致性", vec![], &[v1, v2]).await;
    start_task(
        &h,
        "p1",
        "t_fp",
        "a_fp",
        TaskKind::Fingerprint,
        "匹配 v1 指纹",
        json!({"material_id": "m_v1"}),
        vec![],
    )
    .await;
    let result = run_attempt(&h, "p1", "t_fp", "a_fp").await;
    assert_eq!(result.task_status, TaskStatus::Completed);
    let st = load_state(&h, "p1").await;
    let rep = report(&st, "a_fp");
    assert_eq!(rep.status, ReportStatus::Completed);
    assert!(
        rep.known
            .iter()
            .any(|entry| entry.contains("kb_id=kb-alpha")),
        "selected v1 content must match the KB: {:?}",
        rep.known
    );
    assert_eq!(st.fingerprints.len(), 1);
    let fp = &st.fingerprints[0];
    assert_eq!(fp.material_id.as_deref(), Some("m_v1"));
    assert_eq!(fp.status, ModuleStatus::Ok);
    assert!(fp
        .candidates
        .iter()
        .all(|c| c.material_version_id.as_deref() == Some("m_v1")));
    // Workspace contains the copied latest version (v2), untouched.
    assert_eq!(
        read_text(&ws_abs(&h, "p1", "a_fp").join("notes.txt")),
        "zzz qqq\n"
    );
}

// ---------------------------------------------------------------------------
// CLI / MCP tools (TaskKind::Custom)
// ---------------------------------------------------------------------------

fn cli_tool(
    title: &str,
    path: &str,
    args_template: &str,
    timeout_secs: u64,
    enabled: bool,
) -> CliToolConfig {
    CliToolConfig {
        title: title.to_string(),
        description: format!("{title} 描述"),
        scope: ToolScope::Local,
        path: path.to_string(),
        args_template: args_template.to_string(),
        prompt_usage: None,
        timeout_secs,
        requires_materials: true,
        use_sudo: false,
        ssh_host: None,
        enabled,
        tags: Vec::new(),
    }
}

fn tool_layer(
    entries: Vec<(&str, CliToolConfig)>,
    disabled_builtins: Vec<&str>,
) -> ToolLayerConfig {
    let mut layer = ToolLayerConfig {
        settings: ToolSettings {
            disabled_builtins: disabled_builtins.into_iter().map(str::to_string).collect(),
            disabled_mcp_tools: Vec::new(),
        },
        ..ToolLayerConfig::default()
    };
    for (name, cfg) in entries {
        layer.cli_tools.insert(name.to_string(), cfg);
    }
    layer
}

#[tokio::test]
async fn custom_shell_template_executes_escaped_args_and_snapshots_workspace() {
    let layer = tool_layer(
        vec![(
            "showfile",
            cli_tool(
                "显示文件",
                "/bin/sh",
                "-c 'printf \"%s\" \"$1\" > label.txt; printf \"custom-err\\n\" >&2; cat \"$2\"' _ {label} {filename}",
                20,
                true,
            ),
        )],
        Vec::new(),
    );
    let h = harness_with_tools(|_| {}, layer, SshHostsConfig::default());
    let original = b"alpha\nbeta\n";
    let m = material_with(
        &h.store,
        "m_notes",
        "notes.txt",
        original,
        MaterialKind::Text,
        false,
    );
    let sha = m.sha256.clone();
    create_problem(&h, "p1", "自定义工具", vec![], &[m]).await;
    let label = "a b'c;$(echo injected)";
    start_task(
        &h,
        "p1",
        "t_show",
        "a_show",
        TaskKind::Custom,
        "运行自定义工具",
        json!({"_tool": "showfile", "label": label, "filename": "notes.txt"}),
        vec![req("notes.txt", None)],
    )
    .await;

    let result = run_attempt(&h, "p1", "t_show", "a_show").await;
    assert_eq!(result.task_status, TaskStatus::Completed);
    let st = load_state(&h, "p1").await;
    let rep = report(&st, "a_show");
    assert_eq!(rep.status, ReportStatus::Completed);
    assert!(rep.error.is_none());
    assert!(rep.summary.contains("命令执行成功"));
    let stdout_entry = rep
        .known
        .iter()
        .find(|k| k.starts_with("stdout: "))
        .expect("stdout summary");
    assert!(stdout_entry.contains("alpha"));
    let stderr_entry = rep
        .known
        .iter()
        .find(|k| k.starts_with("stderr: "))
        .expect("stderr summary");
    assert!(stderr_entry.contains("custom-err"));

    // Placeholder values are shell single-quote escaped: no command injection.
    let ws = ws_abs(&h, "p1", "a_show");
    assert_eq!(read_text(&ws.join("label.txt")), label);
    assert!(!ws.join("injected").exists());
    assert!(!ws.join("echo").exists());
    assert_eq!(std::fs::read(h.store.blob_path(&sha)).unwrap(), original);

    let sid = rep
        .snapshot_id
        .as_ref()
        .expect("custom tool snapshot generated");
    let manifest = validate_snapshot_row(&h, &st, sid);
    let paths: Vec<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    assert!(paths.contains(&"label.txt"));
    assert!(paths.contains(&"notes.txt"));

    let log = read_text(&log_abs(&h, "p1", "a_show"));
    assert!(log.contains("showfile"), "log must record tool name: {log}");
    assert!(log.contains("custom_tool"), "log prefix: {log}");
    assert!(
        log.contains("\\'"),
        "rendered command escaping in log: {log}"
    );
    assert!(log.contains("----- stdout"));
    assert!(log.contains("----- stderr"));
    let task = task_view(&st, "t_show");
    assert_eq!(task.kind, TaskKind::Custom);
    assert_eq!(task.input["_tool"], "showfile");
}

#[tokio::test]
async fn custom_tool_nonzero_exit_and_output_limit_match_shell_outcomes() {
    let layer = tool_layer(
        vec![
            (
                "failer",
                cli_tool(
                    "失败命令",
                    "/bin/sh",
                    "-c 'printf \"partial-out\\n\"; printf \"bad-news\\n\" >&2; exit 7'",
                    20,
                    true,
                ),
            ),
            (
                "echoer",
                cli_tool(
                    "大量输出",
                    "/bin/sh",
                    "-c 'i=0; while [ $i -lt 200 ]; do printf x; i=$((i+1)); done'",
                    20,
                    true,
                ),
            ),
        ],
        Vec::new(),
    );
    let h = harness_with_tools(
        |cfg| {
            cfg.output_limit_bytes = 64;
        },
        layer,
        SshHostsConfig::default(),
    );
    create_problem(&h, "p1", "失败与截断", vec![], &[]).await;
    start_task(
        &h,
        "p1",
        "t_fail",
        "a_fail",
        TaskKind::Custom,
        "失败自定义工具",
        json!({"_tool": "failer"}),
        vec![],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_echo",
        "a_echo",
        TaskKind::Custom,
        "大量输出自定义工具",
        json!({"_tool": "echoer"}),
        vec![],
    )
    .await;

    let (r_fail, r_echo) = tokio::join!(
        h.executor
            .run_attempt("p1", "t_fail", "a_fail", CancellationToken::new()),
        h.executor
            .run_attempt("p1", "t_echo", "a_echo", CancellationToken::new()),
    );
    assert_eq!(r_fail.unwrap().task_status, TaskStatus::Failed);
    assert_eq!(r_echo.unwrap().task_status, TaskStatus::Completed);

    let st = load_state(&h, "p1").await;
    let fail = report(&st, "a_fail");
    assert_eq!(fail.status, ReportStatus::Failed);
    assert_eq!(fail.error.as_deref(), Some("命令退出码非 0：7"));
    assert!(fail.summary.contains("退出码 7"));
    assert!(fail
        .known
        .iter()
        .any(|entry| entry.starts_with("stdout: ") && entry.contains("partial-out")));
    assert!(fail
        .known
        .iter()
        .any(|entry| entry.starts_with("stderr: ") && entry.contains("bad-news")));
    assert!(
        fail.snapshot_id.is_some(),
        "failed custom tool keeps snapshot"
    );
    let fail_log = read_text(&log_abs(&h, "p1", "a_fail"));
    assert!(fail_log.contains("failer"));
    assert!(fail_log.contains("退出码 7"));

    let echo = report(&st, "a_echo");
    assert_eq!(echo.status, ReportStatus::Completed);
    let stdout_entry = echo
        .known
        .iter()
        .find(|entry| entry.starts_with("stdout: "))
        .expect("stdout entry");
    assert!(
        stdout_entry.contains("原始输出超过上限已截断"),
        "{stdout_entry}"
    );
    assert!(stdout_entry.contains("共 200 字节"), "{stdout_entry}");
    let echo_log = read_text(&log_abs(&h, "p1", "a_echo"));
    assert!(echo_log.contains("echoer"));
    assert!(
        echo_log.contains("超过上限已截断"),
        "log records truncated output: {echo_log}"
    );
}

#[tokio::test]
async fn custom_tool_timeout_uses_tool_config_and_kills_process_group() {
    let layer = tool_layer(
        vec![(
            "sleeper",
            cli_tool(
                "慢命令",
                "/bin/sh",
                "-c 'echo $$ > shell.pid; echo before-timeout > started.txt; sleep 30 & echo $! > child.pid; wait'",
                1,
                true,
            ),
        )],
        Vec::new(),
    );
    let h = harness_with_tools(|_| {}, layer, SshHostsConfig::default());
    create_problem(&h, "p1", "自定义超时", vec![], &[]).await;
    start_task(
        &h,
        "p1",
        "t_timeout",
        "a_timeout",
        TaskKind::Custom,
        "超时自定义工具",
        json!({"_tool": "sleeper"}),
        vec![],
    )
    .await;
    let started = std::time::Instant::now();
    let result = run_attempt(&h, "p1", "t_timeout", "a_timeout").await;
    let elapsed = started.elapsed();
    assert_eq!(result.task_status, TaskStatus::Failed);
    assert!(
        elapsed < Duration::from_secs(10),
        "timeout took {elapsed:?}"
    );

    let st = load_state(&h, "p1").await;
    let rep = report(&st, "a_timeout");
    assert_eq!(rep.status, ReportStatus::Failed);
    assert_eq!(rep.error.as_deref(), Some("命令执行超时（1 秒）"));
    assert!(rep.summary.contains("1 秒"));
    let sid = rep.snapshot_id.as_ref().expect("timeout snapshot");
    let manifest = validate_snapshot_row(&h, &st, sid);
    assert!(manifest.files.iter().any(|f| f.path == "started.txt"));
    let ws = ws_abs(&h, "p1", "a_timeout");
    let shell_pid = read_pid_file(&ws.join("shell.pid"));
    let child_pid = read_pid_file(&ws.join("child.pid"));
    assert!(
        wait_until_dead(child_pid, Duration::from_secs(5)).await,
        "background child {child_pid} should be killed with the process group"
    );
    assert!(
        wait_until_dead(shell_pid, Duration::from_secs(5)).await,
        "shell {shell_pid} should be dead"
    );
    let log = read_text(&log_abs(&h, "p1", "a_timeout"));
    assert!(log.contains("sleeper"));
    assert!(log.contains("执行超时被终止"));
}

#[tokio::test]
async fn custom_tool_cancel_kills_process_group_and_publishes_no_snapshot() {
    let layer = tool_layer(
        vec![(
            "looper",
            cli_tool(
                "循环命令",
                "/bin/sh",
                "-c 'echo $$ > shell.pid; echo started > started.txt; while true; do sleep 0.05; done'",
                30,
                true,
            ),
        )],
        Vec::new(),
    );
    let h = harness_with_tools(|_| {}, layer, SshHostsConfig::default());
    create_problem(&h, "p1", "自定义取消", vec![], &[]).await;
    start_task(
        &h,
        "p1",
        "t_cancel",
        "a_cancel",
        TaskKind::Custom,
        "可取消自定义工具",
        json!({"_tool": "looper"}),
        vec![],
    )
    .await;
    let token = CancellationToken::new();
    let watcher_token = token.clone();
    let started_marker = ws_abs(&h, "p1", "a_cancel").join("started.txt");
    let watcher = tokio::spawn(async move {
        let appeared = wait_for_file(&started_marker, Duration::from_secs(10)).await;
        if appeared {
            watcher_token.cancel();
        }
        appeared
    });
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        h.executor
            .run_attempt("p1", "t_cancel", "a_cancel", token.clone()),
    )
    .await
    .expect("cancelled run must finish")
    .expect("cancelled run finalizes Ok");
    assert!(watcher.await.unwrap(), "custom command should have started");
    assert_eq!(result.task_status, TaskStatus::Cancelled);
    assert!(result.snapshot_id.is_none());

    let st = load_state(&h, "p1").await;
    let rep = report(&st, "a_cancel");
    assert_eq!(rep.status, ReportStatus::Cancelled);
    assert!(rep.snapshot_id.is_none());
    assert!(st.snapshots.is_empty());
    let ws = ws_abs(&h, "p1", "a_cancel");
    let shell_pid = read_pid_file(&ws.join("shell.pid"));
    assert!(
        wait_until_dead(shell_pid, Duration::from_secs(5)).await,
        "cancelled custom shell {shell_pid} should be dead"
    );
    let log = read_text(&log_abs(&h, "p1", "a_cancel"));
    assert!(log.contains("looper"));
    assert!(log.contains("取消"));
    assert!(log.contains("已终止"));
}

#[tokio::test]
async fn custom_tool_preflight_rejects_missing_disabled_unknown_and_bad_inputs() {
    let layer = tool_layer(
        vec![
            (
                "showfile",
                cli_tool("显示文件", "/bin/cat", "{filename}", 20, true),
            ),
            (
                "disabledtool",
                cli_tool("被禁用", "/bin/sh", "-c 'printf ran > ran.txt'", 20, false),
            ),
        ],
        vec!["shell"],
    );
    let h = harness_with_tools(|_| {}, layer, SshHostsConfig::default());
    let m = material_with(
        &h.store,
        "m_notes",
        "notes.txt",
        b"alpha\n",
        MaterialKind::Text,
        false,
    );
    create_problem(&h, "p1", "预检查", vec![], &[m]).await;

    start_task(
        &h,
        "p1",
        "t_missing_tool",
        "a_missing_tool",
        TaskKind::Custom,
        "缺少 _tool",
        json!({"filename": "notes.txt"}),
        vec![],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_unknown",
        "a_unknown",
        TaskKind::Custom,
        "未知工具",
        json!({"_tool": "not-registered", "filename": "notes.txt"}),
        vec![],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_disabled",
        "a_disabled",
        TaskKind::Custom,
        "禁用工具",
        json!({"_tool": "disabledtool"}),
        vec![],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_missing_arg",
        "a_missing_arg",
        TaskKind::Custom,
        "缺少参数",
        json!({"_tool": "showfile"}),
        vec![],
    )
    .await;
    start_task(
        &h,
        "p1",
        "t_disabled_builtin",
        "a_disabled_builtin",
        TaskKind::Shell,
        "禁用内置工具",
        json!({"command": "printf ran > ran.txt"}),
        vec![],
    )
    .await;

    let ids = [
        ("t_missing_tool", "a_missing_tool"),
        ("t_unknown", "a_unknown"),
        ("t_disabled", "a_disabled"),
        ("t_missing_arg", "a_missing_arg"),
        ("t_disabled_builtin", "a_disabled_builtin"),
    ];
    for (tid, aid) in ids {
        let result = h
            .executor
            .run_attempt("p1", tid, aid, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result.task_status, TaskStatus::Failed, "attempt {aid}");
    }

    let st = load_state(&h, "p1").await;
    let error_of = |aid: &str| {
        report(&st, aid)
            .error
            .clone()
            .unwrap_or_else(|| panic!("missing error for {aid}"))
    };
    assert!(error_of("a_missing_tool").contains("缺少工具名称"));
    assert!(error_of("a_unknown").contains("未知任务种类"));
    assert!(error_of("a_disabled").contains("工具已禁用"));
    assert!(error_of("a_missing_arg").contains("缺少必填字段"));
    assert!(error_of("a_disabled_builtin").contains("工具已禁用"));
    assert!(!error_of("a_unknown").contains("not-registered"));
    for aid in [
        "a_missing_tool",
        "a_unknown",
        "a_disabled",
        "a_missing_arg",
        "a_disabled_builtin",
    ] {
        let ws = ws_abs(&h, "p1", aid);
        assert!(
            !ws.join("ran.txt").exists(),
            "rejected attempt {aid} must not execute commands"
        );
    }
    // Disabled tools were visible as disabled in the API view metadata.
    let views = h.tools.status_views(&h.config);
    let disabled = views
        .iter()
        .find(|v| v.name == "disabledtool")
        .expect("custom tool view");
    assert!(!disabled.enabled);
    assert!(!disabled.available);
    assert_eq!(disabled.reason.as_deref(), Some("工具已禁用"));
    let shell_view = views.iter().find(|v| v.name == "shell").unwrap();
    assert!(!shell_view.enabled);
    assert!(!shell_view.available);

    // Hot reconfiguration disables an already-registered CLI tool.
    let mut next_layer = h.tools.layer();
    next_layer.cli_tools.get_mut("showfile").unwrap().enabled = false;
    h.tools.save_layer(next_layer).unwrap();
    start_task(
        &h,
        "p1",
        "t_hot_disabled",
        "a_hot_disabled",
        TaskKind::Custom,
        "热重载后禁用",
        json!({"_tool": "showfile", "filename": "notes.txt"}),
        vec![],
    )
    .await;
    let result = h
        .executor
        .run_attempt(
            "p1",
            "t_hot_disabled",
            "a_hot_disabled",
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.task_status, TaskStatus::Failed);
    let st = load_state(&h, "p1").await;
    assert!(report(&st, "a_hot_disabled")
        .error
        .as_deref()
        .unwrap_or_default()
        .contains("工具已禁用"));
}
