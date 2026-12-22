//! SQLite persistence for Baton V1.
//!
//! A single serialized connection keeps state transitions consistent: every
//! write runs in one transaction, appends its events in the same transaction,
//! and wakes SSE/coordinator/observer subscribers only after the commit.

use crate::error::{AppError, AppResult};
use crate::types::*;
use crate::util::{canonical_json, new_id, now_rfc3339, parse_rfc3339, sha256_hex};
use chrono::Utc;
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS problems (
  id TEXT PRIMARY KEY,
  request_id TEXT UNIQUE,
  request_hash TEXT,
  title TEXT NOT NULL,
  target TEXT NOT NULL,
  target_revision INTEGER NOT NULL DEFAULT 1,
  status TEXT NOT NULL,
  control_version INTEGER NOT NULL DEFAULT 1,
  control_epoch INTEGER NOT NULL DEFAULT 0,
  waiting_json TEXT,
  outcome TEXT,
  completion_json TEXT,
  private_markers_json TEXT NOT NULL DEFAULT '[]',
  budget_json TEXT NOT NULL DEFAULT '{}',
  usage_json TEXT NOT NULL DEFAULT '{}',
  cost_spent_usd REAL NOT NULL DEFAULT 0,
  workflow_calls INTEGER NOT NULL DEFAULT 0,
  external_calls INTEGER NOT NULL DEFAULT 0,
  state_json TEXT NOT NULL DEFAULT '{"facts":[],"assumptions":[],"excluded":[]}',
  input_revision INTEGER NOT NULL DEFAULT 1,
  decided_revision INTEGER NOT NULL DEFAULT 0,
  retry_granted INTEGER NOT NULL DEFAULT 0,
  model_retry_count INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  last_event_seq INTEGER NOT NULL DEFAULT 0,
  min_event_seq INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS materials (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  upload_request_id TEXT,
  version_no INTEGER NOT NULL,
  filename TEXT NOT NULL,
  sha256 TEXT NOT NULL,
  size INTEGER NOT NULL,
  kind TEXT NOT NULL,
  mime TEXT NOT NULL,
  encoding TEXT,
  share_allowed INTEGER NOT NULL DEFAULT 0,
  probe_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  UNIQUE(problem_id, filename, sha256),
  UNIQUE(problem_id, filename, version_no)
);
CREATE INDEX IF NOT EXISTS idx_materials_problem ON materials(problem_id);

CREATE TABLE IF NOT EXISTS material_uploads (
  request_id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL,
  payload_hash TEXT NOT NULL,
  created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS fingerprints (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  material_id TEXT,
  kind TEXT NOT NULL,
  task_id TEXT,
  attempt_id TEXT,
  status TEXT NOT NULL,
  backend TEXT NOT NULL,
  candidates_json TEXT NOT NULL DEFAULT '[]',
  error TEXT,
  query_json TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_fingerprints_problem ON fingerprints(problem_id);

CREATE TABLE IF NOT EXISTS tasks (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  dedupe_key TEXT NOT NULL,
  kind TEXT NOT NULL,
  title TEXT NOT NULL,
  input_json TEXT NOT NULL DEFAULT '{}',
  requirements_json TEXT NOT NULL DEFAULT '[]',
  status TEXT NOT NULL,
  current_attempt_id TEXT,
  attempt_count INTEGER NOT NULL DEFAULT 0,
  created_run_id TEXT,
  created_round INTEGER NOT NULL DEFAULT 0,
  suppressed_count INTEGER NOT NULL DEFAULT 0,
  last_suppressed_at TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  UNIQUE(problem_id, dedupe_key)
);
CREATE INDEX IF NOT EXISTS idx_tasks_problem ON tasks(problem_id);

CREATE TABLE IF NOT EXISTS task_attempts (
  id TEXT PRIMARY KEY,
  task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  problem_id TEXT NOT NULL,
  attempt_no INTEGER NOT NULL,
  status TEXT NOT NULL,
  workspace_path TEXT NOT NULL,
  log_path TEXT NOT NULL,
  snapshot_id TEXT,
  report_id TEXT,
  restored_from_snapshot_id TEXT,
  material_versions_json TEXT NOT NULL DEFAULT '[]',
  cancel_requested INTEGER NOT NULL DEFAULT 0,
  error TEXT,
  created_at TEXT NOT NULL,
  started_at TEXT,
  finished_at TEXT,
  UNIQUE(task_id, attempt_no)
);
CREATE INDEX IF NOT EXISTS idx_attempts_problem ON task_attempts(problem_id);
CREATE INDEX IF NOT EXISTS idx_attempts_task ON task_attempts(task_id);

CREATE TABLE IF NOT EXISTS reports (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  task_id TEXT NOT NULL,
  attempt_id TEXT NOT NULL UNIQUE,
  status TEXT NOT NULL,
  summary TEXT NOT NULL DEFAULT '',
  known_json TEXT NOT NULL DEFAULT '[]',
  unknown_json TEXT NOT NULL DEFAULT '[]',
  blockers_json TEXT NOT NULL DEFAULT '[]',
  candidates_json TEXT NOT NULL DEFAULT '[]',
  error TEXT,
  snapshot_id TEXT,
  late INTEGER NOT NULL DEFAULT 0,
  processed_round INTEGER,
  processed_run_id TEXT,
  observer_processed INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_reports_problem ON reports(problem_id);
CREATE INDEX IF NOT EXISTS idx_reports_pending ON reports(problem_id, processed_round, late);
CREATE INDEX IF NOT EXISTS idx_reports_observer ON reports(observer_processed);

CREATE TABLE IF NOT EXISTS report_digests (
  report_id TEXT PRIMARY KEY REFERENCES reports(id) ON DELETE CASCADE,
  problem_id TEXT NOT NULL,
  task_id TEXT NOT NULL,
  digest_json TEXT NOT NULL,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_report_digests_problem ON report_digests(problem_id);

CREATE TABLE IF NOT EXISTS messages (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  request_id TEXT UNIQUE,
  request_hash TEXT,
  role TEXT NOT NULL DEFAULT 'user',
  kind TEXT NOT NULL,
  content TEXT NOT NULL,
  force_redo INTEGER NOT NULL DEFAULT 0,
  grant_retry INTEGER NOT NULL DEFAULT 0,
  processed_round INTEGER,
  reused_conclusion_id TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_messages_problem ON messages(problem_id);

CREATE TABLE IF NOT EXISTS conclusions (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  run_id TEXT,
  round_no INTEGER,
  content TEXT NOT NULL,
  facts_json TEXT NOT NULL DEFAULT '[]',
  evidence_json TEXT NOT NULL DEFAULT '[]',
  reused_from TEXT,
  request_text TEXT,
  context_digest TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_conclusions_problem ON conclusions(problem_id);

CREATE TABLE IF NOT EXISTS knowledge_items (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  kind TEXT NOT NULL,
  text TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'active',
  confidence TEXT NOT NULL DEFAULT 'medium',
  verify_by TEXT,
  created_round INTEGER,
  updated_round INTEGER,
  supersedes TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  head_revision INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX IF NOT EXISTS idx_knowledge_problem ON knowledge_items(problem_id, status, kind);
CREATE UNIQUE INDEX IF NOT EXISTS idx_knowledge_items_problem_id ON knowledge_items(problem_id, id);

CREATE TABLE IF NOT EXISTS knowledge_revisions (
  problem_id TEXT NOT NULL,
  knowledge_id TEXT NOT NULL,
  revision INTEGER NOT NULL,
  kind TEXT NOT NULL,
  nature TEXT NOT NULL DEFAULT 'claim' CHECK(nature IN ('observation','claim','assumption','conclusion','exclusion')),
  verification TEXT NOT NULL DEFAULT 'unverified' CHECK(verification IN ('unverified','verified','disputed','refuted')),
  lifecycle TEXT NOT NULL DEFAULT 'active' CHECK(lifecycle IN ('active','superseded','retracted')),
  text TEXT NOT NULL,
  confidence TEXT NOT NULL DEFAULT 'medium',
  verify_by TEXT,
  project_revision INTEGER NOT NULL DEFAULT 1,
  material_scope_json TEXT NOT NULL DEFAULT '{"kind":"unknown"}',
  previous_revision INTEGER,
  supersedes_knowledge_id TEXT,
  supersedes_revision INTEGER,
  superseded_by_knowledge_id TEXT,
  superseded_by_revision INTEGER,
  reason TEXT,
  actor_type TEXT NOT NULL DEFAULT 'model',
  actor_id TEXT NOT NULL DEFAULT 'workflow',
  round INTEGER,
  run_id TEXT,
  created_at TEXT NOT NULL,
  PRIMARY KEY (problem_id, knowledge_id, revision),
  FOREIGN KEY(problem_id, knowledge_id) REFERENCES knowledge_items(problem_id, id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_knowledge_revisions_item ON knowledge_revisions(problem_id, knowledge_id, revision);

CREATE TABLE IF NOT EXISTS knowledge_evidence (
  problem_id TEXT NOT NULL,
  knowledge_id TEXT NOT NULL,
  knowledge_revision INTEGER NOT NULL,
  evidence_kind TEXT NOT NULL,
  evidence_id TEXT NOT NULL,
  source_revision TEXT NOT NULL DEFAULT 'unknown',
  relation TEXT NOT NULL DEFAULT 'provenance' CHECK(relation IN ('supports','contradicts','context','provenance')),
  material_version_id TEXT,
  created_at TEXT NOT NULL,
  PRIMARY KEY (problem_id, knowledge_id, knowledge_revision, evidence_kind, evidence_id, source_revision, relation),
  FOREIGN KEY(problem_id, knowledge_id, knowledge_revision) REFERENCES knowledge_revisions(problem_id, knowledge_id, revision) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS project_revisions (
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  revision INTEGER NOT NULL,
  title TEXT NOT NULL,
  objective TEXT NOT NULL,
  scope_json TEXT NOT NULL DEFAULT '{}',
  constraints_json TEXT NOT NULL DEFAULT '[]',
  acceptance_criteria_json TEXT NOT NULL DEFAULT '[]',
  stop_conditions_json TEXT NOT NULL DEFAULT '[]',
  flag_format TEXT,
  previous_revision INTEGER,
  created_at TEXT NOT NULL,
  actor_type TEXT NOT NULL DEFAULT 'user',
  actor_id TEXT NOT NULL DEFAULT 'local',
  reason TEXT,
  PRIMARY KEY(problem_id, revision)
);

CREATE TABLE IF NOT EXISTS state_changes (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  change_seq INTEGER NOT NULL,
  change_set_id TEXT NOT NULL,
  at TEXT NOT NULL,
  actor_type TEXT NOT NULL,
  actor_id TEXT NOT NULL,
  component TEXT NOT NULL,
  entity_type TEXT NOT NULL,
  entity_id TEXT NOT NULL,
  change_type TEXT NOT NULL,
  before_ref TEXT,
  after_ref TEXT,
  reason_code TEXT,
  reason TEXT,
  evidence_refs_json TEXT NOT NULL DEFAULT '[]',
  request_id TEXT,
  run_id TEXT,
  format_version INTEGER NOT NULL DEFAULT 1,
  event_seq INTEGER,
  migration_batch TEXT,
  UNIQUE(problem_id, change_seq)
);
CREATE INDEX IF NOT EXISTS idx_state_changes_entity ON state_changes(problem_id, entity_type, entity_id, change_seq);
CREATE INDEX IF NOT EXISTS idx_state_changes_set ON state_changes(problem_id, change_set_id);

CREATE TABLE IF NOT EXISTS migration_anomalies (
  id TEXT PRIMARY KEY,
  migration_batch TEXT NOT NULL,
  problem_id TEXT,
  anomaly_type TEXT NOT NULL,
  detail_json TEXT NOT NULL,
  created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS kb_references (
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  ref_id TEXT NOT NULL,
  catalog_id TEXT NOT NULL,
  kb_id TEXT NOT NULL,
  kb_revision INTEGER NOT NULL,
  content_sha256 TEXT NOT NULL,
  release_id TEXT NOT NULL,
  relation TEXT NOT NULL DEFAULT 'context' CHECK(relation IN ('context','provenance')),
  applicability TEXT NOT NULL DEFAULT 'unknown' CHECK(applicability IN ('unknown','applicable','not_applicable')),
  reason TEXT,
  project_revision INTEGER NOT NULL DEFAULT 1,
  fingerprint_id TEXT,
  run_id TEXT,
  record_type TEXT NOT NULL DEFAULT 'cited' CHECK(record_type IN ('returned','prepared','presented','cited','direct')),
  display_excerpt_sha256 TEXT,
  truncated INTEGER NOT NULL DEFAULT 0,
  legacy_unresolved INTEGER NOT NULL DEFAULT 0,
  display_excerpt TEXT,
  created_at TEXT NOT NULL,
  PRIMARY KEY (problem_id, ref_id)
);
CREATE INDEX IF NOT EXISTS idx_kb_references_kb ON kb_references(problem_id, catalog_id, kb_id, kb_revision);

CREATE TABLE IF NOT EXISTS decision_runs (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  round_no INTEGER NOT NULL,
  status TEXT NOT NULL,
  mode TEXT NOT NULL,
  target_revision INTEGER NOT NULL,
  input_revision INTEGER NOT NULL,
  control_epoch INTEGER NOT NULL,
  retry_granted INTEGER NOT NULL DEFAULT 0,
  report_ids_json TEXT NOT NULL DEFAULT '[]',
  message_ids_json TEXT NOT NULL DEFAULT '[]',
  plan_json TEXT,
  error_code TEXT,
  error_message TEXT,
  usage_json TEXT,
  started_at TEXT NOT NULL,
  finished_at TEXT,
  UNIQUE(problem_id, round_no)
);
CREATE INDEX IF NOT EXISTS idx_runs_problem ON decision_runs(problem_id);

CREATE TABLE IF NOT EXISTS candidates (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  candidate_key TEXT NOT NULL,
  value TEXT NOT NULL,
  normalized_value TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending',
  material_versions_json TEXT NOT NULL DEFAULT '[]',
  sources_json TEXT NOT NULL DEFAULT '[]',
  first_seen_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  decided_at TEXT,
  decision_note TEXT,
  UNIQUE(problem_id, candidate_key)
);
CREATE INDEX IF NOT EXISTS idx_candidates_problem ON candidates(problem_id);

CREATE TABLE IF NOT EXISTS candidate_events (
  problem_id TEXT NOT NULL,
  event_id TEXT NOT NULL,
  candidate_id TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY(problem_id, event_id)
);

CREATE TABLE IF NOT EXISTS snapshots (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  task_id TEXT NOT NULL,
  attempt_id TEXT NOT NULL,
  attempt_no INTEGER NOT NULL,
  status TEXT NOT NULL DEFAULT 'ready',
  manifest_path TEXT NOT NULL,
  file_count INTEGER NOT NULL,
  total_bytes INTEGER NOT NULL,
  material_versions_json TEXT NOT NULL DEFAULT '[]',
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_snapshots_problem ON snapshots(problem_id);

CREATE TABLE IF NOT EXISTS events (
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  seq INTEGER NOT NULL,
  event_id TEXT NOT NULL,
  type TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY(problem_id, seq)
);

CREATE TABLE IF NOT EXISTS idempotency_requests (
  request_id TEXT PRIMARY KEY,
  scope TEXT NOT NULL,
  problem_id TEXT NOT NULL,
  payload_hash TEXT NOT NULL,
  created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS problem_restarts (
  problem_id TEXT PRIMARY KEY,
  restarted_at TEXT NOT NULL
);
"#;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BudgetState {
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    #[serde(default)]
    pub max_wall_seconds: Option<u64>,
    #[serde(default)]
    pub window_started_at: String,
}

impl BudgetState {
    pub fn initial(max_cost_usd: Option<f64>, max_wall_seconds: Option<u64>, now: &str) -> Self {
        Self {
            max_cost_usd,
            max_wall_seconds,
            window_started_at: now.to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProblemRecord {
    pub id: ProblemId,
    pub request_id: Option<String>,
    pub request_hash: Option<String>,
    pub title: String,
    pub target: String,
    pub target_revision: i64,
    pub status: ProblemStatus,
    pub control_version: i64,
    pub control_epoch: i64,
    pub waiting: Option<WaitingReason>,
    pub outcome: Option<Outcome>,
    pub completion: Option<CompletionView>,
    pub private_markers: Vec<String>,
    pub budget: BudgetState,
    pub usage: UsageView,
    pub state: FactState,
    pub input_revision: i64,
    pub decided_revision: i64,
    pub retry_granted: bool,
    pub created_at: String,
    pub updated_at: String,
    pub last_event_seq: i64,
    pub min_event_seq: i64,
}

impl ProblemRecord {
    pub fn policy(&self, global_markers: &[String]) -> SharePolicy {
        let mut markers = self.private_markers.clone();
        for marker in global_markers {
            if !markers.contains(marker) {
                markers.push(marker.clone());
            }
        }
        SharePolicy::new(markers)
    }

    pub fn is_finished(&self) -> bool {
        self.status.is_finished()
    }
}

#[derive(Clone, Debug)]
pub struct NewMaterial {
    pub id: MaterialId,
    pub filename: String,
    pub sha256: String,
    pub size: u64,
    pub kind: MaterialKind,
    pub mime: String,
    pub encoding: Option<String>,
    pub share_allowed: bool,
    pub probe: ProbeResult,
}

pub struct Store {
    conn: Mutex<Connection>,
    event_tx: broadcast::Sender<()>,
    event_retention: Option<usize>,
    data_dir: PathBuf,
    db_path: PathBuf,
    read_only: bool,
}

#[cfg(unix)]
fn harden_path_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(metadata) = std::fs::metadata(path) {
        let mut permissions = metadata.permissions();
        if permissions.mode() & 0o777 != mode {
            permissions.set_mode(mode);
            let _ = std::fs::set_permissions(path, permissions);
        }
    }
}

#[cfg(not(unix))]
fn harden_path_mode(_path: &Path, _mode: u32) {}

fn harden_data_dir(data_dir: &Path) {
    harden_path_mode(data_dir, 0o700);
}

fn harden_db_files(db_path: &Path) {
    harden_path_mode(db_path, 0o600);
    for suffix in ["-wal", "-shm"] {
        let path = PathBuf::from(format!("{}{}", db_path.display(), suffix));
        harden_path_mode(&path, 0o600);
    }
}

type ClaimedAttemptRow = (
    String,
    String,
    String,
    i64,
    String,
    String,
    Option<String>,
    bool,
);

/// Whether a problem's configured cost/time limit is currently reached. Used
/// inside the claim transaction so queued attempts are not started after a
/// limit is hit by a concurrently committed round.
fn problem_limit_reached_tx(tx: &Transaction<'_>, problem_id: &str) -> AppResult<bool> {
    let row: Option<(String, f64, String)> = tx
        .query_row(
            "SELECT budget_json, cost_spent_usd, created_at FROM problems WHERE id=?1 AND status='running'",
            params![problem_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((budget_json, cost_spent_usd, created_at)) = row else {
        return Ok(true);
    };
    let budget: BudgetState = serde_json::from_str(&budget_json).unwrap_or(BudgetState {
        max_cost_usd: None,
        max_wall_seconds: None,
        window_started_at: created_at.clone(),
    });
    let window_started = if budget.window_started_at.is_empty() {
        created_at
    } else {
        budget.window_started_at
    };
    let elapsed = crate::util::elapsed_seconds_since(&window_started);
    let cost_reached = budget
        .max_cost_usd
        .map(|max| cost_spent_usd >= max)
        .unwrap_or(false);
    let time_reached = budget
        .max_wall_seconds
        .map(|max| elapsed >= max)
        .unwrap_or(false);
    Ok(cost_reached || time_reached)
}

/// Current on-disk schema version stored in `PRAGMA user_version`.
///
/// Version 0 is the pre-versioning schema (including the transient knowledge
/// tables). Version 1 introduces immutable project/knowledge revisions,
/// durable `state_changes`, version-bound evidence and transactional
/// migration. A database with a newer version is opened read-only.
pub const SCHEMA_VERSION: i64 = 3;
const MIGRATION_BATCH_V1: &str = "schema-v1";

fn table_has_column(conn: &Connection, table: &str, column: &str) -> AppResult<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    let mut found = false;
    for row in rows {
        if row? == column {
            found = true;
        }
    }
    Ok(found)
}

/// Bring version-0 databases to version 1 inside the caller's transaction.
/// All steps are idempotent so a failed migration can be retried from scratch
/// on the isolated copy; `user_version` is written by the caller only after
/// this function succeeds.
fn migrate_to_v1(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(SCHEMA)?;
    if !table_has_column(conn, "problems", "model_retry_count")? {
        conn.execute(
            "ALTER TABLE problems ADD COLUMN model_retry_count INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !table_has_column(conn, "knowledge_items", "head_revision")? {
        conn.execute(
            "ALTER TABLE knowledge_items ADD COLUMN head_revision INTEGER NOT NULL DEFAULT 1",
            [],
        )?;
    }
    let old_evidence = !table_has_column(conn, "knowledge_evidence", "knowledge_revision")?;
    type OldEvidenceRow = (
        Option<String>,
        String,
        Option<i64>,
        String,
        String,
        Option<String>,
        String,
    );
    let mut old_evidence_rows: Vec<OldEvidenceRow> = Vec::new();
    if old_evidence {
        let mut stmt = conn.prepare(
            "SELECT k.problem_id, e.knowledge_id, k.head_revision, e.evidence_kind,
                    e.evidence_id, e.material_version_id, e.created_at
             FROM knowledge_evidence e
             LEFT JOIN knowledge_items k ON k.id = e.knowledge_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?;
        for row in rows {
            old_evidence_rows.push(row?);
        }
    }
    backfill_knowledge_items(conn)?;
    backfill_project_revisions(conn)?;
    backfill_knowledge_revisions(conn)?;
    if old_evidence {
        conn.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
        conn.execute_batch(
            r#"CREATE TABLE knowledge_evidence_v2 (
  problem_id TEXT NOT NULL,
  knowledge_id TEXT NOT NULL,
  knowledge_revision INTEGER NOT NULL,
  evidence_kind TEXT NOT NULL,
  evidence_id TEXT NOT NULL,
  source_revision TEXT NOT NULL DEFAULT 'unknown',
  relation TEXT NOT NULL DEFAULT 'provenance' CHECK(relation IN ('supports','contradicts','context','provenance')),
  material_version_id TEXT,
  created_at TEXT NOT NULL,
  PRIMARY KEY (problem_id, knowledge_id, knowledge_revision, evidence_kind, evidence_id, source_revision, relation),
  FOREIGN KEY(problem_id, knowledge_id, knowledge_revision) REFERENCES knowledge_revisions(problem_id, knowledge_id, revision) ON DELETE CASCADE
);"#,
        )?;
        let now = now_rfc3339();
        for (problem_id, knowledge_id, knowledge_revision, kind, id, mat, created_at) in
            &old_evidence_rows
        {
            match (problem_id, knowledge_revision) {
                (Some(problem_id), Some(knowledge_revision)) => {
                    conn.execute(
                        "INSERT OR IGNORE INTO knowledge_evidence_v2(problem_id, knowledge_id, knowledge_revision, evidence_kind, evidence_id, source_revision, relation, material_version_id, created_at)
                         VALUES (?1,?2,?3,?4,?5,'unknown','provenance',?6,?7)",
                        params![
                            problem_id,
                            knowledge_id,
                            knowledge_revision,
                            kind,
                            id,
                            mat,
                            created_at
                        ],
                    )?;
                }
                _ => {
                    // Orphan reference from the pre-FK table: preserve it in
                    // a restricted reconciliation list instead of dropping it.
                    conn.execute(
                        "INSERT INTO migration_anomalies(id, migration_batch, problem_id, anomaly_type, detail_json, created_at)
                         VALUES (?1,?2,NULL,'orphan_knowledge_evidence',?3,?4)",
                        params![
                            new_id("anm"),
                            MIGRATION_BATCH_V1,
                            serde_json::to_string(&json!({
                                "knowledge_id": knowledge_id,
                                "evidence_kind": kind,
                                "evidence_id": id,
                                "material_version_id": mat,
                                "source_created_at": created_at,
                            }))
                            .unwrap_or_else(|_| "{}".into()),
                            now,
                        ],
                    )?;
                }
            }
        }
        conn.execute_batch(
            "DROP TABLE knowledge_evidence;
             ALTER TABLE knowledge_evidence_v2 RENAME TO knowledge_evidence;",
        )?;
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_knowledge_evidence_item ON knowledge_evidence(problem_id, knowledge_id, knowledge_revision);",
    )?;
    backfill_report_digests(conn)?;
    record_migration_changes(conn)?;
    Ok(())
}

/// Version 2 migration: normalize every problem's compatibility projection to
/// the strict facts/claims split and create any newly added tables. Existing
/// knowledge rows are unverified by default, so legacy `facts` move to
/// `claims`; verified rows with qualified supports may enter strict `facts`.
fn migrate_to_v2(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(SCHEMA)?;
    let problem_ids: Vec<String> = {
        let mut stmt = conn.prepare("SELECT id FROM problems ORDER BY id")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        out
    };
    for pid in problem_ids {
        let projected = project_fact_state_conn(conn, &pid)?;
        let state_json = serde_json::to_string(&projected).unwrap_or_else(|_| {
            "{\"facts\":[],\"claims\":[],\"assumptions\":[],\"excluded\":[]}".into()
        });
        conn.execute(
            "UPDATE problems SET state_json=?1 WHERE id=?2",
            params![state_json, pid],
        )?;
    }
    Ok(())
}

fn migrate_to_v3(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(SCHEMA)?;
    if !table_has_column(conn, "kb_references", "legacy_unresolved")? {
        conn.execute(
            "ALTER TABLE kb_references ADD COLUMN legacy_unresolved INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !table_has_column(conn, "kb_references", "display_excerpt")? {
        conn.execute(
            "ALTER TABLE kb_references ADD COLUMN display_excerpt TEXT",
            [],
        )?;
    }
    Ok(())
}

fn backfill_project_revisions(conn: &Connection) -> AppResult<()> {
    type ProjectRow = (String, String, String, i64, String);
    let mut rows_data: Vec<ProjectRow> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT p.id, p.title, p.target, p.target_revision, p.created_at
             FROM problems p
             WHERE NOT EXISTS (SELECT 1 FROM project_revisions r WHERE r.problem_id = p.id)",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        for row in rows {
            rows_data.push(row?);
        }
    }
    for (problem_id, title, target, revision, created_at) in rows_data {
        conn.execute(
            "INSERT INTO project_revisions(problem_id, revision, title, objective, scope_json, constraints_json, acceptance_criteria_json, stop_conditions_json, created_at, actor_type, actor_id, reason)
             VALUES (?1,?2,?3,?4,'{\"kind\":\"unknown\"}','[]','[]','[]',?5,'migration','migration','baseline observed at migration; earlier revisions unavailable')",
            params![problem_id, revision, title, target, created_at],
        )?;
    }
    Ok(())
}

fn knowledge_nature_for_kind(kind: &str) -> &'static str {
    match kind {
        "fact" => "claim",
        "assumption" => "assumption",
        "excluded" => "exclusion",
        _ => "claim",
    }
}

fn backfill_knowledge_revisions(conn: &Connection) -> AppResult<()> {
    type RowData = (
        String,
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<String>,
        String,
        i64,
        i64,
    );
    let mut rows_data: Vec<RowData> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT k.id, k.problem_id, k.kind, k.text, k.status, k.confidence, k.verify_by,
                    k.supersedes, k.created_round, k.updated_round, k.supersedes,
                    k.created_at, k.head_revision, p.target_revision
             FROM knowledge_items k
             JOIN problems p ON p.id = k.problem_id
             WHERE NOT EXISTS (
                 SELECT 1 FROM knowledge_revisions r
                 WHERE r.problem_id = k.problem_id AND r.knowledge_id = k.id AND r.revision = k.head_revision
             )",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<i64>>(8)?,
                r.get::<_, Option<i64>>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, String>(11)?,
                r.get::<_, i64>(12)?,
                r.get::<_, i64>(13)?,
            ))
        })?;
        for row in rows {
            rows_data.push(row?);
        }
    }
    for (
        id,
        problem_id,
        kind,
        text,
        status,
        confidence,
        verify_by,
        supersedes,
        created_round,
        _updated_round,
        _supersedes_again,
        created_at,
        head_revision,
        project_revision,
    ) in rows_data
    {
        let lifecycle = match status.as_str() {
            "active" | "superseded" | "retracted" => status.as_str(),
            _ => "active",
        };
        conn.execute(
            "INSERT OR IGNORE INTO knowledge_revisions(problem_id, knowledge_id, revision, kind, nature, verification, lifecycle, text, confidence, verify_by, project_revision, material_scope_json, previous_revision, supersedes_knowledge_id, reason, actor_type, actor_id, round, created_at)
             VALUES (?1,?2,?3,?4,?5,'unverified',?6,?7,?8,?9,?10,'{\"kind\":\"unknown\"}',NULL,?11,'migration baseline; original actor and verification unknown','migration','migration',?12,?13)",
            params![
                problem_id,
                id,
                head_revision,
                kind,
                knowledge_nature_for_kind(&kind),
                lifecycle,
                text,
                confidence,
                verify_by,
                project_revision,
                supersedes,
                created_round,
                created_at
            ],
        )?;
    }
    Ok(())
}

fn backfill_knowledge_items(conn: &Connection) -> AppResult<()> {
    let mut problems: Vec<(String, String, String)> = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT id, state_json, created_at FROM problems")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            problems.push(row?);
        }
    }
    for (problem_id, state_json, created_at) in problems {
        // Partial backfills must not drop JSON-only rows. Existing rows (even
        // retracted/superseded ones) win by exact same-kind text, so migration
        // never revives explicitly invalidated knowledge.
        let mut existing: BTreeSet<(String, String)> = BTreeSet::new();
        {
            let mut stmt =
                conn.prepare("SELECT kind, text FROM knowledge_items WHERE problem_id=?1")?;
            let rows = stmt.query_map(params![problem_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                existing.insert(row?);
            }
        }
        let state: FactState = serde_json::from_str(&state_json).unwrap_or_default();
        for (kind, list) in [
            ("fact", &state.facts),
            ("assumption", &state.assumptions),
            ("excluded", &state.excluded),
        ] {
            for text in list {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if existing.contains(&(kind.to_string(), trimmed.to_string())) {
                    continue;
                }
                let id = new_id("kn");
                conn.execute(
                    "INSERT INTO knowledge_items(id, problem_id, kind, text, status, confidence, created_round, updated_round, created_at, updated_at, head_revision)
                     VALUES (?1,?2,?3,?4,'active','medium',0,0,?5,?5,1)",
                    params![id, problem_id, kind, trimmed, created_at],
                )?;
                existing.insert((kind.to_string(), trimmed.to_string()));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct StateChangeInput {
    pub actor_type: String,
    pub actor_id: String,
    pub component: String,
    pub entity_type: String,
    pub entity_id: String,
    pub change_type: String,
    pub before_ref: Option<String>,
    pub after_ref: Option<String>,
    pub reason_code: Option<String>,
    pub reason: Option<String>,
    pub evidence_refs: Vec<String>,
    pub request_id: Option<String>,
    pub run_id: Option<String>,
    pub change_set_id: Option<String>,
    pub event_seq: Option<i64>,
    pub migration_batch: Option<String>,
}

impl StateChangeInput {
    pub(crate) fn new(
        actor_type: &str,
        actor_id: &str,
        component: &str,
        entity_type: &str,
        entity_id: &str,
        change_type: &str,
    ) -> Self {
        Self {
            actor_type: actor_type.to_string(),
            actor_id: actor_id.to_string(),
            component: component.to_string(),
            entity_type: entity_type.to_string(),
            entity_id: entity_id.to_string(),
            change_type: change_type.to_string(),
            before_ref: None,
            after_ref: None,
            reason_code: None,
            reason: None,
            evidence_refs: Vec::new(),
            request_id: None,
            run_id: None,
            change_set_id: None,
            event_seq: None,
            migration_batch: None,
        }
    }
}

/// Append one durable state change inside an existing transaction.
pub(crate) fn record_state_change_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    input: &StateChangeInput,
    now: &str,
) -> AppResult<(String, i64)> {
    record_state_change_conn(tx, problem_id, input, now)
}

fn record_state_change_conn(
    conn: &Connection,
    problem_id: &str,
    input: &StateChangeInput,
    now: &str,
) -> AppResult<(String, i64)> {
    let seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(change_seq),0)+1 FROM state_changes WHERE problem_id=?1",
        params![problem_id],
        |r| r.get(0),
    )?;
    let id = new_id("chg");
    let change_set_id = input.change_set_id.clone().unwrap_or_else(|| new_id("chs"));
    conn.execute(
        "INSERT INTO state_changes(id, problem_id, change_seq, change_set_id, at, actor_type, actor_id, component, entity_type, entity_id, change_type, before_ref, after_ref, reason_code, reason, evidence_refs_json, request_id, run_id, format_version, event_seq, migration_batch)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,1,?19,?20)",
        params![
            id,
            problem_id,
            seq,
            change_set_id,
            now,
            input.actor_type,
            input.actor_id,
            input.component,
            input.entity_type,
            input.entity_id,
            input.change_type,
            input.before_ref,
            input.after_ref,
            input.reason_code,
            input.reason,
            serde_json::to_string(&input.evidence_refs).unwrap_or_else(|_| "[]".into()),
            input.request_id,
            input.run_id,
            input.event_seq,
            input.migration_batch,
        ],
    )?;
    Ok((id, seq))
}

fn record_migration_changes(conn: &Connection) -> AppResult<()> {
    let problem_ids: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT p.id FROM problems p
             WHERE NOT EXISTS (
                 SELECT 1 FROM state_changes c
                 WHERE c.problem_id = p.id AND c.change_type = 'schema_migrated'
             )",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        out
    };
    let now = now_rfc3339();
    for pid in problem_ids {
        let mut input = StateChangeInput::new(
            "migration",
            "migration",
            "migration",
            "problem",
            &pid,
            "schema_migrated",
        );
        input.after_ref = Some(format!("schema:v{SCHEMA_VERSION}"));
        input.reason_code = Some("schema_migration".to_string());
        input.reason =
            Some("migrated baseline; historical actors and times left unknown".to_string());
        input.migration_batch = Some(MIGRATION_BATCH_V1.to_string());
        record_state_change_conn(conn, &pid, &input, &now)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Evidence references
// ---------------------------------------------------------------------------

fn parse_evidence_ref(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if let Some((kind, id)) = trimmed.split_once(':') {
        let kind = kind.trim().to_ascii_lowercase();
        let id = id.trim();
        if !kind.is_empty()
            && !id.is_empty()
            && matches!(
                kind.as_str(),
                "report"
                    | "task"
                    | "fingerprint"
                    | "material"
                    | "message"
                    | "candidate"
                    | "conclusion"
                    | "source"
                    | "probe"
                    | "run"
                    | "snapshot"
                    | "kb_ref"
            )
        {
            return (kind, id.to_string());
        }
    }
    ("ref".to_string(), trimmed.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedEvidence {
    pub kind: String,
    pub id: String,
    pub source_revision: String,
    pub relation: String,
    pub material_version_id: Option<String>,
}

fn resolve_evidence_ref_conn(
    conn: &Connection,
    problem_id: &str,
    raw: &str,
    strict: bool,
) -> AppResult<Option<ResolvedEvidence>> {
    let (kind, id) = parse_evidence_ref(raw);
    if id.is_empty() {
        if strict {
            return Err(AppError::conflict(
                "invalid_evidence_ref",
                "证据引用不能为空",
            ));
        }
        return Ok(None);
    }
    let row: Option<(String, Option<String>)> = match kind.as_str() {
        "material" => conn
            .query_row(
                "SELECT printf('v%d:%s', version_no, sha256), id FROM materials WHERE id=?1 AND problem_id=?2",
                params![id, problem_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
        "report" => conn
            .query_row(
                "SELECT attempt_id, NULL FROM reports WHERE id=?1 AND problem_id=?2",
                params![id, problem_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
        "task" => conn
            .query_row(
                "SELECT id, NULL FROM tasks WHERE id=?1 AND problem_id=?2",
                params![id, problem_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
        "fingerprint" => conn
            .query_row(
                "SELECT created_at, NULL FROM fingerprints WHERE id=?1 AND problem_id=?2",
                params![id, problem_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
        "message" => conn
            .query_row(
                "SELECT created_at, NULL FROM messages WHERE id=?1 AND problem_id=?2",
                params![id, problem_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
        "candidate" => conn
            .query_row(
                "SELECT status, NULL FROM candidates WHERE id=?1 AND problem_id=?2",
                params![id, problem_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
        "conclusion" => conn
            .query_row(
                "SELECT created_at, NULL FROM conclusions WHERE id=?1 AND problem_id=?2",
                params![id, problem_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
        "run" => conn
            .query_row(
                "SELECT created_at, NULL FROM decision_runs WHERE id=?1 AND problem_id=?2",
                params![id, problem_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
        "snapshot" => conn
            .query_row(
                "SELECT created_at, NULL FROM snapshots WHERE id=?1 AND problem_id=?2",
                params![id, problem_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
        "kb_ref" => {
            let row: Option<(String, String, String, i64, String, String)> = conn
                .query_row(
                    "SELECT release_id, catalog_id, kb_id, kb_revision, content_sha256, relation
                     FROM kb_references WHERE problem_id=?1 AND ref_id=?2",
                    params![problem_id, id],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    },
                )
                .optional()?;
            match row {
                Some((release_id, catalog_id, kb_id, kb_revision, sha, relation)) => {
                    return Ok(Some(ResolvedEvidence {
                        kind,
                        id,
                        source_revision: format!(
                            "{release_id}:{catalog_id}:{kb_id}@r{kb_revision}:{sha}"
                        ),
                        relation,
                        material_version_id: None,
                    }));
                }
                None => {
                    if strict {
                        return Err(AppError::conflict(
                            "invalid_evidence_ref",
                            format!("KB 引用不存在或不属于该题目：{raw}"),
                        ));
                    }
                    return Ok(None);
                }
            }
        }
        _ => {
            return Ok(Some(ResolvedEvidence {
                kind,
                id,
                source_revision: "unresolved".to_string(),
                relation: "provenance".to_string(),
                material_version_id: None,
            }));
        }
    };
    match row {
        Some((source_revision, material_version_id)) => {
            let relation = match kind.as_str() {
                "material" | "report" | "message" | "snapshot" => "supports",
                // Derived metadata and judgments are provenance only; they
                // must not be usable as independent verification support.
                _ => "provenance",
            };
            Ok(Some(ResolvedEvidence {
                kind,
                id,
                source_revision,
                relation: relation.to_string(),
                material_version_id,
            }))
        }
        None => {
            if strict {
                Err(AppError::conflict(
                    "invalid_evidence_ref",
                    format!("证据引用不存在或不属于该题目：{raw}"),
                ))
            } else {
                Ok(None)
            }
        }
    }
}

pub(crate) fn resolve_evidence_refs_conn(
    conn: &Connection,
    problem_id: &str,
    refs: &[String],
    strict: bool,
) -> AppResult<Vec<ResolvedEvidence>> {
    let mut out: Vec<ResolvedEvidence> = Vec::new();
    for raw in refs {
        if let Some(resolved) = resolve_evidence_ref_conn(conn, problem_id, raw, strict)? {
            if !out.contains(&resolved) {
                out.push(resolved);
            }
        }
    }
    Ok(out)
}

fn insert_evidence_rows_conn(
    conn: &Connection,
    problem_id: &str,
    knowledge_id: &str,
    revision: i64,
    resolved: &[ResolvedEvidence],
    now: &str,
) -> AppResult<usize> {
    let mut inserted = 0usize;
    for ev in resolved {
        inserted += conn.execute(
            "INSERT OR IGNORE INTO knowledge_evidence(problem_id, knowledge_id, knowledge_revision, evidence_kind, evidence_id, source_revision, relation, material_version_id, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                problem_id,
                knowledge_id,
                revision,
                ev.kind,
                ev.id,
                ev.source_revision,
                ev.relation,
                ev.material_version_id,
                now,
            ],
        )?;
    }
    Ok(inserted)
}

fn evidence_rows_conn(
    conn: &Connection,
    problem_id: &str,
    knowledge_id: &str,
    revision: i64,
) -> AppResult<Vec<(String, String, String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT evidence_kind, evidence_id, source_revision, relation
         FROM knowledge_evidence
         WHERE problem_id=?1 AND knowledge_id=?2 AND knowledge_revision=?3",
    )?;
    let rows = stmt.query_map(params![problem_id, knowledge_id, revision], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn material_scope_for_revision_conn(
    conn: &Connection,
    problem_id: &str,
    knowledge_id: &str,
    revision: i64,
) -> AppResult<String> {
    let mut stmt = conn.prepare(
        "SELECT e.evidence_id, m.version_no, m.sha256
         FROM knowledge_evidence e
         LEFT JOIN materials m ON m.id = e.evidence_id AND m.problem_id = e.problem_id
         WHERE e.problem_id=?1 AND e.knowledge_id=?2 AND e.knowledge_revision=?3
           AND e.evidence_kind='material'
         ORDER BY e.evidence_id ASC",
    )?;
    let rows = stmt.query_map(params![problem_id, knowledge_id, revision], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<i64>>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut materials = Vec::new();
    for row in rows {
        let (id, version_no, sha256) = row?;
        materials.push(json!({
            "id": id,
            "version_no": version_no,
            "sha256": sha256,
        }));
    }
    if materials.is_empty() {
        Ok("{\"kind\":\"unknown\"}".to_string())
    } else {
        Ok(json!({"kind": "material_set", "materials": materials}).to_string())
    }
}

// ---------------------------------------------------------------------------
// Knowledge revisions
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
#[allow(dead_code)]
struct KnowledgeHeadRow {
    id: String,
    kind: String,
    text: String,
    confidence: String,
    verify_by: Option<String>,
    head_revision: i64,
    project_revision: i64,
    nature: String,
    verification: String,
    lifecycle: String,
    material_scope_json: String,
    supersedes_knowledge_id: Option<String>,
    supersedes_revision: Option<i64>,
}

fn load_knowledge_head_conn(
    conn: &Connection,
    problem_id: &str,
    knowledge_id: &str,
) -> AppResult<Option<KnowledgeHeadRow>> {
    conn.query_row(
        "SELECT k.id, k.kind, k.text, k.confidence, k.verify_by, k.head_revision,
                COALESCE(r.project_revision, p.target_revision, 1),
                COALESCE(r.nature, 'claim'),
                COALESCE(r.verification, 'unverified'),
                COALESCE(r.lifecycle, k.status),
                COALESCE(r.material_scope_json, '{\"kind\":\"unknown\"}'),
                r.supersedes_knowledge_id, r.supersedes_revision
         FROM knowledge_items k
         JOIN problems p ON p.id = k.problem_id
         LEFT JOIN knowledge_revisions r
           ON r.problem_id = k.problem_id AND r.knowledge_id = k.id AND r.revision = k.head_revision
         WHERE k.problem_id=?1 AND k.id=?2",
        params![problem_id, knowledge_id],
        |r| {
            Ok(KnowledgeHeadRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                text: r.get(2)?,
                confidence: r.get(3)?,
                verify_by: r.get(4)?,
                head_revision: r.get(5)?,
                project_revision: r.get(6)?,
                nature: r.get(7)?,
                verification: r.get(8)?,
                lifecycle: r.get(9)?,
                material_scope_json: r.get(10)?,
                supersedes_knowledge_id: r.get(11)?,
                supersedes_revision: r.get(12)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

pub(crate) struct KnowledgeActor<'a> {
    pub actor_type: &'a str,
    pub actor_id: &'a str,
    pub component: &'a str,
    pub round: Option<i64>,
    pub run_id: Option<&'a str>,
    pub request_id: Option<&'a str>,
    pub reason: Option<&'a str>,
    pub strict_evidence: bool,
    pub change_set_id: Option<&'a str>,
}

impl<'a> KnowledgeActor<'a> {
    pub(crate) fn workflow(round: i64, run_id: &'a str, change_set_id: Option<&'a str>) -> Self {
        Self {
            actor_type: "model",
            actor_id: "workflow",
            component: "workflow",
            round: Some(round),
            run_id: Some(run_id),
            request_id: None,
            reason: None,
            strict_evidence: true,
            change_set_id,
        }
    }

    pub(crate) fn legacy(round: i64, run_id: &'a str, change_set_id: Option<&'a str>) -> Self {
        Self {
            strict_evidence: false,
            ..Self::workflow(round, run_id, change_set_id)
        }
    }
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(crate) struct KnowledgeMutation {
    pub knowledge_id: String,
    pub revision: i64,
    pub created: bool,
    pub changed: bool,
}

fn state_change_input_for_knowledge(
    actor: &KnowledgeActor<'_>,
    knowledge_id: &str,
    change_type: &str,
    before_ref: Option<String>,
    after_ref: Option<String>,
    reason: Option<&str>,
    evidence_refs: Vec<String>,
) -> StateChangeInput {
    let mut input = StateChangeInput::new(
        actor.actor_type,
        actor.actor_id,
        actor.component,
        "knowledge",
        knowledge_id,
        change_type,
    );
    input.before_ref = before_ref;
    input.after_ref = after_ref;
    input.reason_code = Some(change_type.to_string());
    input.reason = reason.map(str::to_string);
    input.evidence_refs = evidence_refs.into_iter().take(16).collect();
    input.request_id = actor.request_id.map(str::to_string);
    input.run_id = actor.run_id.map(str::to_string);
    input.change_set_id = actor.change_set_id.map(str::to_string);
    input
}

#[allow(clippy::too_many_arguments)]
fn insert_knowledge_version_conn(
    conn: &Connection,
    problem_id: &str,
    knowledge_id: &str,
    revision: i64,
    kind: &str,
    nature: &str,
    verification: &str,
    lifecycle: &str,
    text: &str,
    confidence: &str,
    verify_by: Option<&str>,
    project_revision: i64,
    previous_revision: Option<i64>,
    supersedes_knowledge_id: Option<&str>,
    supersedes_revision: Option<i64>,
    superseded_by_knowledge_id: Option<&str>,
    superseded_by_revision: Option<i64>,
    reason: Option<&str>,
    actor: &KnowledgeActor<'_>,
    now: &str,
) -> AppResult<()> {
    conn.execute(
        "INSERT INTO knowledge_revisions(problem_id, knowledge_id, revision, kind, nature, verification, lifecycle, text, confidence, verify_by, project_revision, material_scope_json, previous_revision, supersedes_knowledge_id, supersedes_revision, superseded_by_knowledge_id, superseded_by_revision, reason, actor_type, actor_id, round, run_id, created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'{\"kind\":\"unknown\"}',?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
        params![
            problem_id,
            knowledge_id,
            revision,
            kind,
            nature,
            verification,
            lifecycle,
            text,
            confidence,
            verify_by,
            project_revision,
            previous_revision,
            supersedes_knowledge_id,
            supersedes_revision,
            superseded_by_knowledge_id,
            superseded_by_revision,
            reason,
            actor.actor_type,
            actor.actor_id,
            actor.round,
            actor.run_id,
            now,
        ],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn update_revision_scope_and_projection_conn(
    conn: &Connection,
    problem_id: &str,
    knowledge_id: &str,
    revision: i64,
    lifecycle: &str,
    text: &str,
    confidence: &str,
    verify_by: Option<&str>,
    supersedes: Option<&str>,
    actor: &KnowledgeActor<'_>,
    now: &str,
) -> AppResult<()> {
    let scope = material_scope_for_revision_conn(conn, problem_id, knowledge_id, revision)?;
    conn.execute(
        "UPDATE knowledge_revisions SET material_scope_json=?1 WHERE problem_id=?2 AND knowledge_id=?3 AND revision=?4",
        params![scope, problem_id, knowledge_id, revision],
    )?;
    conn.execute(
        "UPDATE knowledge_items SET text=?1, status=?2, confidence=?3, verify_by=?4,
                updated_round=?5, updated_at=?6, head_revision=?7,
                supersedes=COALESCE(?8, supersedes)
         WHERE id=?9 AND problem_id=?10",
        params![
            text,
            lifecycle,
            confidence,
            verify_by,
            actor.round,
            now,
            revision,
            supersedes,
            knowledge_id,
            problem_id,
        ],
    )?;
    Ok(())
}

fn current_project_revision_conn(conn: &Connection, problem_id: &str) -> AppResult<i64> {
    conn.query_row(
        "SELECT target_revision FROM problems WHERE id=?1",
        params![problem_id],
        |r| r.get(0),
    )
    .map_err(Into::into)
}

/// Material scope derived from resolved references before a write. Unknown is
/// used when no fixed material version is cited; it is never treated as
/// project_only or as an empty material set.
fn material_scope_json_from_resolved_conn(
    conn: &Connection,
    problem_id: &str,
    resolved: &[ResolvedEvidence],
) -> AppResult<String> {
    let mut materials: Vec<(String, Option<i64>, Option<String>)> = Vec::new();
    for ev in resolved.iter().filter(|ev| ev.kind == "material") {
        if materials.iter().any(|(id, _, _)| id == &ev.id) {
            continue;
        }
        let row: Option<(i64, String)> = conn
            .query_row(
                "SELECT version_no, sha256 FROM materials WHERE id=?1 AND problem_id=?2",
                params![ev.id, problem_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (version_no, sha256) = match row {
            Some((version_no, sha256)) => (Some(version_no), Some(sha256)),
            None => (None, None),
        };
        materials.push((ev.id.clone(), version_no, sha256));
    }
    materials.sort_by(|a, b| a.0.cmp(&b.0));
    if materials.is_empty() {
        Ok("{\"kind\":\"unknown\"}".to_string())
    } else {
        Ok(json!({
            "kind": "material_set",
            "materials": materials
                .into_iter()
                .map(|(id, version_no, sha256)| json!({
                    "id": id,
                    "version_no": version_no,
                    "sha256": sha256,
                }))
                .collect::<Vec<_>>()
        })
        .to_string())
    }
}

/// Exact same text only counts as the same knowledge identity when the item
/// was asserted under the same project revision and the same fixed material
/// scope. Other versions remain separate identities.
fn active_exact_matches_conn(
    conn: &Connection,
    problem_id: &str,
    kind: &str,
    text: &str,
    project_revision: i64,
    material_scope_json: &str,
) -> AppResult<Vec<(String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT k.id, COALESCE(r.lifecycle, k.status),
                COALESCE(r.project_revision, p.target_revision, 1),
                COALESCE(r.material_scope_json, '{\"kind\":\"unknown\"}')
         FROM knowledge_items k
         JOIN problems p ON p.id = k.problem_id
         LEFT JOIN knowledge_revisions r
           ON r.problem_id = k.problem_id AND r.knowledge_id = k.id AND r.revision = k.head_revision
         WHERE k.problem_id=?1 AND k.kind=?2 AND COALESCE(r.text, k.text)=?3
         ORDER BY k.created_at ASC, k.rowid ASC, k.id ASC",
    )?;
    let rows = stmt.query_map(params![problem_id, kind, text], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, lifecycle, revision, scope_json) = row?;
        if revision == project_revision && scope_json == material_scope_json {
            out.push((id, lifecycle));
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn create_knowledge_record_conn(
    conn: &Connection,
    problem_id: &str,
    kind: &str,
    input: &KnowledgeInput,
    lifecycle: &str,
    actor: &KnowledgeActor<'_>,
    supersedes: Option<(&str, i64)>,
    now: &str,
) -> AppResult<KnowledgeMutation> {
    let text = input.text.trim();
    if text.is_empty() {
        return Err(AppError::bad_request(
            "empty_knowledge_text",
            "知识正文不能为空",
        ));
    }
    let project_revision: i64 = conn.query_row(
        "SELECT target_revision FROM problems WHERE id=?1",
        params![problem_id],
        |r| r.get(0),
    )?;
    let id = new_id("kn");
    let confidence = input
        .confidence
        .as_deref()
        .map(str::trim)
        .filter(|value| matches!(*value, "high" | "medium" | "low"))
        .unwrap_or("medium");
    let nature = knowledge_nature_for_kind(kind);
    conn.execute(
        "INSERT INTO knowledge_items(id, problem_id, kind, text, status, confidence, verify_by, created_round, updated_round, supersedes, created_at, updated_at, head_revision)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?8,?9,?10,?10,1)",
        params![
            id,
            problem_id,
            kind,
            text,
            lifecycle,
            confidence,
            input.verify_by.as_deref(),
            actor.round,
            supersedes.map(|(old, _)| old),
            now,
        ],
    )?;
    insert_knowledge_version_conn(
        conn,
        problem_id,
        &id,
        1,
        kind,
        nature,
        "unverified",
        lifecycle,
        text,
        confidence,
        input.verify_by.as_deref(),
        project_revision,
        None,
        supersedes.map(|(old, _)| old),
        supersedes.map(|(_, rev)| rev),
        None,
        None,
        actor.reason,
        actor,
        now,
    )?;
    let resolved = resolve_evidence_refs_conn(
        conn,
        problem_id,
        &input.evidence_refs,
        actor.strict_evidence,
    )?;
    insert_evidence_rows_conn(conn, problem_id, &id, 1, &resolved, now)?;
    update_revision_scope_and_projection_conn(
        conn,
        problem_id,
        &id,
        1,
        lifecycle,
        text,
        confidence,
        input.verify_by.as_deref(),
        supersedes.map(|(old, _)| old),
        actor,
        now,
    )?;
    let change = state_change_input_for_knowledge(
        actor,
        &id,
        "knowledge_added",
        None,
        Some(format!("knowledge:{id}@r1")),
        actor.reason,
        input.evidence_refs.clone(),
    );
    record_state_change_conn(conn, problem_id, &change, now)?;
    rebuild_state_projection_conn(conn, problem_id, now)?;
    Ok(KnowledgeMutation {
        knowledge_id: id,
        revision: 1,
        created: true,
        changed: true,
    })
}

/// Add a knowledge item as an explicit proposal. Exact duplicate active text
/// reuses the existing identity and only appends a revision when new valid
/// evidence is attached. Revoked history is never reactivated by an ordinary
/// add; punctuation/case normalization is never used for identity.
#[allow(clippy::too_many_arguments)]
pub(crate) fn add_knowledge_item_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    kind: &str,
    input: &KnowledgeInput,
    _status: &str,
    actor: &KnowledgeActor<'_>,
    now: &str,
) -> AppResult<KnowledgeMutation> {
    let text = input.text.trim();
    if text.is_empty() {
        return Err(AppError::bad_request(
            "empty_knowledge_text",
            "知识正文不能为空",
        ));
    }
    let project_revision = current_project_revision_conn(tx, problem_id)?;
    let resolved =
        resolve_evidence_refs_conn(tx, problem_id, &input.evidence_refs, actor.strict_evidence)?;
    let material_scope_json = material_scope_json_from_resolved_conn(tx, problem_id, &resolved)?;
    let matches = active_exact_matches_conn(
        tx,
        problem_id,
        kind,
        text,
        project_revision,
        &material_scope_json,
    )?;
    if let Some((existing_id, _lifecycle)) = matches
        .iter()
        .find(|(_, lifecycle)| lifecycle == "active")
        .cloned()
    {
        let Some(head) = load_knowledge_head_conn(tx, problem_id, &existing_id)? else {
            return Err(AppError::conflict(
                "knowledge_head_missing",
                "知识条目缺少当前版本",
            ));
        };
        // Human-decided knowledge is not silently rewritten by a model; the
        // model's duplicate proposal is a no-op (a human can add evidence via
        // the verification flow if needed).
        if actor.actor_type == "model" && head.verification != "unverified" {
            return Ok(KnowledgeMutation {
                knowledge_id: existing_id,
                revision: head.head_revision,
                created: false,
                changed: false,
            });
        }
        let existing = evidence_rows_conn(tx, problem_id, &existing_id, head.head_revision)?;
        let new_evidence: Vec<ResolvedEvidence> = resolved
            .iter()
            .filter(|ev| {
                !existing.iter().any(|(kind, id, source, relation)| {
                    kind == &ev.kind
                        && id == &ev.id
                        && source == &ev.source_revision
                        && relation == &ev.relation
                })
            })
            .cloned()
            .collect();
        if new_evidence.is_empty() {
            return Ok(KnowledgeMutation {
                knowledge_id: existing_id,
                revision: head.head_revision,
                created: false,
                changed: false,
            });
        }
        let next = head.head_revision + 1;
        let confidence = input
            .confidence
            .as_deref()
            .filter(|v| matches!(*v, "high" | "medium" | "low"))
            .unwrap_or(&head.confidence)
            .to_string();
        let verify_by = input.verify_by.clone().or_else(|| head.verify_by.clone());
        insert_knowledge_version_conn(
            tx,
            problem_id,
            &head.id,
            next,
            &head.kind,
            &head.nature,
            &head.verification,
            &head.lifecycle,
            &head.text,
            &confidence,
            verify_by.as_deref(),
            head.project_revision,
            Some(head.head_revision),
            head.supersedes_knowledge_id.as_deref(),
            head.supersedes_revision,
            None,
            None,
            actor.reason,
            actor,
            now,
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO knowledge_evidence(problem_id, knowledge_id, knowledge_revision, evidence_kind, evidence_id, source_revision, relation, material_version_id, created_at)
             SELECT problem_id, knowledge_id, ?1, evidence_kind, evidence_id, source_revision, relation, material_version_id, created_at
             FROM knowledge_evidence WHERE problem_id=?2 AND knowledge_id=?3 AND knowledge_revision=?4",
            params![next, problem_id, head.id, head.head_revision],
        )?;
        insert_evidence_rows_conn(tx, problem_id, &head.id, next, &new_evidence, now)?;
        update_revision_scope_and_projection_conn(
            tx,
            problem_id,
            &head.id,
            next,
            &head.lifecycle,
            &head.text,
            &confidence,
            verify_by.as_deref(),
            head.supersedes_knowledge_id.as_deref(),
            actor,
            now,
        )?;
        let change = state_change_input_for_knowledge(
            actor,
            &head.id,
            "knowledge_evidence_added",
            Some(format!("knowledge:{}@r{}", head.id, head.head_revision)),
            Some(format!("knowledge:{}@r{next}", head.id)),
            actor.reason,
            input.evidence_refs.clone(),
        );
        record_state_change_conn(tx, problem_id, &change, now)?;
        rebuild_state_projection_conn(tx, problem_id, now)?;
        return Ok(KnowledgeMutation {
            knowledge_id: existing_id,
            revision: next,
            created: false,
            changed: true,
        });
    }
    if let Some((revoked_id, lifecycle)) = matches.first() {
        return Err(AppError::conflict(
            "knowledge_reactivation_required",
            format!(
                "知识 {revoked_id} 已处于 {lifecycle} 状态，普通新增不能重新激活；需要显式重新考虑流程"
            ),
        ));
    }
    create_knowledge_record_conn(tx, problem_id, kind, input, "active", actor, None, now)
}

pub(crate) fn retract_knowledge_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    knowledge_id: &str,
    actor: &KnowledgeActor<'_>,
    now: &str,
) -> AppResult<KnowledgeMutation> {
    let Some(head) = load_knowledge_head_conn(tx, problem_id, knowledge_id)? else {
        return Err(AppError::conflict(
            "invalid_knowledge_target",
            format!("撤回目标不存在或不属于该题目：{knowledge_id}"),
        ));
    };
    if head.lifecycle != "active" {
        return Err(AppError::conflict(
            "invalid_knowledge_target",
            format!(
                "知识 {knowledge_id} 当前状态为 {}，不能撤回",
                head.lifecycle
            ),
        ));
    }
    if actor.actor_type == "model" && head.verification != "unverified" {
        return Err(AppError::conflict(
            "human_verification_protected",
            "人工已核验、争议或证伪的知识不能由模型直接撤回",
        ));
    }
    let next = head.head_revision + 1;
    insert_knowledge_version_conn(
        tx,
        problem_id,
        &head.id,
        next,
        &head.kind,
        &head.nature,
        &head.verification,
        "retracted",
        &head.text,
        &head.confidence,
        head.verify_by.as_deref(),
        head.project_revision,
        Some(head.head_revision),
        head.supersedes_knowledge_id.as_deref(),
        head.supersedes_revision,
        None,
        None,
        actor.reason.or(Some("retracted")),
        actor,
        now,
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO knowledge_evidence(problem_id, knowledge_id, knowledge_revision, evidence_kind, evidence_id, source_revision, relation, material_version_id, created_at)
         SELECT problem_id, knowledge_id, ?1, evidence_kind, evidence_id, source_revision, relation, material_version_id, created_at
         FROM knowledge_evidence WHERE problem_id=?2 AND knowledge_id=?3 AND knowledge_revision=?4",
        params![next, problem_id, head.id, head.head_revision],
    )?;
    update_revision_scope_and_projection_conn(
        tx,
        problem_id,
        &head.id,
        next,
        "retracted",
        &head.text,
        &head.confidence,
        head.verify_by.as_deref(),
        head.supersedes_knowledge_id.as_deref(),
        actor,
        now,
    )?;
    let change = state_change_input_for_knowledge(
        actor,
        &head.id,
        "knowledge_retracted",
        Some(format!("knowledge:{}@r{}", head.id, head.head_revision)),
        Some(format!("knowledge:{}@r{next}", head.id)),
        actor.reason,
        Vec::new(),
    );
    record_state_change_conn(tx, problem_id, &change, now)?;
    rebuild_state_projection_conn(tx, problem_id, now)?;
    Ok(KnowledgeMutation {
        knowledge_id: head.id,
        revision: next,
        created: false,
        changed: true,
    })
}

/// Human verification/dispute/refutation appends a new immutable revision.
/// Requires the caller's expected revision and at least one resolvable fixed
/// evidence reference; missing/unknown refs reject the whole change.
#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_knowledge_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    knowledge_id: &str,
    verification: &str,
    reason: &str,
    evidence_refs: &[String],
    expected_revision: Option<i64>,
    actor: &KnowledgeActor<'_>,
    now: &str,
) -> AppResult<KnowledgeMutation> {
    if !matches!(verification, "verified" | "disputed" | "refuted") {
        return Err(AppError::bad_request(
            "invalid_verification",
            "核验结果必须是 verified、disputed 或 refuted",
        ));
    }
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(AppError::bad_request(
            "reason_required",
            "核验、争议或证伪必须填写理由",
        ));
    }
    let Some(head) = load_knowledge_head_conn(tx, problem_id, knowledge_id)? else {
        return Err(AppError::conflict(
            "invalid_knowledge_target",
            format!("核验目标不存在或不属于该题目：{knowledge_id}"),
        ));
    };
    if head.lifecycle != "active" {
        return Err(AppError::conflict(
            "invalid_knowledge_target",
            format!(
                "知识 {knowledge_id} 当前状态为 {}，不能核验",
                head.lifecycle
            ),
        ));
    }
    let Some(expected) = expected_revision else {
        return Err(AppError::precondition_required(
            "precondition_required",
            "修改知识核验必须提供 expected_revision，请刷新后再操作",
        )
        .with_details(json!({"knowledge_revision": head.head_revision})));
    };
    if expected != head.head_revision {
        return Err(AppError::conflict(
            "stale_knowledge_revision",
            "知识条目已被修改，请刷新后再核验",
        )
        .with_details(json!({"knowledge_revision": head.head_revision})));
    }
    let mut resolved = resolve_evidence_refs_conn(tx, problem_id, evidence_refs, true)?;
    let eligible_support =
        |ev: &ResolvedEvidence| ev.source_revision != "unresolved" && ev.relation == "supports";
    if !resolved.iter().any(eligible_support) {
        return Err(AppError::conflict(
            "verification_evidence_required",
            "核验、争议或证伪必须引用至少一条可解析的同题观察/材料证据",
        ));
    }
    let existing_scope: Value = serde_json::from_str(&head.material_scope_json)
        .unwrap_or_else(|_| json!({"kind": "unknown"}));
    let mut effective_scope = head.material_scope_json.clone();
    if verification == "verified" {
        match existing_scope.get("kind").and_then(Value::as_str) {
            Some("material_set") => {
                let scope_ids: BTreeSet<String> = existing_scope
                    .get("materials")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|m| m.get("id").and_then(Value::as_str).map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                for ev in resolved
                    .iter()
                    .filter(|ev| eligible_support(ev) && ev.kind == "material")
                {
                    if !scope_ids.contains(&ev.id) {
                        return Err(AppError::conflict(
                            "verification_scope_mismatch",
                            "核验支持证据的材料范围与陈述声明的材料范围不一致",
                        ));
                    }
                }
            }
            None | Some("unknown") => {
                let supporting: Vec<ResolvedEvidence> = resolved
                    .iter()
                    .filter(|ev| eligible_support(ev))
                    .cloned()
                    .collect();
                effective_scope =
                    material_scope_json_from_resolved_conn(tx, problem_id, &supporting)?;
            }
            Some("project_only") => {
                if resolved
                    .iter()
                    .any(|ev| eligible_support(ev) && ev.kind == "material")
                {
                    return Err(AppError::conflict(
                        "verification_scope_mismatch",
                        "project_only 陈述不能通过材料证据扩大适用范围",
                    ));
                }
            }
            _ => {
                return Err(AppError::conflict(
                    "verification_scope_mismatch",
                    "知识条目的材料范围未知或无效，不能自动完成核验",
                ));
            }
        }
    }
    // Only observation/material references count as support or contradiction;
    // derived metadata and judgments remain provenance.
    for ev in &mut resolved {
        if eligible_support(ev) {
            ev.relation = match verification {
                "verified" => "supports",
                _ => "contradicts",
            }
            .to_string();
        }
    }
    let next = head.head_revision + 1;
    insert_knowledge_version_conn(
        tx,
        problem_id,
        &head.id,
        next,
        &head.kind,
        &head.nature,
        verification,
        &head.lifecycle,
        &head.text,
        &head.confidence,
        head.verify_by.as_deref(),
        head.project_revision,
        Some(head.head_revision),
        head.supersedes_knowledge_id.as_deref(),
        head.supersedes_revision,
        None,
        None,
        Some(reason),
        actor,
        now,
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO knowledge_evidence(problem_id, knowledge_id, knowledge_revision, evidence_kind, evidence_id, source_revision, relation, material_version_id, created_at)
         SELECT problem_id, knowledge_id, ?1, evidence_kind, evidence_id, source_revision, relation, material_version_id, created_at
         FROM knowledge_evidence WHERE problem_id=?2 AND knowledge_id=?3 AND knowledge_revision=?4",
        params![next, problem_id, head.id, head.head_revision],
    )?;
    // A new revision cannot hold both supports and contradicts for the same
    // source version: replacing the relation replaces the old row.
    for ev in &resolved {
        if ev.source_revision == "unresolved" {
            continue;
        }
        tx.execute(
            "DELETE FROM knowledge_evidence
             WHERE problem_id=?1 AND knowledge_id=?2 AND knowledge_revision=?3
               AND evidence_kind=?4 AND evidence_id=?5 AND source_revision=?6
               AND relation != ?7",
            params![
                problem_id,
                head.id,
                next,
                ev.kind,
                ev.id,
                ev.source_revision,
                ev.relation
            ],
        )?;
    }
    insert_evidence_rows_conn(tx, problem_id, &head.id, next, &resolved, now)?;
    update_revision_scope_and_projection_conn(
        tx,
        problem_id,
        &head.id,
        next,
        &head.lifecycle,
        &head.text,
        &head.confidence,
        head.verify_by.as_deref(),
        head.supersedes_knowledge_id.as_deref(),
        actor,
        now,
    )?;
    // Contradicting evidence never widens material scope; verification uses
    // the scope checked/derived above.
    tx.execute(
        "UPDATE knowledge_revisions SET material_scope_json=?1
         WHERE problem_id=?2 AND knowledge_id=?3 AND revision=?4",
        params![effective_scope, problem_id, head.id, next],
    )?;
    let change_type = match verification {
        "verified" => "knowledge_verified",
        "disputed" => "knowledge_disputed",
        _ => "knowledge_refuted",
    };
    let change = state_change_input_for_knowledge(
        actor,
        &head.id,
        change_type,
        Some(format!("knowledge:{}@r{}", head.id, head.head_revision)),
        Some(format!("knowledge:{}@r{next}", head.id)),
        Some(reason),
        evidence_refs.to_vec(),
    );
    record_state_change_conn(tx, problem_id, &change, now)?;
    rebuild_state_projection_tx(tx, problem_id, now)?;
    Ok(KnowledgeMutation {
        knowledge_id: head.id,
        revision: next,
        created: false,
        changed: true,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn supersede_knowledge_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    old_id: &str,
    new_input: &KnowledgeInput,
    actor: &KnowledgeActor<'_>,
    now: &str,
) -> AppResult<(KnowledgeMutation, KnowledgeMutation)> {
    let Some(old) = load_knowledge_head_conn(tx, problem_id, old_id)? else {
        return Err(AppError::conflict(
            "invalid_knowledge_target",
            format!("替代目标不存在或不属于该题目：{old_id}"),
        ));
    };
    if old.lifecycle != "active" {
        return Err(AppError::conflict(
            "invalid_knowledge_target",
            format!("知识 {old_id} 当前状态为 {}，不能替代", old.lifecycle),
        ));
    }
    if actor.actor_type == "model" && old.verification != "unverified" {
        return Err(AppError::conflict(
            "human_verification_protected",
            "人工已核验、争议或证伪的知识不能由模型直接替代",
        ));
    }
    let new_text = new_input.text.trim();
    if new_text.is_empty() {
        return Err(AppError::bad_request(
            "empty_knowledge_text",
            "知识正文不能为空",
        ));
    }
    // Validate new evidence before any write so a failing supersede leaves the
    // old record active.
    let resolved = resolve_evidence_refs_conn(
        tx,
        problem_id,
        &new_input.evidence_refs,
        actor.strict_evidence,
    )?;
    let project_revision = current_project_revision_conn(tx, problem_id)?;
    let material_scope_json = material_scope_json_from_resolved_conn(tx, problem_id, &resolved)?;
    let matches = active_exact_matches_conn(
        tx,
        problem_id,
        &old.kind,
        new_text,
        project_revision,
        &material_scope_json,
    )?;
    if let Some((existing_id, lifecycle)) = matches.first() {
        return Err(AppError::conflict(
            "duplicate_knowledge_text",
            format!("替代后的新内容与既有知识 {existing_id}（{lifecycle}）原文冲突"),
        ));
    }
    let old_next = old.head_revision + 1;
    // New record first (so old revision can point to it), still in the same tx.
    let id = new_id("kn");
    let confidence = new_input
        .confidence
        .as_deref()
        .map(str::trim)
        .filter(|value| matches!(*value, "high" | "medium" | "low"))
        .unwrap_or("medium");
    tx.execute(
        "INSERT INTO knowledge_items(id, problem_id, kind, text, status, confidence, verify_by, created_round, updated_round, supersedes, created_at, updated_at, head_revision)
         VALUES (?1,?2,?3,?4,'active',?5,?6,?7,?7,?8,?9,?9,1)",
        params![
            id,
            problem_id,
            old.kind,
            new_text,
            confidence,
            new_input.verify_by.as_deref(),
            actor.round,
            old.id,
            now,
        ],
    )?;
    insert_knowledge_version_conn(
        tx,
        problem_id,
        &id,
        1,
        &old.kind,
        &old.nature,
        "unverified",
        "active",
        new_text,
        confidence,
        new_input.verify_by.as_deref(),
        project_revision,
        None,
        Some(&old.id),
        Some(old_next),
        None,
        None,
        actor.reason,
        actor,
        now,
    )?;
    insert_evidence_rows_conn(tx, problem_id, &id, 1, &resolved, now)?;
    update_revision_scope_and_projection_conn(
        tx,
        problem_id,
        &id,
        1,
        "active",
        new_text,
        confidence,
        new_input.verify_by.as_deref(),
        Some(&old.id),
        actor,
        now,
    )?;
    // Mark the old record superseded with a new immutable revision.
    insert_knowledge_version_conn(
        tx,
        problem_id,
        &old.id,
        old_next,
        &old.kind,
        &old.nature,
        &old.verification,
        "superseded",
        &old.text,
        &old.confidence,
        old.verify_by.as_deref(),
        old.project_revision,
        Some(old.head_revision),
        old.supersedes_knowledge_id.as_deref(),
        old.supersedes_revision,
        Some(&id),
        Some(1),
        actor.reason.or(Some("superseded")),
        actor,
        now,
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO knowledge_evidence(problem_id, knowledge_id, knowledge_revision, evidence_kind, evidence_id, source_revision, relation, material_version_id, created_at)
         SELECT problem_id, knowledge_id, ?1, evidence_kind, evidence_id, source_revision, relation, material_version_id, created_at
         FROM knowledge_evidence WHERE problem_id=?2 AND knowledge_id=?3 AND knowledge_revision=?4",
        params![old_next, problem_id, old.id, old.head_revision],
    )?;
    update_revision_scope_and_projection_conn(
        tx,
        problem_id,
        &old.id,
        old_next,
        "superseded",
        &old.text,
        &old.confidence,
        old.verify_by.as_deref(),
        old.supersedes_knowledge_id.as_deref(),
        actor,
        now,
    )?;
    let new_change = state_change_input_for_knowledge(
        actor,
        &id,
        "knowledge_added",
        Some(format!("knowledge:{}@r{}", old.id, old.head_revision)),
        Some(format!("knowledge:{id}@r1")),
        actor.reason,
        new_input.evidence_refs.clone(),
    );
    record_state_change_conn(tx, problem_id, &new_change, now)?;
    let old_change = state_change_input_for_knowledge(
        actor,
        &old.id,
        "knowledge_superseded",
        Some(format!("knowledge:{}@r{}", old.id, old.head_revision)),
        Some(format!("knowledge:{}@r{old_next}", old.id)),
        actor.reason,
        vec![format!("knowledge:{id}@r1")],
    );
    record_state_change_conn(tx, problem_id, &old_change, now)?;
    rebuild_state_projection_conn(tx, problem_id, now)?;
    Ok((
        KnowledgeMutation {
            knowledge_id: id,
            revision: 1,
            created: true,
            changed: true,
        },
        KnowledgeMutation {
            knowledge_id: old.id,
            revision: old_next,
            created: false,
            changed: true,
        },
    ))
}

/// Legacy-compatible list handling (Plan Schema v1). Legacy lists are treated
/// as add-only proposals: exact active matches reuse the identity, new text
/// creates an item, and items missing from the list are NEVER marked
/// superseded. Matching revoked history is an explicit conflict.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_knowledge_from_lists_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    facts: &[String],
    assumptions: &[String],
    excluded: &[String],
    default_refs: &[String],
    round: Option<i64>,
    run_id: Option<&str>,
    now: &str,
) -> AppResult<()> {
    let actor = KnowledgeActor::legacy(round.unwrap_or(0), run_id.unwrap_or(""), None);
    for (kind, list) in [
        ("fact", facts),
        ("assumption", assumptions),
        ("excluded", excluded),
    ] {
        for text in list {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let input = KnowledgeInput {
                text: trimmed.to_string(),
                evidence_refs: default_refs.to_vec(),
                confidence: None,
                verify_by: None,
            };
            add_knowledge_item_tx(tx, problem_id, kind, &input, "active", &actor, now)?;
        }
    }
    Ok(())
}

fn load_knowledge_items_conn(
    conn: &Connection,
    problem_id: &str,
) -> AppResult<Vec<KnowledgeItemView>> {
    let mut stmt = conn.prepare(
        "SELECT k.id, k.problem_id, k.kind, k.text, k.status, k.confidence, k.verify_by,
                k.created_round, k.updated_round, k.supersedes, k.created_at, k.updated_at,
                k.head_revision, COALESCE(r.nature, 'claim'), COALESCE(r.verification, 'unverified'),
                COALESCE(r.lifecycle, k.status), COALESCE(r.project_revision, 1),
                COALESCE(r.material_scope_json, '{\"kind\":\"unknown\"}'),
                e.evidence_kind, e.evidence_id, e.material_version_id,
                r.superseded_by_knowledge_id
         FROM knowledge_items k
         LEFT JOIN knowledge_revisions r
           ON r.problem_id = k.problem_id AND r.knowledge_id = k.id AND r.revision = k.head_revision
         LEFT JOIN knowledge_evidence e
           ON e.problem_id = k.problem_id AND e.knowledge_id = k.id AND e.knowledge_revision = k.head_revision
         WHERE k.problem_id=?1
         ORDER BY k.created_at ASC, k.rowid ASC, k.id ASC, e.evidence_kind ASC, e.evidence_id ASC",
    )?;
    let mut rows = stmt.query(params![problem_id])?;
    let mut items: Vec<KnowledgeItemView> = Vec::new();
    let mut index_by_id: HashMap<String, usize> = HashMap::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let idx = if let Some(idx) = index_by_id.get(&id).copied() {
            idx
        } else {
            let scope_json: String = row.get(17)?;
            let item = KnowledgeItemView {
                id: id.clone(),
                problem_id: row.get(1)?,
                kind: row.get(2)?,
                text: row.get(3)?,
                status: row.get(4)?,
                confidence: row.get(5)?,
                verify_by: row.get(6)?,
                evidence_refs: Vec::new(),
                created_round: row.get(7)?,
                updated_round: row.get(8)?,
                supersedes: row.get(9)?,
                superseded_by: row.get(21)?,
                created_at: row.get(10)?,
                updated_at: row.get(11)?,
                revision: row.get(12)?,
                nature: row.get(13)?,
                verification: row.get(14)?,
                lifecycle: row.get(15)?,
                project_revision: row.get(16)?,
                material_scope: serde_json::from_str(&scope_json)
                    .unwrap_or_else(|_| json!({"kind": "unknown"})),
            };
            items.push(item);
            let idx = items.len() - 1;
            index_by_id.insert(id, idx);
            idx
        };
        let evidence_kind: Option<String> = row.get(18)?;
        let evidence_id: Option<String> = row.get(19)?;
        if let (Some(kind), Some(id)) = (evidence_kind, evidence_id) {
            let material_version_id: Option<String> = row.get(20)?;
            let reference = KnowledgeEvidenceRef {
                kind,
                id,
                material_version_id,
            };
            if !items[idx].evidence_refs.contains(&reference) {
                items[idx].evidence_refs.push(reference);
            }
        }
    }
    Ok(items)
}

#[allow(dead_code)]
pub(crate) fn load_knowledge_items_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
) -> AppResult<Vec<KnowledgeItemView>> {
    load_knowledge_items_conn(tx, problem_id)
}

/// Whether one active knowledge head qualifies for the strict `facts`
/// projection: verified, current project/material scope and backed by at least
/// one resolvable observation/material `supports` evidence row.
fn strict_fact_scope_ok_conn(
    conn: &Connection,
    problem_id: &str,
    item: &KnowledgeItemView,
) -> AppResult<bool> {
    if item.verification != "verified"
        || !matches!(item.nature.as_str(), "observation" | "claim" | "conclusion")
    {
        return Ok(false);
    }
    let material_ids: Option<BTreeSet<String>> = match item
        .material_scope
        .get("kind")
        .and_then(Value::as_str)
    {
        Some("material_set") => {
            let Some(materials) = item
                .material_scope
                .get("materials")
                .and_then(Value::as_array)
            else {
                return Ok(false);
            };
            if materials.is_empty() {
                return Ok(false);
            }
            let mut ids = BTreeSet::new();
            for material in materials {
                let Some(id) = material.get("id").and_then(Value::as_str) else {
                    return Ok(false);
                };
                let row: Option<(String, i64, String)> = conn
                    .query_row(
                        "SELECT filename, version_no, sha256 FROM materials WHERE id=?1 AND problem_id=?2",
                        params![id, problem_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                let Some((filename, version_no, sha256)) = row else {
                    return Ok(false);
                };
                if material
                    .get("sha256")
                    .and_then(Value::as_str)
                    .is_some_and(|want| want != sha256)
                {
                    return Ok(false);
                }
                if material
                    .get("version_no")
                    .and_then(Value::as_i64)
                    .is_some_and(|want| want != version_no)
                {
                    return Ok(false);
                }
                let latest: i64 = conn.query_row(
                    "SELECT COALESCE(MAX(version_no),0) FROM materials WHERE problem_id=?1 AND filename=?2",
                    params![problem_id, filename],
                    |r| r.get(0),
                )?;
                if latest > version_no {
                    // A newer material version exists; old-version statements
                    // need re-verification before counting as current facts.
                    return Ok(false);
                }
                ids.insert(id.to_string());
            }
            Some(ids)
        }
        Some("project_only") => None,
        // Unknown scope cannot automatically match the current project.
        _ => return Ok(false),
    };
    let supports: i64 = conn.query_row(
        "SELECT COUNT(*) FROM knowledge_evidence e
         WHERE e.problem_id=?1 AND e.knowledge_id=?2 AND e.knowledge_revision=?3
           AND e.relation='supports' AND e.source_revision != 'unresolved'
           AND (
             (e.evidence_kind='material' AND EXISTS (SELECT 1 FROM materials m WHERE m.id=e.evidence_id AND m.problem_id=e.problem_id))
             OR (e.evidence_kind='report' AND EXISTS (SELECT 1 FROM reports r WHERE r.id=e.evidence_id AND r.problem_id=e.problem_id))
             OR (e.evidence_kind='message' AND EXISTS (SELECT 1 FROM messages msg WHERE msg.id=e.evidence_id AND msg.problem_id=e.problem_id))
             OR (e.evidence_kind='snapshot' AND EXISTS (SELECT 1 FROM snapshots s WHERE s.id=e.evidence_id AND s.problem_id=e.problem_id))
           )",
        params![problem_id, item.id, item.revision],
        |r| r.get(0),
    )?;
    if supports == 0 {
        return Ok(false);
    }
    if let Some(ids) = material_ids {
        // Supporting material evidence must stay within the declared scope.
        let mut stmt = conn.prepare(
            "SELECT DISTINCT evidence_id FROM knowledge_evidence
             WHERE problem_id=?1 AND knowledge_id=?2 AND knowledge_revision=?3
               AND relation='supports' AND evidence_kind='material' AND source_revision != 'unresolved'",
        )?;
        let rows = stmt.query_map(params![problem_id, item.id, item.revision], |r| {
            r.get::<_, String>(0)
        })?;
        for row in rows {
            if !ids.contains(&row?) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(crate) fn project_fact_state_conn(conn: &Connection, problem_id: &str) -> AppResult<FactState> {
    let project_revision = current_project_revision_conn(conn, problem_id)?;
    let items = load_knowledge_items_conn(conn, problem_id)?;
    let mut state = FactState::default();
    for item in items.into_iter().filter(|item| {
        item.lifecycle == "active"
            && item.project_revision == project_revision
            && !matches!(item.verification.as_str(), "disputed" | "refuted")
    }) {
        match item.kind.as_str() {
            "fact" => {
                let strict = strict_fact_scope_ok_conn(conn, problem_id, &item)?;
                if strict {
                    if state.facts.len() < 300 && !state.facts.contains(&item.text) {
                        state.facts.push(item.text);
                    }
                } else if state.claims.len() < 300 && !state.claims.contains(&item.text) {
                    state.claims.push(item.text);
                }
            }
            "assumption"
                if state.assumptions.len() < 300 && !state.assumptions.contains(&item.text) =>
            {
                state.assumptions.push(item.text);
            }
            "excluded" if state.excluded.len() < 300 && !state.excluded.contains(&item.text) => {
                state.excluded.push(item.text);
            }
            _ => {}
        }
    }
    Ok(state)
}

/// Rebuild the compatibility `problems.state_json` from the unified strict
/// projection. Truncation only affects the derived view, never knowledge rows.
pub(crate) fn rebuild_state_projection_conn(
    conn: &Connection,
    problem_id: &str,
    now: &str,
) -> AppResult<()> {
    let projected = project_fact_state_conn(conn, problem_id)?;
    let state = serde_json::to_string(&projected).unwrap_or_else(|_| {
        "{\"facts\":[],\"claims\":[],\"assumptions\":[],\"excluded\":[]}".into()
    });
    let _ = now;
    conn.execute(
        "UPDATE problems SET state_json=?1 WHERE id=?2",
        params![state, problem_id],
    )?;
    Ok(())
}

pub(crate) fn rebuild_state_projection_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    now: &str,
) -> AppResult<()> {
    rebuild_state_projection_conn(tx, problem_id, now)?;
    tx.execute(
        "UPDATE problems SET updated_at=?1 WHERE id=?2",
        params![now, problem_id],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Project revisions, blockers and durable history helpers
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_project_revision_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    revision: i64,
    title: &str,
    objective: &str,
    previous_revision: Option<i64>,
    actor_type: &str,
    actor_id: &str,
    reason: Option<&str>,
    now: &str,
) -> AppResult<()> {
    let previous: Option<(String, String, String, String, Option<String>)> = match previous_revision
    {
        Some(prev) => tx
            .query_row(
                "SELECT scope_json, constraints_json, acceptance_criteria_json, stop_conditions_json, flag_format
                 FROM project_revisions WHERE problem_id=?1 AND revision=?2",
                params![problem_id, prev],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?,
        None => None,
    };
    let (scope, constraints, acceptance, stop, flag_format) = previous.unwrap_or_else(|| {
        (
            "{\"kind\":\"unknown\"}".to_string(),
            "[]".to_string(),
            "[]".to_string(),
            "[]".to_string(),
            None,
        )
    });
    tx.execute(
        "INSERT INTO project_revisions(problem_id, revision, title, objective, scope_json, constraints_json, acceptance_criteria_json, stop_conditions_json, flag_format, previous_revision, created_at, actor_type, actor_id, reason)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        params![
            problem_id,
            revision,
            title,
            objective,
            scope,
            constraints,
            acceptance,
            stop,
            flag_format,
            previous_revision,
            now,
            actor_type,
            actor_id,
            reason,
        ],
    )?;
    Ok(())
}

pub(crate) fn open_blockers_conn(
    conn: &Connection,
    problem_id: &str,
) -> AppResult<Vec<(String, i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT o.entity_id, o.change_seq, COALESCE(o.reason_code,'')
         FROM state_changes o
         WHERE o.problem_id=?1 AND o.entity_type='blocker' AND o.change_type='blocker_opened'
           AND NOT EXISTS (
               SELECT 1 FROM state_changes r
               WHERE r.problem_id=o.problem_id AND r.entity_type='blocker'
                 AND r.entity_id=o.entity_id AND r.change_type='blocker_resolved'
                 AND r.change_seq > o.change_seq
           )
         ORDER BY o.change_seq ASC",
    )?;
    let rows = stmt.query_map(params![problem_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Latest still-open blocker: (reason_code, message). Used when resuming a
/// paused problem that still has an unresolved waiting condition.
pub(crate) fn latest_open_blocker_info_conn(
    conn: &Connection,
    problem_id: &str,
) -> AppResult<Option<(String, String)>> {
    let open = open_blockers_conn(conn, problem_id)?;
    let Some((blocker_id, _seq, reason_code)) = open.last().cloned() else {
        return Ok(None);
    };
    let message: Option<String> = conn
        .query_row(
            "SELECT reason FROM state_changes
             WHERE problem_id=?1 AND entity_type='blocker' AND entity_id=?2
               AND change_type='blocker_opened'
             ORDER BY change_seq DESC LIMIT 1",
            params![problem_id, blocker_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(Some((reason_code, message.unwrap_or_default())))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_blocker_opened_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    reason_code: &str,
    message: &str,
    source_ref: &str,
    actor_type: &str,
    actor_id: &str,
    component: &str,
    run_id: Option<&str>,
    change_set_id: Option<&str>,
    now: &str,
) -> AppResult<String> {
    let blocker_id = new_id("blr");
    let mut input = StateChangeInput::new(
        actor_type,
        actor_id,
        component,
        "blocker",
        &blocker_id,
        "blocker_opened",
    );
    input.after_ref = Some(source_ref.to_string());
    input.reason_code = Some(reason_code.to_string());
    input.reason = Some(message.to_string());
    input.run_id = run_id.map(str::to_string);
    input.change_set_id = change_set_id.map(str::to_string);
    record_state_change_tx(tx, problem_id, &input, now)?;
    Ok(blocker_id)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_open_blockers_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    actor_type: &str,
    actor_id: &str,
    component: &str,
    reason_code: &str,
    reason: &str,
    request_id: Option<&str>,
    change_set_id: Option<&str>,
    now: &str,
) -> AppResult<usize> {
    let open = open_blockers_conn(tx, problem_id)?;
    let mut count = 0usize;
    for (blocker_id, _seq, _code) in open {
        let mut input = StateChangeInput::new(
            actor_type,
            actor_id,
            component,
            "blocker",
            &blocker_id,
            "blocker_resolved",
        );
        input.before_ref = Some(format!("blocker:{blocker_id}"));
        input.reason_code = Some(reason_code.to_string());
        input.reason = Some(reason.to_string());
        input.request_id = request_id.map(str::to_string);
        input.change_set_id = change_set_id.map(str::to_string);
        record_state_change_tx(tx, problem_id, &input, now)?;
        count += 1;
    }
    Ok(count)
}

/// Resolve only still-open blockers whose reason code matches the condition
/// being explicitly cleared by this action. Other unresolved conditions stay
/// open and visible in the overview.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_open_blockers_for_reason_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    blocker_reason: &str,
    actor_type: &str,
    actor_id: &str,
    component: &str,
    reason_code: &str,
    reason: &str,
    request_id: Option<&str>,
    change_set_id: Option<&str>,
    now: &str,
) -> AppResult<usize> {
    let open = open_blockers_conn(tx, problem_id)?;
    let mut count = 0usize;
    for (blocker_id, _seq, code) in open {
        if code != blocker_reason {
            continue;
        }
        let mut input = StateChangeInput::new(
            actor_type,
            actor_id,
            component,
            "blocker",
            &blocker_id,
            "blocker_resolved",
        );
        input.before_ref = Some(format!("blocker:{blocker_id}"));
        input.reason_code = Some(reason_code.to_string());
        input.reason = Some(reason.to_string());
        input.request_id = request_id.map(str::to_string);
        input.change_set_id = change_set_id.map(str::to_string);
        record_state_change_tx(tx, problem_id, &input, now)?;
        count += 1;
    }
    Ok(count)
}

pub(crate) fn insert_kb_reference_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    input: &KbReferenceInput,
    now: &str,
) -> AppResult<KbReferenceView> {
    if !matches!(input.relation.as_str(), "context" | "provenance") {
        return Err(AppError::bad_request(
            "invalid_kb_relation",
            "KB 引用关系只能是 context 或 provenance",
        ));
    }
    if !matches!(
        input.applicability.as_str(),
        "unknown" | "applicable" | "not_applicable"
    ) {
        return Err(AppError::bad_request(
            "invalid_kb_applicability",
            "KB 适用性只能是 unknown、applicable 或 not_applicable",
        ));
    }
    if !matches!(
        input.record_type.as_str(),
        "returned" | "prepared" | "presented" | "cited" | "direct"
    ) {
        return Err(AppError::bad_request(
            "invalid_kb_record_type",
            "KB 引用记录类型非法",
        ));
    }
    for (value, name) in [
        (&input.catalog_id, "catalog_id"),
        (&input.kb_id, "kb_id"),
        (&input.content_sha256, "content_sha256"),
        (&input.release_id, "release_id"),
    ] {
        if value.trim().is_empty() {
            return Err(AppError::bad_request(
                "invalid_kb_reference",
                format!("KB 引用缺少字段：{name}"),
            ));
        }
    }
    if input.kb_revision < 1 && !input.legacy_unresolved {
        return Err(AppError::bad_request(
            "invalid_kb_reference",
            "kb_revision 必须大于 0",
        ));
    }
    let ref_id = input
        .ref_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| new_id("kbr"));
    if ref_id.chars().count() > 200 {
        return Err(AppError::bad_request(
            "invalid_kb_reference",
            "ref_id 过长（最多 200 字符）",
        ));
    }
    for (value, name, max_chars) in [
        (&input.catalog_id, "catalog_id", 300usize),
        (&input.kb_id, "kb_id", 500),
        (&input.content_sha256, "content_sha256", 200),
        (&input.release_id, "release_id", 200),
    ] {
        if value.chars().count() > max_chars {
            return Err(AppError::bad_request(
                "invalid_kb_reference",
                format!("KB 引用字段 {name} 过长"),
            ));
        }
    }
    if input
        .reason
        .as_deref()
        .is_some_and(|reason| reason.chars().count() > 2000)
    {
        return Err(AppError::bad_request(
            "invalid_kb_reference",
            "KB 引用 reason 过长（最多 2000 字符）",
        ));
    }
    let problem_exists: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM problems WHERE id=?1",
            params![problem_id],
            |r| r.get(0),
        )
        .optional()?;
    if problem_exists.is_none() {
        return Err(AppError::not_found("problem_not_found", "题目不存在"));
    }
    if let Some(fingerprint_id) = input.fingerprint_id.as_deref() {
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM fingerprints WHERE id=?1 AND problem_id=?2",
                params![fingerprint_id, problem_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(AppError::bad_request(
                "invalid_kb_reference",
                "KB 引用的 fingerprint_id 不属于当前题目",
            ));
        }
    }
    if let Some(run_id) = input.run_id.as_deref() {
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM decision_runs WHERE id=?1 AND problem_id=?2",
                params![run_id, problem_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(AppError::bad_request(
                "invalid_kb_reference",
                "KB 引用的 run_id 不属于当前题目",
            ));
        }
    }
    let mut display_excerpt = input.display_excerpt.clone();
    let mut truncated = input.truncated;
    if let Some(excerpt) = display_excerpt.as_mut() {
        if excerpt.chars().count() > 4000 {
            *excerpt = excerpt.chars().take(4000).collect();
            truncated = true;
        }
    }
    let display_excerpt_sha256 = input.display_excerpt_sha256.clone().or_else(|| {
        display_excerpt
            .as_deref()
            .map(|excerpt| sha256_hex(excerpt.as_bytes()))
    });
    let duplicate: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM kb_references WHERE problem_id=?1 AND ref_id=?2",
            params![problem_id, ref_id],
            |r| r.get(0),
        )
        .optional()?;
    if duplicate.is_some() {
        return Err(AppError::conflict(
            "duplicate_kb_reference",
            "相同 ref_id 的 KB 引用已存在",
        ));
    }
    let project_revision = current_project_revision_conn(tx, problem_id)?;
    tx.execute(
        "INSERT INTO kb_references(problem_id, ref_id, catalog_id, kb_id, kb_revision, content_sha256, release_id, relation, applicability, reason, project_revision, fingerprint_id, run_id, record_type, display_excerpt_sha256, truncated, legacy_unresolved, display_excerpt, created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)",
        params![
            problem_id,
            ref_id,
            input.catalog_id,
            input.kb_id,
            input.kb_revision,
            input.content_sha256,
            input.release_id,
            input.relation,
            input.applicability,
            input.reason,
            project_revision,
            input.fingerprint_id,
            input.run_id,
            input.record_type,
            display_excerpt_sha256,
            if truncated { 1 } else { 0 },
            if input.legacy_unresolved { 1 } else { 0 },
            display_excerpt,
            now,
        ],
    )?;
    Ok(KbReferenceView {
        problem_id: problem_id.to_string(),
        ref_id,
        catalog_id: input.catalog_id.clone(),
        kb_id: input.kb_id.clone(),
        kb_revision: input.kb_revision,
        content_sha256: input.content_sha256.clone(),
        release_id: input.release_id.clone(),
        relation: input.relation.clone(),
        applicability: input.applicability.clone(),
        reason: input.reason.clone(),
        project_revision,
        fingerprint_id: input.fingerprint_id.clone(),
        run_id: input.run_id.clone(),
        record_type: input.record_type.clone(),
        display_excerpt_sha256,
        truncated,
        legacy_unresolved: input.legacy_unresolved,
        display_excerpt,
        created_at: now.to_string(),
    })
}

pub(crate) fn load_project_revision_conn(
    conn: &Connection,
    problem_id: &str,
) -> AppResult<Option<ProjectRevisionView>> {
    let revision: Option<i64> = conn
        .query_row(
            "SELECT target_revision FROM problems WHERE id=?1",
            params![problem_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(revision) = revision else {
        return Ok(None);
    };
    conn.query_row(
        "SELECT problem_id, revision, title, objective, scope_json, constraints_json,
                acceptance_criteria_json, stop_conditions_json, flag_format, previous_revision,
                created_at, actor_type, actor_id, reason
         FROM project_revisions WHERE problem_id=?1 AND revision=?2",
        params![problem_id, revision],
        |r| {
            let scope_json: String = r.get(4)?;
            let constraints_json: String = r.get(5)?;
            let acceptance_json: String = r.get(6)?;
            let stop_json: String = r.get(7)?;
            Ok(ProjectRevisionView {
                problem_id: r.get(0)?,
                revision: r.get(1)?,
                title: r.get(2)?,
                objective: r.get(3)?,
                scope: serde_json::from_str(&scope_json).unwrap_or(Value::Null),
                constraints: serde_json::from_str(&constraints_json).unwrap_or_default(),
                acceptance_criteria: serde_json::from_str(&acceptance_json).unwrap_or_default(),
                stop_conditions: serde_json::from_str(&stop_json).unwrap_or_default(),
                flag_format: r.get(8)?,
                previous_revision: r.get(9)?,
                created_at: r.get(10)?,
                actor_type: r.get(11)?,
                actor_id: r.get(12)?,
                reason: r.get(13)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

// ---------------------------------------------------------------------------
// Report digests (rebuildable cache, never authoritative history)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_report_digest(
    report_id: &str,
    problem_id: &str,
    task_id: &str,
    attempt_id: &str,
    status: &str,
    summary: &str,
    known: &[String],
    unknown: &[String],
    blockers: &[Blocker],
    error: Option<&str>,
    snapshot_id: Option<&str>,
    log_path: Option<&str>,
    created_at: &str,
) -> ReportDigest {
    ReportDigest {
        report_id: report_id.to_string(),
        problem_id: problem_id.to_string(),
        task_id: task_id.to_string(),
        attempt_id: attempt_id.to_string(),
        status: status.to_string(),
        summary: summary.to_string(),
        key_findings: known.iter().take(12).cloned().collect(),
        unknown: unknown.iter().take(8).cloned().collect(),
        blockers: blockers
            .iter()
            .take(8)
            .map(|blocker| format!("{}: {}", blocker.code, blocker.message))
            .collect(),
        error: error.map(str::to_string),
        snapshot_id: snapshot_id.map(str::to_string),
        log_path: log_path.map(str::to_string),
        created_at: created_at.to_string(),
    }
}

fn insert_report_digest_tx(
    tx: &Transaction<'_>,
    digest: &ReportDigest,
    now: &str,
) -> AppResult<()> {
    tx.execute(
        "INSERT OR REPLACE INTO report_digests(report_id, problem_id, task_id, digest_json, created_at)
         VALUES (?1,?2,?3,?4,?5)",
        params![
            digest.report_id,
            digest.problem_id,
            digest.task_id,
            serde_json::to_string(digest).unwrap_or_else(|_| "{}".into()),
            now,
        ],
    )?;
    Ok(())
}

fn backfill_report_digests(conn: &Connection) -> AppResult<()> {
    type BackfillReportRow = (
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
    );
    let mut rows_data: Vec<BackfillReportRow> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT r.id, r.problem_id, r.task_id, r.attempt_id, r.status, r.summary,
                    r.known_json, r.unknown_json, r.blockers_json, r.error, r.snapshot_id,
                    r.created_at, a.log_path
             FROM reports r
             LEFT JOIN task_attempts a ON a.id = r.attempt_id
             WHERE NOT EXISTS (SELECT 1 FROM report_digests d WHERE d.report_id = r.id)",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, String>(11)?,
                r.get::<_, Option<String>>(12)?,
            ))
        })?;
        for row in rows {
            rows_data.push(row?);
        }
    }
    for (
        report_id,
        problem_id,
        task_id,
        attempt_id,
        status,
        summary,
        known_json,
        unknown_json,
        blockers_json,
        error,
        snapshot_id,
        created_at,
        log_path,
    ) in rows_data
    {
        let known: Vec<String> = serde_json::from_str(&known_json).unwrap_or_default();
        let unknown: Vec<String> = serde_json::from_str(&unknown_json).unwrap_or_default();
        let blockers: Vec<Blocker> = serde_json::from_str(&blockers_json).unwrap_or_default();
        let digest = build_report_digest(
            &report_id,
            &problem_id,
            &task_id,
            &attempt_id,
            &status,
            &summary,
            &known,
            &unknown,
            &blockers,
            error.as_deref(),
            snapshot_id.as_deref(),
            log_path.as_deref(),
            &created_at,
        );
        conn.execute(
            "INSERT OR REPLACE INTO report_digests(report_id, problem_id, task_id, digest_json, created_at)
             VALUES (?1,?2,?3,?4,?5)",
            params![
                digest.report_id,
                digest.problem_id,
                digest.task_id,
                serde_json::to_string(&digest).unwrap_or_else(|_| "{}".into()),
                digest.created_at,
            ],
        )?;
    }
    Ok(())
}

fn state_change_view_value(row: StateChangeView) -> Value {
    serde_json::to_value(row).unwrap_or(Value::Null)
}

fn build_open_blocker_views_conn(conn: &Connection, problem_id: &str) -> AppResult<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT o.entity_id, o.change_seq, COALESCE(o.reason_code,''), o.reason, o.at
         FROM state_changes o
         WHERE o.problem_id=?1 AND o.entity_type='blocker' AND o.change_type='blocker_opened'
           AND NOT EXISTS (
               SELECT 1 FROM state_changes r
               WHERE r.problem_id=o.problem_id AND r.entity_type='blocker'
                 AND r.entity_id=o.entity_id AND r.change_type='blocker_resolved'
                 AND r.change_seq > o.change_seq
           )
         ORDER BY o.change_seq ASC",
    )?;
    let rows = stmt.query_map(params![problem_id], |r| {
        Ok(json!({
            "blocker_id": r.get::<_, String>(0)?,
            "opened_change_seq": r.get::<_, i64>(1)?,
            "reason_code": r.get::<_, String>(2)?,
            "reason": r.get::<_, Option<String>>(3)?,
            "started_at": r.get::<_, String>(4)?,
        }))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn count_statuses_conn(conn: &Connection, sql: &str, problem_id: &str) -> AppResult<(u64, Value)> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params![problem_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    let mut map = serde_json::Map::new();
    let mut total: u64 = 0;
    for row in rows {
        let (status, count) = row?;
        total = total.saturating_add(count.max(0) as u64);
        map.insert(status, json!(count));
    }
    Ok((total, Value::Object(map)))
}

fn build_problem_overview_conn(conn: &Connection, problem_id: &str) -> AppResult<ProblemOverview> {
    let row: Option<(String, i64, String, Option<String>, i64)> = conn
        .query_row(
            "SELECT status, control_version, target, waiting_json, target_revision FROM problems WHERE id=?1",
            params![problem_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                ))
            },
        )
        .optional()?;
    let Some((status, control_version, target, waiting_json, project_revision)) = row else {
        return Err(AppError::not_found("problem_not_found", "题目不存在"));
    };
    let waiting: Option<WaitingReason> =
        waiting_json.and_then(|raw| serde_json::from_str(&raw).ok());
    let as_of_change_seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(change_seq),0) FROM state_changes WHERE problem_id=?1",
        params![problem_id],
        |r| r.get(0),
    )?;
    let non_migration_changes: i64 = conn.query_row(
        "SELECT COUNT(*) FROM state_changes WHERE problem_id=?1 AND change_type != 'schema_migrated'",
        params![problem_id],
        |r| r.get(0),
    )?;

    // 1. What to do: current project definition revision.
    let project = load_project_revision_conn(conn, problem_id)?;
    let what_to_do = match project {
        Some(rev) => {
            let scope_recorded = rev.scope.get("kind").and_then(Value::as_str) != Some("unknown")
                && !rev.scope.is_null();
            let mut missing = Vec::new();
            if !scope_recorded {
                missing.push("范围");
            }
            if rev.constraints.is_empty() {
                missing.push("约束");
            }
            if rev.acceptance_criteria.is_empty() {
                missing.push("验收标准");
            }
            if rev.stop_conditions.is_empty() {
                missing.push("停止条件");
            }
            if rev.flag_format.is_none() {
                missing.push("Flag 格式");
            }
            let status = if missing.is_empty() {
                "complete"
            } else {
                "partial"
            };
            CoverageView {
                status: status.to_string(),
                data: json!({
                    "revision": rev.revision,
                    "title": rev.title,
                    "objective": rev.objective,
                    "scope": if scope_recorded { rev.scope } else { Value::Null },
                    "constraints": if rev.constraints.is_empty() { Value::Null } else { json!(rev.constraints) },
                    "acceptance_criteria": if rev.acceptance_criteria.is_empty() { Value::Null } else { json!(rev.acceptance_criteria) },
                    "stop_conditions": if rev.stop_conditions.is_empty() { Value::Null } else { json!(rev.stop_conditions) },
                    "flag_format": rev.flag_format,
                    "previous_revision": rev.previous_revision,
                    "not_recorded": missing,
                }),
                note: if missing.is_empty() {
                    None
                } else {
                    Some(format!(
                        "工程定义第 {} 版未记录：{}",
                        rev.revision,
                        missing.join("、")
                    ))
                },
            }
        }
        None => CoverageView {
            status: "not_recorded".to_string(),
            data: json!({"objective": target}),
            note: Some("当前只有目标字段，其余工程定义未记录".to_string()),
        },
    };

    // 2. What was done: full task/attempt counts with explicit scope.
    let (total_tasks, tasks_by_status) = count_statuses_conn(
        conn,
        "SELECT status, COUNT(*) FROM tasks WHERE problem_id=?1 GROUP BY status ORDER BY status",
        problem_id,
    )?;
    let (total_attempts, attempts_by_status) = count_statuses_conn(
        conn,
        "SELECT status, COUNT(*) FROM task_attempts WHERE problem_id=?1 GROUP BY status ORDER BY status",
        problem_id,
    )?;
    let what_done = CoverageView {
        status: "complete".to_string(),
        data: json!({
            "scope": "all_tasks_in_store",
            "total_tasks": total_tasks,
            "total_attempts": total_attempts,
            "tasks_by_status": tasks_by_status,
            "attempts_by_status": attempts_by_status,
        }),
        note: None,
    };

    // 3. Why: recorded conclusions with their stored evidence.
    let mut conclusions: Vec<Value> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, run_id, round_no, content, facts_json, evidence_json, created_at
             FROM conclusions WHERE problem_id=?1
             ORDER BY created_at DESC, id DESC LIMIT 20",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            let facts_json: String = r.get(4)?;
            let evidence_json: String = r.get(5)?;
            Ok(json!({
                "conclusion_id": r.get::<_, String>(0)?,
                "run_id": r.get::<_, Option<String>>(1)?,
                "round_no": r.get::<_, Option<i64>>(2)?,
                "content": r.get::<_, String>(3)?,
                "facts": serde_json::from_str::<Value>(&facts_json).unwrap_or(Value::Array(Vec::new())),
                "evidence": serde_json::from_str::<Value>(&evidence_json).unwrap_or(Value::Array(Vec::new())),
                "created_at": r.get::<_, String>(6)?,
            }))
        })?;
        for row in rows {
            conclusions.push(row?);
        }
    }
    let why = if conclusions.is_empty() {
        CoverageView {
            status: "not_recorded".to_string(),
            data: json!({"conclusions": []}),
            note: Some("当时未记录决策依据".to_string()),
        }
    } else {
        CoverageView {
            status: "partial".to_string(),
            data: json!({"conclusions": conclusions, "task_rationales": Value::Null}),
            note: Some("展示已明确保存的结论与证据；逐任务理由未单独记录".to_string()),
        }
    };

    // 4. Why stopped here: current state, open blockers, last control change.
    let open_blockers = build_open_blocker_views_conn(conn, problem_id)?;
    let last_status_change: Option<Value> = conn
        .query_row(
            "SELECT id, problem_id, change_seq, change_set_id, at, actor_type, actor_id,
                    component, entity_type, entity_id, change_type, before_ref, after_ref,
                    reason_code, reason, evidence_refs_json, request_id, run_id,
                    format_version, event_seq, migration_batch
             FROM state_changes WHERE problem_id=?1 AND change_type='status_changed'
             ORDER BY change_seq DESC LIMIT 1",
            params![problem_id],
            |r| {
                let evidence_json: String = r.get(15)?;
                Ok(state_change_view_value(StateChangeView {
                    id: r.get(0)?,
                    problem_id: r.get(1)?,
                    change_seq: r.get(2)?,
                    change_set_id: r.get(3)?,
                    at: r.get(4)?,
                    actor_type: r.get(5)?,
                    actor_id: r.get(6)?,
                    component: r.get(7)?,
                    entity_type: r.get(8)?,
                    entity_id: r.get(9)?,
                    change_type: r.get(10)?,
                    before_ref: r.get(11)?,
                    after_ref: r.get(12)?,
                    reason_code: r.get(13)?,
                    reason: r.get(14)?,
                    evidence_refs: serde_json::from_str(&evidence_json).unwrap_or_default(),
                    request_id: r.get(16)?,
                    run_id: r.get(17)?,
                    format_version: r.get(18)?,
                    event_seq: r.get(19)?,
                    migration_batch: r.get(20)?,
                }))
            },
        )
        .optional()?;
    let why_stopped_here = CoverageView {
        status: if non_migration_changes > 0 {
            "complete"
        } else {
            "partial"
        }
        .to_string(),
        data: json!({
            "status": status,
            "control_version": control_version,
            "waiting_reason": waiting,
            "open_blockers": open_blockers,
            "last_status_change": last_status_change,
        }),
        note: if non_migration_changes > 0 {
            None
        } else {
            Some("旧版未记录当前状态之前的历史，原因显示为旧版未记录".to_string())
        },
    };

    // 5. What is unresolved: open blockers, pending candidates, unverified
    // assumptions and disputed/refuted knowledge (historical failures and
    // resolved blockers are NOT counted as current blockers).
    let mut pending_candidates: Vec<Value> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, value FROM candidates WHERE problem_id=?1 AND status='pending' ORDER BY first_seen_at DESC, id ASC LIMIT 50",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            Ok(json!({
                "candidate_id": r.get::<_, String>(0)?,
                "value": r.get::<_, String>(1)?,
            }))
        })?;
        for row in rows {
            pending_candidates.push(row?);
        }
    }
    let mut unverified_assumptions: Vec<Value> = Vec::new();
    let mut disputed: Vec<Value> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT k.id, r.nature, r.verification, r.text
             FROM knowledge_items k
             JOIN knowledge_revisions r ON r.problem_id=k.problem_id AND r.knowledge_id=k.id AND r.revision=k.head_revision
             WHERE k.problem_id=?1 AND r.lifecycle='active'
               AND (r.verification IN ('disputed','refuted')
                    OR (r.nature='assumption' AND r.verification='unverified'))
             ORDER BY k.created_at ASC, k.id ASC LIMIT 100",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (id, nature, verification, text) = row?;
            let entry = json!({
                "knowledge_id": id,
                "nature": nature,
                "verification": verification,
                "text": text,
            });
            if matches!(verification.as_str(), "disputed" | "refuted") {
                disputed.push(entry);
            } else {
                unverified_assumptions.push(entry);
            }
        }
    }
    let empty_open = open_blockers.is_empty()
        && pending_candidates.is_empty()
        && unverified_assumptions.is_empty()
        && disputed.is_empty();
    let open_questions = CoverageView {
        status: if non_migration_changes > 0 {
            "complete"
        } else {
            "partial"
        }
        .to_string(),
        data: json!({
            "open_blockers": open_blockers,
            "pending_candidates": pending_candidates,
            "unverified_assumptions": unverified_assumptions,
            "disputed_or_refuted": disputed,
            "resolved_blockers_excluded": true,
        }),
        note: Some(if empty_open {
            "在该范围内无未决记录".to_string()
        } else if non_migration_changes > 0 {
            "仅列出明确未解除的条件与待确认事项".to_string()
        } else {
            "旧版未记录完整历史，未决事项可能不完整".to_string()
        }),
    };

    Ok(ProblemOverview {
        problem_id: problem_id.to_string(),
        project_revision,
        as_of_change_seq,
        what_to_do,
        what_done,
        why,
        why_stopped_here,
        open_questions,
    })
}

impl Store {
    pub fn open(data_dir: &Path, event_retention: Option<usize>) -> AppResult<Arc<Self>> {
        std::fs::create_dir_all(data_dir)?;
        harden_data_dir(data_dir);
        let db_path = data_dir.join("baton.db");
        let existed = db_path.exists();
        let mut conn = Connection::open(&db_path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i64 = if existed {
            conn.pragma_query_value(None, "user_version", |r| r.get(0))?
        } else {
            0
        };
        if version > SCHEMA_VERSION {
            // A newer schema is never written by an older binary. Keep the
            // connection read-only so inspection remains possible and every
            // write path fails with an explicit version error.
            drop(conn);
            let ro = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            ro.busy_timeout(std::time::Duration::from_secs(5))?;
            ro.pragma_update(None, "foreign_keys", "ON")?;
            harden_db_files(&db_path);
            let (event_tx, _) = broadcast::channel(1024);
            return Ok(Arc::new(Self {
                conn: Mutex::new(ro),
                event_tx,
                event_retention,
                data_dir: data_dir.to_path_buf(),
                db_path,
                read_only: true,
            }));
        }
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        if version < SCHEMA_VERSION {
            // One transaction for schema, baseline copies, evidence binding,
            // strict projection rebuild and user_version. Any failure rolls the
            // whole migration back.
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if version < 1 {
                migrate_to_v1(&tx)?;
            }
            if version < 2 {
                migrate_to_v2(&tx)?;
            }
            if version < 3 {
                migrate_to_v3(&tx)?;
            }
            let fk_violations: i64 =
                tx.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                    r.get(0)
                })?;
            if fk_violations > 0 {
                return Err(AppError::internal(format!(
                    "迁移后外键完整性校验失败：{fk_violations} 项，已回滚"
                )));
            }
            tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
            tx.commit()?;
        }
        conn.pragma_update(None, "foreign_keys", "ON")?;
        harden_db_files(&db_path);
        let (event_tx, _) = broadcast::channel(1024);
        Ok(Arc::new(Self {
            conn: Mutex::new(conn),
            event_tx,
            event_retention,
            data_dir: data_dir.to_path_buf(),
            db_path,
            read_only: false,
        }))
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn subscribe(&self) -> broadcast::Receiver<()> {
        self.event_tx.subscribe()
    }

    pub fn notify(&self) {
        let _ = self.event_tx.send(());
    }

    /// Run a write transaction and wake subscribers after a successful commit.
    pub async fn with_tx<F, T>(&self, f: F) -> AppResult<T>
    where
        F: FnOnce(&Transaction<'_>) -> AppResult<T>,
    {
        if self.read_only {
            return Err(AppError::conflict(
                "schema_version_unsupported",
                format!(
                    "数据库结构版本高于当前程序支持的结构版本 {SCHEMA_VERSION}，已只读打开并拒绝写入"
                ),
            ));
        }
        let mut guard = self.conn.lock().await;
        let before = guard.total_changes();
        let tx = guard.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        let after = guard.total_changes();
        drop(guard);
        // WAL/SHM are created lazily on first writes; re-assert restricted
        // permissions after every commit instead of only at open time.
        harden_db_files(&self.db_path);
        // Read-only transactions (for example, an idle scheduler claim) must
        // not wake subscribers and cause a self-sustaining loop.
        if after > before {
            self.notify();
        }
        Ok(out)
    }

    async fn read<T, F>(&self, f: F) -> AppResult<T>
    where
        F: FnOnce(&Connection) -> AppResult<T>,
    {
        let guard = self.conn.lock().await;
        f(&guard)
    }

    // ------------------------------------------------------------------
    // Events
    // ------------------------------------------------------------------

    /// Append an event inside an existing transaction. Returns the event view.
    pub fn append_event_tx(
        tx: &Transaction<'_>,
        problem_id: &str,
        kind: &str,
        payload: Value,
        event_retention: Option<usize>,
        now: &str,
    ) -> AppResult<EventView> {
        let row: Option<(i64, i64)> = tx
            .query_row(
                "SELECT last_event_seq, min_event_seq FROM problems WHERE id = ?1",
                params![problem_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((last_seq, mut min_seq)) = row else {
            return Err(AppError::not_found("problem_not_found", "题目不存在"));
        };
        let seq = last_seq + 1;
        let event_id = format!("evt_{problem_id}_{seq}");
        tx.execute(
            "INSERT INTO events(problem_id, seq, event_id, type, payload_json, created_at) VALUES (?1,?2,?3,?4,?5,?6)",
            params![problem_id, seq, event_id, kind, payload.to_string(), now],
        )?;
        if let Some(limit) = event_retention {
            let limit = limit.max(1) as i64;
            let new_min = seq.saturating_sub(limit) + 1;
            if new_min > 1 {
                tx.execute(
                    "DELETE FROM events WHERE problem_id = ?1 AND seq < ?2",
                    params![problem_id, new_min],
                )?;
                if new_min > min_seq {
                    min_seq = new_min;
                }
            }
        }
        tx.execute(
            "UPDATE problems SET last_event_seq = ?1, min_event_seq = ?2, updated_at = ?3 WHERE id = ?4",
            params![seq, min_seq, now, problem_id],
        )?;
        Ok(EventView {
            seq,
            event_id,
            kind: kind.to_string(),
            payload,
            created_at: now.to_string(),
        })
    }

    pub async fn list_events(&self, problem_id: &str, after: i64) -> AppResult<EventsResponse> {
        let Some(record) = self.get_problem_record(problem_id).await? else {
            return Err(AppError::not_found("problem_not_found", "题目不存在"));
        };
        if after + 1 < record.min_event_seq || after > record.last_event_seq {
            return Err(
                AppError::gone("history_expired", "事件历史已过期，请重新读取题目状态")
                    .with_details(json!({
                        "last_seq": record.last_event_seq,
                        "min_seq": record.min_event_seq,
                    })),
            );
        }
        let events = self
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT seq, event_id, type, payload_json, created_at FROM events WHERE problem_id=?1 AND seq>?2 ORDER BY seq ASC",
                )?;
                let rows = stmt.query_map(params![problem_id, after], event_from_row)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            })
            .await?;
        Ok(EventsResponse {
            events,
            last_seq: record.last_event_seq,
            min_seq: record.min_event_seq,
        })
    }

    #[allow(dead_code)]
    pub fn event_bus_sender(&self) -> broadcast::Sender<()> {
        self.event_tx.clone()
    }

    // ------------------------------------------------------------------
    // Problems
    // ------------------------------------------------------------------

    pub async fn get_problem_record(&self, problem_id: &str) -> AppResult<Option<ProblemRecord>> {
        let pid = problem_id.to_string();
        self.read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT * FROM problems WHERE id=?1",
                    params![pid],
                    problem_from_row,
                )
                .optional()?;
            Ok(row)
        })
        .await
    }

    pub async fn get_problem_record_by_request(
        &self,
        request_id: &str,
    ) -> AppResult<Option<ProblemRecord>> {
        let rid = request_id.to_string();
        self.read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT * FROM problems WHERE request_id=?1",
                    params![rid],
                    problem_from_row,
                )
                .optional()?;
            Ok(row)
        })
        .await
    }

    pub async fn list_problem_records(&self) -> AppResult<Vec<ProblemRecord>> {
        self.read(|conn| {
            let mut stmt =
                conn.prepare("SELECT * FROM problems ORDER BY updated_at DESC, created_at DESC")?;
            let rows = stmt.query_map([], problem_from_row)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    /// Number of automatic model-failure retries consumed since the last
    /// successful commit or explicit human action. Persisted in `problems`
    /// so retry exhaustion still pauses for the human after a restart.
    pub async fn model_retry_count(&self, problem_id: &str) -> AppResult<i64> {
        let pid = problem_id.to_string();
        self.read(move |conn| {
            let count: Option<i64> = conn
                .query_row(
                    "SELECT model_retry_count FROM problems WHERE id=?1",
                    params![pid],
                    |r| r.get(0),
                )
                .optional()?;
            count
                .map(|value| value.max(0))
                .ok_or_else(|| AppError::not_found("problem_not_found", "题目不存在"))
        })
        .await
    }

    pub async fn list_active_problem_records(&self) -> AppResult<Vec<ProblemRecord>> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM problems WHERE status IN ('running','paused','waiting_user','stopping') ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map([], problem_from_row)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn create_problem(
        &self,
        record: &ProblemRecord,
        materials: &[NewMaterial],
    ) -> AppResult<(ProblemId, bool)> {
        let retention = self.event_retention;
        let record = record.clone();
        let materials = materials.to_vec();
        self.with_tx(move |tx| {
            if let Some(req_id) = &record.request_id {
                let existing: Option<(String, Option<String>)> = tx
                    .query_row(
                        "SELECT id, request_hash FROM problems WHERE request_id=?1",
                        params![req_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((id, hash)) = existing {
                    if hash.as_deref() == record.request_hash.as_deref() {
                        return Ok((id, true));
                    }
                    return Err(AppError::conflict(
                        "request_id_conflict",
                        "相同请求编号对应的创建内容不同，请更换 request_id",
                    ));
                }
            }
            tx.execute(
                "INSERT INTO problems(id, request_id, request_hash, title, target, target_revision, status, control_version, control_epoch, private_markers_json, budget_json, usage_json, cost_spent_usd, workflow_calls, external_calls, state_json, input_revision, decided_revision, retry_granted, created_at, updated_at, last_event_seq, min_event_seq)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,0,1)",
                params![
                    record.id,
                    record.request_id,
                    record.request_hash,
                    record.title,
                    record.target,
                    record.target_revision,
                    record.status.as_str(),
                    record.control_version,
                    record.control_epoch,
                    serde_json::to_string(&record.private_markers).unwrap_or_else(|_| "[]".into()),
                    serde_json::to_string(&record.budget).unwrap_or_else(|_| "{}".into()),
                    serde_json::to_string(&json!({
                        "prompt_tokens": record.usage.prompt_tokens,
                        "completion_tokens": record.usage.completion_tokens
                    })).unwrap_or_else(|_| "{}".into()),
                    record.usage.cost_spent_usd,
                    record.usage.workflow_calls as i64,
                    record.usage.external_calls as i64,
                    serde_json::to_string(&record.state).unwrap_or_else(|_| "{}".into()),
                    record.input_revision,
                    record.decided_revision,
                    if record.retry_granted { 1 } else { 0 },
                    record.created_at,
                    record.updated_at,
                ],
            )?;
            for mat in &materials {
                let version_no: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(version_no),0)+1 FROM materials WHERE problem_id=?1 AND filename=?2",
                    params![record.id, mat.filename],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "INSERT INTO materials(id, problem_id, upload_request_id, version_no, filename, sha256, size, kind, mime, encoding, share_allowed, probe_json, created_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
                    params![
                        mat.id,
                        record.id,
                        record.request_id,
                        version_no,
                        mat.filename,
                        mat.sha256,
                        mat.size as i64,
                        mat.kind.as_str(),
                        mat.mime,
                        mat.encoding,
                        if mat.share_allowed { 1 } else { 0 },
                        serde_json::to_string(&mat.probe).unwrap_or_else(|_| "{}".into()),
                        record.created_at,
                    ],
                )?;
            }
            let now = record.created_at.clone();
            let change_set_id = new_id("chs");
            insert_project_revision_tx(
                tx,
                &record.id,
                record.target_revision,
                &record.title,
                &record.target,
                None,
                "user",
                "local",
                Some("initial problem creation"),
                &now,
            )?;
            let mut project_change = StateChangeInput::new(
                "user",
                "local",
                "engine",
                "project",
                &record.id,
                "project_revision_created",
            );
            project_change.after_ref =
                Some(format!("project:{}@r{}", record.id, record.target_revision));
            project_change.reason_code = Some("initial".to_string());
            project_change.request_id = record.request_id.clone();
            project_change.change_set_id = Some(change_set_id.clone());
            record_state_change_tx(tx, &record.id, &project_change, &now)?;
            for mat in &materials {
                let version_no: i64 = tx.query_row(
                    "SELECT version_no FROM materials WHERE id=?1 AND problem_id=?2",
                    params![mat.id, record.id],
                    |r| r.get(0),
                )?;
                let mut material_change = StateChangeInput::new(
                    "user",
                    "local",
                    "engine",
                    "material",
                    &mat.id,
                    "material_version_created",
                );
                material_change.after_ref = Some(format!(
                    "material:{}@v{}:{}",
                    mat.id, version_no, mat.sha256
                ));
                material_change.reason_code = Some("upload".to_string());
                material_change.request_id = record.request_id.clone();
                material_change.change_set_id = Some(change_set_id.clone());
                record_state_change_tx(tx, &record.id, &material_change, &now)?;
                if mat.share_allowed {
                    let mut share_change = StateChangeInput::new(
                        "user",
                        "local",
                        "engine",
                        "material",
                        &mat.id,
                        "share_permission_changed",
                    );
                    share_change.before_ref = Some("share_allowed=false".to_string());
                    share_change.after_ref = Some("share_allowed=true".to_string());
                    share_change.reason_code = Some("explicit_upload_option".to_string());
                    share_change.request_id = record.request_id.clone();
                    share_change.change_set_id = Some(change_set_id.clone());
                    record_state_change_tx(tx, &record.id, &share_change, &now)?;
                }
            }
            Store::append_event_tx(
                tx,
                &record.id,
                "problem_created",
                json!({
                    "problem_id": record.id,
                    "title": record.title,
                    "status": record.status.as_str(),
                    "target_revision": record.target_revision,
                }),
                retention,
                &now,
            )?;
            if !materials.is_empty() {
                Store::append_event_tx(
                    tx,
                    &record.id,
                    "material_added",
                    json!({
                        "material_ids": materials.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
                        "filenames": materials.iter().map(|m| m.filename.clone()).collect::<Vec<_>>(),
                        "initial": true,
                    }),
                    retention,
                    &now,
                )?;
            }
            Ok((record.id.clone(), false))
        })
        .await
    }

    pub async fn add_materials(
        &self,
        problem_id: &str,
        request_id: &str,
        payload_hash: &str,
        materials: &[NewMaterial],
    ) -> AppResult<(Vec<MaterialId>, Vec<MaterialId>, bool)> {
        let retention = self.event_retention;
        let pid = problem_id.to_string();
        let rid = request_id.to_string();
        let hash = payload_hash.to_string();
        let materials = materials.to_vec();
        self.with_tx(move |tx| {
            if let Some((existing_pid, existing_hash)) = tx
                .query_row(
                    "SELECT problem_id, payload_hash FROM material_uploads WHERE request_id=?1",
                    params![rid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
            {
                if existing_pid == pid && existing_hash == hash {
                    return Ok((Vec::new(), Vec::new(), true));
                }
                return Err(AppError::conflict(
                    "request_id_conflict",
                    "相同请求编号对应的上传内容不同",
                ));
            }
            let status: Option<String> = tx
                .query_row("SELECT status FROM problems WHERE id=?1", params![pid], |r| r.get(0))
                .optional()?;
            let Some(status) = status else {
                return Err(AppError::not_found("problem_not_found", "题目不存在"));
            };
            if matches!(status.as_str(), "completed" | "ended") {
                return Err(AppError::conflict("problem_finished", "题目已结束，不能再补充材料"));
            }
            let now = now_rfc3339();
            let change_set_id = new_id("chs");
            let mut ids = Vec::new();
            let mut new_ids = Vec::new();
            for mat in &materials {
                let existing: Option<(String, bool)> = tx
                    .query_row(
                        "SELECT id, share_allowed FROM materials WHERE problem_id=?1 AND filename=?2 AND sha256=?3",
                        params![pid, mat.filename, mat.sha256],
                        |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
                    )
                    .optional()?;
                if let Some((existing_id, _existing_share)) = existing {
                    // Re-uploading the same file never expands share permission;
                    // widening share scope requires an explicit separate action.
                    if mat.share_allowed && !_existing_share {
                        let mut share_change = StateChangeInput::new(
                            "user",
                            "local",
                            "engine",
                            "material",
                            &existing_id,
                            "share_permission_promotion_ignored",
                        );
                        share_change.before_ref = Some("share_allowed=false".to_string());
                        share_change.after_ref = Some("share_allowed=false".to_string());
                        share_change.reason_code = Some("implicit_promotion_rejected".to_string());
                        share_change.request_id = Some(rid.clone());
                        share_change.change_set_id = Some(change_set_id.clone());
                        record_state_change_tx(tx, &pid, &share_change, &now)?;
                    }
                    if !ids.contains(&existing_id) {
                        ids.push(existing_id);
                    }
                    continue;
                }
                let version_no: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(version_no),0)+1 FROM materials WHERE problem_id=?1 AND filename=?2",
                    params![pid, mat.filename],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "INSERT INTO materials(id, problem_id, upload_request_id, version_no, filename, sha256, size, kind, mime, encoding, share_allowed, probe_json, created_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
                    params![
                        mat.id,
                        pid,
                        rid,
                        version_no,
                        mat.filename,
                        mat.sha256,
                        mat.size as i64,
                        mat.kind.as_str(),
                        mat.mime,
                        mat.encoding,
                        if mat.share_allowed { 1 } else { 0 },
                        serde_json::to_string(&mat.probe).unwrap_or_else(|_| "{}".into()),
                        now,
                    ],
                )?;
                let mut material_change = StateChangeInput::new(
                    "user",
                    "local",
                    "engine",
                    "material",
                    &mat.id,
                    "material_version_created",
                );
                material_change.after_ref = Some(format!(
                    "material:{}@v{}:{}",
                    mat.id, version_no, mat.sha256
                ));
                material_change.reason_code = Some("upload".to_string());
                material_change.request_id = Some(rid.clone());
                material_change.change_set_id = Some(change_set_id.clone());
                record_state_change_tx(tx, &pid, &material_change, &now)?;
                if mat.share_allowed {
                    let mut share_change = StateChangeInput::new(
                        "user",
                        "local",
                        "engine",
                        "material",
                        &mat.id,
                        "share_permission_changed",
                    );
                    share_change.before_ref = Some("share_allowed=false".to_string());
                    share_change.after_ref = Some("share_allowed=true".to_string());
                    share_change.reason_code = Some("explicit_upload_option".to_string());
                    share_change.request_id = Some(rid.clone());
                    share_change.change_set_id = Some(change_set_id.clone());
                    record_state_change_tx(tx, &pid, &share_change, &now)?;
                }
                ids.push(mat.id.clone());
                new_ids.push(mat.id.clone());
            }
            // Material version changes can invalidate verified facts whose
            // fixed material scope points at an older version.
            rebuild_state_projection_tx(tx, &pid, &now)?;
            tx.execute(
                "INSERT INTO material_uploads(request_id, problem_id, payload_hash, created_at) VALUES (?1,?2,?3,?4)",
                params![rid, pid, hash, now],
            )?;
            Store::append_event_tx(
                tx,
                &pid,
                "material_added",
                json!({
                    "material_ids": ids,
                    "filenames": materials.iter().map(|m| m.filename.clone()).collect::<Vec<_>>(),
                    "initial": false,
                }),
                retention,
                &now,
            )?;
            Ok((ids, new_ids, false))
        })
        .await
    }

    pub async fn add_fingerprint(&self, fp: &FingerprintView) -> AppResult<()> {
        let fp = fp.clone();
        self.with_tx(move |tx| {
            tx.execute(
                "INSERT INTO fingerprints(id, problem_id, material_id, kind, task_id, attempt_id, status, backend, candidates_json, error, query_json, created_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![
                    fp.id,
                    fp.problem_id,
                    fp.material_id,
                    fp.kind,
                    fp.task_id,
                    fp.attempt_id,
                    fp.status.as_str(),
                    fp.backend,
                    serde_json::to_string(&fp.candidates).unwrap_or_else(|_| "[]".into()),
                    fp.error,
                    Value::Null.to_string(),
                    fp.created_at,
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// Insert an automatic report fingerprint unless one already exists for
    /// the same problem + attempt. Returns `true` when a new row was written.
    pub async fn add_report_fingerprint_if_absent(&self, fp: &FingerprintView) -> AppResult<bool> {
        let fp = fp.clone();
        self.with_tx(move |tx| {
            let exists: i64 = tx.query_row(
                "SELECT COUNT(*) FROM fingerprints WHERE problem_id=?1 AND kind='report' AND attempt_id IS ?2",
                params![fp.problem_id, fp.attempt_id],
                |r| r.get(0),
            )?;
            if exists > 0 {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO fingerprints(id, problem_id, material_id, kind, task_id, attempt_id, status, backend, candidates_json, error, query_json, created_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![
                    fp.id,
                    fp.problem_id,
                    fp.material_id,
                    fp.kind,
                    fp.task_id,
                    fp.attempt_id,
                    fp.status.as_str(),
                    fp.backend,
                    serde_json::to_string(&fp.candidates).unwrap_or_else(|_| "[]".into()),
                    fp.error,
                    Value::Null.to_string(),
                    fp.created_at,
                ],
            )?;
            Ok(true)
        })
        .await
    }

    /// Record usage/cost/external calls for work performed outside a task
    /// attempt (for example initial fingerprints computed during upload).
    pub async fn record_usage(
        &self,
        problem_id: &str,
        usage: Option<&ModelUsage>,
        external_calls: u64,
    ) -> AppResult<()> {
        let pid = problem_id.to_string();
        let usage = usage.cloned();
        self.with_tx(move |tx| {
            let now = now_rfc3339();
            add_usage_tx(tx, &pid, usage.as_ref(), external_calls, &now)
        })
        .await
    }

    // ------------------------------------------------------------------
    // Snapshots
    // ------------------------------------------------------------------

    pub async fn get_snapshot(
        &self,
        problem_id: &str,
        snapshot_id: &str,
    ) -> AppResult<Option<SnapshotView>> {
        let pid = problem_id.to_string();
        let sid = snapshot_id.to_string();
        self.read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT * FROM snapshots WHERE id=?1 AND problem_id=?2",
                    params![sid, pid],
                    snapshot_from_row,
                )
                .optional()?;
            Ok(row)
        })
        .await
    }

    pub async fn list_snapshots(&self, problem_id: &str) -> AppResult<Vec<SnapshotView>> {
        let pid = problem_id.to_string();
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM snapshots WHERE problem_id=?1 ORDER BY created_at ASC, attempt_no ASC",
            )?;
            let rows = stmt.query_map(params![pid], snapshot_from_row)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn set_snapshot_status(&self, snapshot_id: &str, status: &str) -> AppResult<()> {
        let sid = snapshot_id.to_string();
        let status = status.to_string();
        self.with_tx(move |tx| {
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT problem_id, status FROM snapshots WHERE id=?1",
                    params![sid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((problem_id, old_status)) = row {
                if old_status != status {
                    let now = now_rfc3339();
                    tx.execute(
                        "UPDATE snapshots SET status=?1 WHERE id=?2",
                        params![status, sid],
                    )?;
                    let mut change = StateChangeInput::new(
                        "engine",
                        "engine",
                        "engine",
                        "snapshot",
                        &sid,
                        "snapshot_status_changed",
                    );
                    change.before_ref = Some(format!("snapshot:{sid}@{old_status}"));
                    change.after_ref = Some(format!("snapshot:{sid}@{status}"));
                    change.reason_code = Some("validity_change".to_string());
                    record_state_change_tx(tx, &problem_id, &change, &now)?;
                }
            } else {
                tx.execute(
                    "UPDATE snapshots SET status=?1 WHERE id=?2",
                    params![status, sid],
                )?;
            }
            Ok(())
        })
        .await
    }

    pub async fn list_snapshot_rows(&self) -> AppResult<Vec<(SnapshotView, String)>> {
        self.read(|conn| {
            let mut stmt = conn.prepare("SELECT * FROM snapshots ORDER BY created_at ASC")?;
            let rows = stmt.query_map([], |r| {
                let view = snapshot_from_row(r)?;
                let manifest: String = r.get("manifest_path")?;
                Ok((view, manifest))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    // ------------------------------------------------------------------
    // State loading
    // ------------------------------------------------------------------

    pub async fn load_state(
        &self,
        problem_id: &str,
        capabilities: CapabilitiesView,
    ) -> AppResult<ProblemState> {
        self.load_state_with_record(problem_id, capabilities)
            .await?
            .map(|(_record, state)| state)
            .ok_or_else(|| AppError::not_found("problem_not_found", "题目不存在"))
    }

    /// Load normalized knowledge items (with evidence references) for one problem.
    pub async fn load_knowledge_items(
        &self,
        problem_id: &str,
    ) -> AppResult<Vec<KnowledgeItemView>> {
        let pid = problem_id.to_string();
        self.read(move |conn| load_knowledge_items_conn(conn, &pid))
            .await
    }

    /// Current project definition revision (authoritative `project_revisions`).
    pub async fn load_project_revision(
        &self,
        problem_id: &str,
    ) -> AppResult<Option<ProjectRevisionView>> {
        let pid = problem_id.to_string();
        self.read(move |conn| load_project_revision_conn(conn, &pid))
            .await
    }

    /// All immutable project definition revisions for a problem, oldest first.
    pub async fn list_project_revisions(
        &self,
        problem_id: &str,
    ) -> AppResult<Vec<ProjectRevisionView>> {
        let pid = problem_id.to_string();
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT problem_id, revision, title, objective, scope_json, constraints_json,
                        acceptance_criteria_json, stop_conditions_json, flag_format, previous_revision,
                        created_at, actor_type, actor_id, reason
                 FROM project_revisions WHERE problem_id=?1 ORDER BY revision ASC",
            )?;
            let rows = stmt.query_map(params![pid], |r| {
                let scope_json: String = r.get(4)?;
                let constraints_json: String = r.get(5)?;
                let acceptance_json: String = r.get(6)?;
                let stop_json: String = r.get(7)?;
                Ok(ProjectRevisionView {
                    problem_id: r.get(0)?,
                    revision: r.get(1)?,
                    title: r.get(2)?,
                    objective: r.get(3)?,
                    scope: serde_json::from_str(&scope_json).unwrap_or(Value::Null),
                    constraints: serde_json::from_str(&constraints_json).unwrap_or_default(),
                    acceptance_criteria: serde_json::from_str(&acceptance_json).unwrap_or_default(),
                    stop_conditions: serde_json::from_str(&stop_json).unwrap_or_default(),
                    flag_format: r.get(8)?,
                    previous_revision: r.get(9)?,
                    created_at: r.get(10)?,
                    actor_type: r.get(11)?,
                    actor_id: r.get(12)?,
                    reason: r.get(13)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    /// Durable state change history, independent of prunable `events`.
    pub async fn list_state_changes(
        &self,
        problem_id: &str,
        after_seq: Option<i64>,
        limit: usize,
    ) -> AppResult<StateChangesResponse> {
        let pid = problem_id.to_string();
        let limit = limit.clamp(1, 200) as i64;
        let after = after_seq.unwrap_or(0);
        self.read(move |conn| {
            let problem_revision: Option<i64> = conn
                .query_row(
                    "SELECT target_revision FROM problems WHERE id=?1",
                    params![pid],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(project_revision) = problem_revision else {
                return Err(AppError::not_found("problem_not_found", "题目不存在"));
            };
            let as_of: i64 = conn.query_row(
                "SELECT COALESCE(MAX(change_seq),0) FROM state_changes WHERE problem_id=?1",
                params![pid],
                |r| r.get(0),
            )?;
            let total: i64 = conn.query_row(
                "SELECT COUNT(*) FROM state_changes WHERE problem_id=?1 AND change_seq>?2",
                params![pid, after],
                |r| r.get(0),
            )?;
            let mut stmt = conn.prepare(
                "SELECT id, problem_id, change_seq, change_set_id, at, actor_type, actor_id,
                        component, entity_type, entity_id, change_type, before_ref, after_ref,
                        reason_code, reason, evidence_refs_json, request_id, run_id,
                        format_version, event_seq, migration_batch
                 FROM state_changes
                 WHERE problem_id=?1 AND change_seq>?2
                 ORDER BY change_seq ASC LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![pid, after, limit], |r| {
                let evidence_json: String = r.get(15)?;
                Ok(StateChangeView {
                    id: r.get(0)?,
                    problem_id: r.get(1)?,
                    change_seq: r.get(2)?,
                    change_set_id: r.get(3)?,
                    at: r.get(4)?,
                    actor_type: r.get(5)?,
                    actor_id: r.get(6)?,
                    component: r.get(7)?,
                    entity_type: r.get(8)?,
                    entity_id: r.get(9)?,
                    change_type: r.get(10)?,
                    before_ref: r.get(11)?,
                    after_ref: r.get(12)?,
                    reason_code: r.get(13)?,
                    reason: r.get(14)?,
                    evidence_refs: serde_json::from_str(&evidence_json).unwrap_or_default(),
                    request_id: r.get(16)?,
                    run_id: r.get(17)?,
                    format_version: r.get(18)?,
                    event_seq: r.get(19)?,
                    migration_batch: r.get(20)?,
                })
            })?;
            let mut changes = Vec::new();
            for row in rows {
                changes.push(row?);
            }
            let returned = changes.len();
            Ok(StateChangesResponse {
                problem_id: pid,
                project_revision,
                as_of_change_seq: as_of,
                total,
                returned,
                truncated: (returned as i64) < total,
                changes,
            })
        })
        .await
    }

    /// Five-question read model generated in one SQLite read transaction.
    pub async fn problem_overview(&self, problem_id: &str) -> AppResult<ProblemOverview> {
        let pid = problem_id.to_string();
        self.read(move |conn| build_problem_overview_conn(conn, &pid))
            .await
    }

    /// Record a fixed KB reference for one problem. The reference pins the
    /// catalog, entry, revision, content hash and release; it is background
    /// context/provenance only.
    pub async fn record_kb_reference(
        &self,
        problem_id: &str,
        input: KbReferenceInput,
    ) -> AppResult<KbReferenceView> {
        let pid = problem_id.to_string();
        self.with_tx(move |tx| {
            let now = now_rfc3339();
            let view = insert_kb_reference_tx(tx, &pid, &input, &now)?;
            let mut change = StateChangeInput::new(
                "user",
                "local",
                "engine",
                "kb_reference",
                &view.ref_id,
                "kb_reference_recorded",
            );
            change.after_ref = Some(format!(
                "kb:{}:{}@r{}",
                view.catalog_id, view.kb_id, view.kb_revision
            ));
            change.reason_code = Some(view.record_type.clone());
            change.reason = view.reason.clone();
            change.run_id = view.run_id.clone();
            record_state_change_tx(tx, &pid, &change, &now)?;
            Ok(view)
        })
        .await
    }

    pub async fn list_kb_references(&self, problem_id: &str) -> AppResult<Vec<KbReferenceView>> {
        let pid = problem_id.to_string();
        self.read(move |conn| {
            let exists: Option<i64> = conn
                .query_row("SELECT 1 FROM problems WHERE id=?1", params![pid], |r| {
                    r.get(0)
                })
                .optional()?;
            if exists.is_none() {
                return Err(AppError::not_found("problem_not_found", "题目不存在"));
            }
            let mut stmt = conn.prepare(
                "SELECT problem_id, ref_id, catalog_id, kb_id, kb_revision, content_sha256,
                        release_id, relation, applicability, reason, project_revision,
                        fingerprint_id, run_id, record_type, display_excerpt_sha256,
                        truncated, legacy_unresolved, display_excerpt, created_at
                 FROM kb_references WHERE problem_id=?1
                 ORDER BY created_at ASC, ref_id ASC",
            )?;
            let rows = stmt.query_map(params![pid], |r| {
                Ok(KbReferenceView {
                    problem_id: r.get(0)?,
                    ref_id: r.get(1)?,
                    catalog_id: r.get(2)?,
                    kb_id: r.get(3)?,
                    kb_revision: r.get(4)?,
                    content_sha256: r.get(5)?,
                    release_id: r.get(6)?,
                    relation: r.get(7)?,
                    applicability: r.get(8)?,
                    reason: r.get(9)?,
                    project_revision: r.get(10)?,
                    fingerprint_id: r.get(11)?,
                    run_id: r.get(12)?,
                    record_type: r.get(13)?,
                    display_excerpt_sha256: r.get(14)?,
                    truncated: r.get::<_, i64>(15)? != 0,
                    legacy_unresolved: r.get::<_, i64>(16)? != 0,
                    display_excerpt: r.get(17)?,
                    created_at: r.get(18)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    /// Map legacy fingerprint candidate snapshots (no fixed KB revision) into
    /// `kb_references` as `legacy_unresolved` records with their old excerpt.
    /// Idempotent: existing deterministic ref ids are skipped.
    pub async fn import_legacy_kb_excerpts(&self, problem_id: &str) -> AppResult<usize> {
        let pid = problem_id.to_string();
        self.with_tx(move |tx| {
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM problems WHERE id=?1",
                    params![pid],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(AppError::not_found("problem_not_found", "题目不存在"));
            }
            let mut rows: Vec<(String, String)> = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT id, candidates_json FROM fingerprints WHERE problem_id=?1 ORDER BY created_at ASC, id ASC",
                )?;
                let mapped = stmt.query_map(params![pid], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                for row in mapped {
                    rows.push(row?);
                }
            }
            let now = now_rfc3339();
            let project_revision = current_project_revision_conn(tx, &pid)?;
            let mut imported = 0usize;
            for (fingerprint_id, candidates_json) in rows {
                let Ok(candidates) = serde_json::from_str::<Vec<Value>>(&candidates_json) else {
                    continue;
                };
                for candidate in candidates {
                    // New pinned candidate snapshots keep their fixed identity;
                    // only legacy candidates lacking kb_ref are mapped here.
                    if candidate.get("kb_ref").is_some() {
                        continue;
                    }
                    let Some(kb_id) = candidate
                        .get("kb_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let excerpt = candidate
                        .get("excerpt")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let title = candidate
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let seed = format!(
                        "{}|{}|{}|{}",
                        fingerprint_id,
                        kb_id,
                        title.as_deref().unwrap_or(""),
                        excerpt.as_deref().unwrap_or("")
                    );
                    let ref_id = format!("legacy_{}", &sha256_hex(seed.as_bytes())[..16]);
                    let duplicate: Option<i64> = tx
                        .query_row(
                            "SELECT 1 FROM kb_references WHERE problem_id=?1 AND ref_id=?2",
                            params![pid, ref_id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if duplicate.is_some() {
                        continue;
                    }
                    let excerpt_sha = excerpt
                        .as_deref()
                        .map(|text| sha256_hex(text.as_bytes()))
                        .unwrap_or_else(|| sha256_hex(kb_id.as_bytes()));
                    let display_excerpt = excerpt.or(title);
                    tx.execute(
                        "INSERT INTO kb_references(problem_id, ref_id, catalog_id, kb_id, kb_revision, content_sha256, release_id, relation, applicability, reason, project_revision, fingerprint_id, run_id, record_type, display_excerpt_sha256, truncated, legacy_unresolved, display_excerpt, created_at)
                         VALUES (?1,?2,'legacy_unresolved',?3,0,?4,'legacy_unresolved','context','unknown','legacy snapshot: original KB version unknown',?5,?6,NULL,'returned',?4,0,1,?7,?8)",
                        params![
                            pid,
                            ref_id,
                            kb_id,
                            excerpt_sha,
                            project_revision,
                            fingerprint_id,
                            display_excerpt,
                            now
                        ],
                    )?;
                    let mut change = StateChangeInput::new(
                        "migration",
                        "legacy_kb_import",
                        "engine",
                        "kb_reference",
                        &ref_id,
                        "kb_reference_legacy_mapped",
                    );
                    change.after_ref = Some(format!("kb:{kb_id}@legacy_unresolved"));
                    change.reason_code = Some("legacy_unresolved".to_string());
                    change.reason = Some("legacy candidate snapshot has no fixed KB revision".to_string());
                    record_state_change_tx(tx, &pid, &change, &now)?;
                    imported += 1;
                }
            }
            Ok(imported)
        })
        .await
    }

    /// Independent audit counts for returned / prepared / presented / cited KB
    /// references. Returned comes from fingerprint candidate snapshots;
    /// presented/prepared/cited come from kb_references and knowledge evidence.
    pub async fn kb_reference_audit(&self, problem_id: &str) -> AppResult<Value> {
        let pid = problem_id.to_string();
        self.read(move |conn| {
            let exists: Option<i64> = conn
                .query_row("SELECT 1 FROM problems WHERE id=?1", params![pid], |r| {
                    r.get(0)
                })
                .optional()?;
            if exists.is_none() {
                return Err(AppError::not_found("problem_not_found", "题目不存在"));
            }
            let mut returned: i64 = 0;
            let mut pinned_returned: i64 = 0;
            {
                let mut stmt =
                    conn.prepare("SELECT candidates_json FROM fingerprints WHERE problem_id=?1")?;
                let rows = stmt.query_map(params![pid], |r| r.get::<_, String>(0))?;
                for row in rows {
                    let raw = row?;
                    let candidates: Vec<Value> = serde_json::from_str(&raw).unwrap_or_default();
                    returned += candidates.len() as i64;
                    pinned_returned += candidates
                        .iter()
                        .filter(|c| c.get("kb_ref").is_some())
                        .count() as i64;
                }
            }
            let count_type = |record_type: &str| -> AppResult<i64> {
                conn.query_row(
                    "SELECT COUNT(*) FROM kb_references WHERE problem_id=?1 AND record_type=?2",
                    params![pid, record_type],
                    |r| r.get(0),
                )
                .map_err(Into::into)
            };
            let prepared = count_type("prepared")?;
            let presented = count_type("presented")?;
            // Cited = distinct existing kb_references cited by knowledge
            // evidence or conclusion evidence_json (union, not max).
            let existing_refs: BTreeSet<String> = {
                let mut stmt =
                    conn.prepare("SELECT ref_id FROM kb_references WHERE problem_id=?1")?;
                let rows = stmt.query_map(params![pid], |r| r.get::<_, String>(0))?;
                let mut out = BTreeSet::new();
                for row in rows {
                    out.insert(row?);
                }
                out
            };
            let mut cited_refs: BTreeSet<String> = BTreeSet::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT DISTINCT evidence_id FROM knowledge_evidence
                     WHERE problem_id=?1 AND evidence_kind='kb_ref'",
                )?;
                let rows = stmt.query_map(params![pid], |r| r.get::<_, String>(0))?;
                for row in rows {
                    let id = row?;
                    if existing_refs.contains(&id) {
                        cited_refs.insert(id);
                    }
                }
            }
            {
                let mut stmt =
                    conn.prepare("SELECT evidence_json FROM conclusions WHERE problem_id=?1")?;
                let rows = stmt.query_map(params![pid], |r| r.get::<_, String>(0))?;
                for row in rows {
                    let raw = row?;
                    if let Ok(items) = serde_json::from_str::<Vec<String>>(&raw) {
                        for item in items {
                            if let Some(id) = item.strip_prefix("kb_ref:") {
                                if existing_refs.contains(id) {
                                    cited_refs.insert(id.to_string());
                                }
                            }
                        }
                    }
                }
            }
            Ok(json!({
                "returned": returned,
                "pinned_returned": pinned_returned,
                "prepared": prepared,
                "presented": presented,
                "cited": cited_refs.len(),
                "coverage": "provided_records_only",
                "note": "缺日志不代表零；returned 仅统计已持久化候选快照",
            }))
        })
        .await
    }

    /// All immutable knowledge revisions for one knowledge identity.
    pub async fn list_knowledge_revisions(
        &self,
        problem_id: &str,
        knowledge_id: &str,
    ) -> AppResult<Vec<KnowledgeItemView>> {
        let pid = problem_id.to_string();
        let kid = knowledge_id.to_string();
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT k.id, k.problem_id, r.kind, r.text, r.lifecycle, r.confidence, r.verify_by,
                        k.created_round, r.round, r.supersedes_knowledge_id, r.created_at, r.created_at,
                        r.revision, r.nature, r.verification, r.lifecycle, r.project_revision,
                        r.material_scope_json, r.superseded_by_knowledge_id
                 FROM knowledge_revisions r
                 JOIN knowledge_items k ON k.problem_id=r.problem_id AND k.id=r.knowledge_id
                 WHERE r.problem_id=?1 AND r.knowledge_id=?2
                 ORDER BY r.revision ASC",
            )?;
            let rows = stmt.query_map(params![pid, kid], |row| {
                let scope_json: String = row.get(17)?;
                Ok(KnowledgeItemView {
                    id: row.get(0)?,
                    problem_id: row.get(1)?,
                    kind: row.get(2)?,
                    text: row.get(3)?,
                    status: row.get(4)?,
                    confidence: row.get(5)?,
                    verify_by: row.get(6)?,
                    evidence_refs: Vec::new(),
                    created_round: row.get(7)?,
                    updated_round: row.get(8)?,
                    supersedes: row.get(9)?,
                    superseded_by: row.get(18)?,
                    created_at: row.get(10)?,
                    updated_at: row.get(11)?,
                    revision: row.get(12)?,
                    nature: row.get(13)?,
                    verification: row.get(14)?,
                    lifecycle: row.get(15)?,
                    project_revision: row.get(16)?,
                    material_scope: serde_json::from_str(&scope_json)
                        .unwrap_or_else(|_| json!({"kind": "unknown"})),
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    /// Evidence rows bound to a specific knowledge revision.
    pub async fn list_knowledge_evidence_revision(
        &self,
        problem_id: &str,
        knowledge_id: &str,
        revision: i64,
    ) -> AppResult<Vec<Value>> {
        let pid = problem_id.to_string();
        let kid = knowledge_id.to_string();
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT evidence_kind, evidence_id, source_revision, relation, material_version_id, created_at
                 FROM knowledge_evidence
                 WHERE problem_id=?1 AND knowledge_id=?2 AND knowledge_revision=?3
                 ORDER BY evidence_kind, evidence_id, source_revision, relation",
            )?;
            let rows = stmt.query_map(params![pid, kid, revision], |r| {
                Ok(json!({
                    "kind": r.get::<_, String>(0)?,
                    "id": r.get::<_, String>(1)?,
                    "source_revision": r.get::<_, String>(2)?,
                    "relation": r.get::<_, String>(3)?,
                    "material_version_id": r.get::<_, Option<String>>(4)?,
                    "created_at": r.get::<_, String>(5)?,
                }))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    /// Load one report belonging to a problem (for read-only evidence tools).
    pub async fn get_report(
        &self,
        problem_id: &str,
        report_id: &str,
    ) -> AppResult<Option<ReportView>> {
        let pid = problem_id.to_string();
        let rid = report_id.to_string();
        self.read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT r.id, r.problem_id, r.task_id, r.attempt_id, r.status, r.summary,
                        r.known_json, r.unknown_json, r.blockers_json, r.candidates_json,
                        r.error, r.snapshot_id, r.late, r.processed_round, r.created_at,
                        t.title, a.log_path
                 FROM reports r
                 LEFT JOIN tasks t ON t.id = r.task_id
                 LEFT JOIN task_attempts a ON a.id = r.attempt_id
                 WHERE r.id=?1 AND r.problem_id=?2",
                    params![rid, pid],
                    |r| {
                        let status: String = r.get(4)?;
                        let known: String = r.get(6)?;
                        let unknown: String = r.get(7)?;
                        let blockers: String = r.get(8)?;
                        let candidates: String = r.get(9)?;
                        Ok(ReportView {
                            id: r.get(0)?,
                            problem_id: r.get(1)?,
                            task_id: r.get(2)?,
                            task_title: r.get(15)?,
                            attempt_id: r.get(3)?,
                            status: parse_report_status(&status).unwrap_or(ReportStatus::Failed),
                            summary: r.get(5)?,
                            known: serde_json::from_str(&known).unwrap_or_default(),
                            unknown: serde_json::from_str(&unknown).unwrap_or_default(),
                            blockers: serde_json::from_str(&blockers).unwrap_or_default(),
                            error: r.get(10)?,
                            snapshot_id: r.get(11)?,
                            log_path: r.get(16)?,
                            late: r.get::<_, i64>(12)? != 0,
                            processed_round: r.get(13)?,
                            candidates: serde_json::from_str(&candidates).unwrap_or_default(),
                            created_at: r.get(14)?,
                        })
                    },
                )
                .optional()?)
        })
        .await
    }

    /// Load the stored digest for one report belonging to a problem.
    pub async fn get_report_digest(
        &self,
        problem_id: &str,
        report_id: &str,
    ) -> AppResult<Option<ReportDigest>> {
        let pid = problem_id.to_string();
        let rid = report_id.to_string();
        self.read(move |conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT digest_json FROM report_digests WHERE report_id=?1 AND problem_id=?2",
                    params![rid, pid],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(raw.and_then(|text| serde_json::from_str::<ReportDigest>(&text).ok()))
        })
        .await
    }

    /// Load the latest report for one task belonging to a problem.
    pub async fn get_latest_report_for_task(
        &self,
        problem_id: &str,
        task_id: &str,
    ) -> AppResult<Option<ReportView>> {
        let pid = problem_id.to_string();
        let tid = task_id.to_string();
        self.read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT r.id, r.problem_id, r.task_id, r.attempt_id, r.status, r.summary,
                            r.known_json, r.unknown_json, r.blockers_json, r.candidates_json,
                            r.error, r.snapshot_id, r.late, r.processed_round, r.created_at,
                            t.title, a.log_path
                     FROM reports r
                     LEFT JOIN tasks t ON t.id = r.task_id
                     LEFT JOIN task_attempts a ON a.id = r.attempt_id
                     WHERE r.task_id=?1 AND r.problem_id=?2
                     ORDER BY r.created_at DESC LIMIT 1",
                    params![tid, pid],
                    |r| {
                        let status: String = r.get(4)?;
                        let known: String = r.get(6)?;
                        let unknown: String = r.get(7)?;
                        let blockers: String = r.get(8)?;
                        let candidates: String = r.get(9)?;
                        Ok(ReportView {
                            id: r.get(0)?,
                            problem_id: r.get(1)?,
                            task_id: r.get(2)?,
                            task_title: r.get(15)?,
                            attempt_id: r.get(3)?,
                            status: parse_report_status(&status).unwrap_or(ReportStatus::Failed),
                            summary: r.get(5)?,
                            known: serde_json::from_str(&known).unwrap_or_default(),
                            unknown: serde_json::from_str(&unknown).unwrap_or_default(),
                            blockers: serde_json::from_str(&blockers).unwrap_or_default(),
                            error: r.get(10)?,
                            snapshot_id: r.get(11)?,
                            log_path: r.get(16)?,
                            late: r.get::<_, i64>(12)? != 0,
                            processed_round: r.get(13)?,
                            candidates: serde_json::from_str(&candidates).unwrap_or_default(),
                            created_at: r.get(14)?,
                        })
                    },
                )
                .optional()?)
        })
        .await
    }

    /// Compact task ledger for one problem: task identity/status plus the
    /// latest report reference and summary.
    pub async fn list_task_ledger(&self, problem_id: &str) -> AppResult<Vec<Value>> {
        let pid = problem_id.to_string();
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT t.id, t.kind, t.title, t.status, t.attempt_count, t.suppressed_count,
                        t.dedupe_key, t.input_json,
                        (SELECT r.id FROM reports r WHERE r.task_id=t.id ORDER BY r.created_at DESC LIMIT 1),
                        (SELECT r.status FROM reports r WHERE r.task_id=t.id ORDER BY r.created_at DESC LIMIT 1),
                        (SELECT r.summary FROM reports r WHERE r.task_id=t.id ORDER BY r.created_at DESC LIMIT 1)
                 FROM tasks t WHERE t.problem_id=?1 ORDER BY t.created_at ASC, t.id ASC",
            )?;
            let rows = stmt.query_map(params![pid], |r| {
                let input_json: String = r.get(7)?;
                Ok(json!({
                    "task_id": r.get::<_, String>(0)?,
                    "kind": r.get::<_, String>(1)?,
                    "title": r.get::<_, String>(2)?,
                    "status": r.get::<_, String>(3)?,
                    "attempt_count": r.get::<_, i64>(4)?,
                    "suppressed_count": r.get::<_, i64>(5)?,
                    "dedupe_key": r.get::<_, String>(6)?,
                    "input": serde_json::from_str::<Value>(&input_json).unwrap_or(Value::Null),
                    "latest_report_id": r.get::<_, Option<String>>(8)?,
                    "latest_report_status": r.get::<_, Option<String>>(9)?,
                    "latest_report_summary": r.get::<_, Option<String>>(10)?,
                }))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    /// Atomically load a problem record together with its full state snapshot
    /// from one connection lock. Decision rounds use this so the captured
    /// `input_revision` always matches the reports/messages/materials in the
    /// context (no new input can slip between the two reads).
    pub async fn load_state_with_record(
        &self,
        problem_id: &str,
        capabilities: CapabilitiesView,
    ) -> AppResult<Option<(ProblemRecord, ProblemState)>> {
        let pid = problem_id.to_string();
        self.read(move |conn| {
            let record = conn
                .query_row(
                    "SELECT * FROM problems WHERE id=?1",
                    params![pid],
                    problem_from_row,
                )
                .optional()?;
            let Some(record) = record else {
                return Ok(None);
            };
            let data = load_problem_data(conn, &pid)?;
            let now = now_rfc3339();
            let budget = build_budget_view(&record, &now);
            let missing_materials = build_missing_groups(&pid, &data);
            let candidates = build_candidate_views(&pid, &data);
            let tasks = build_task_views(&data);
            let conflicts = build_conflict_views(&data);
            let sources = build_source_references(&data);
            let progress = build_progress(&data, &candidates, &tasks);
            let problem_view = ProblemView {
                id: record.id.clone(),
                title: record.title.clone(),
                target: record.target.clone(),
                target_revision: record.target_revision,
                project_revision: record.target_revision,
                status: record.status,
                control_version: record.control_version,
                control_epoch: record.control_epoch,
                waiting_reason: record.waiting.clone(),
                outcome: record.outcome,
                completion: record.completion.clone(),
                private_markers: record.private_markers.clone(),
                created_at: record.created_at.clone(),
                updated_at: record.updated_at.clone(),
            };
            let knowledge = load_knowledge_items_conn(conn, &pid)?;
            let state = ProblemState {
                problem: problem_view,
                materials: data.materials,
                fingerprints: data.fingerprints,
                tasks,
                reports: data.reports,
                candidates,
                conclusions: data.conclusions,
                messages: data.messages,
                runs: data.runs,
                snapshots: data.snapshots,
                missing_materials,
                conflicts,
                sources,
                state: FactStateView {
                    facts: record.state.facts.clone(),
                    claims: record.state.claims.clone(),
                    assumptions: record.state.assumptions.clone(),
                    excluded: record.state.excluded.clone(),
                },
                knowledge,
                usage: record.usage.clone(),
                budget,
                progress,
                capabilities: capabilities.clone(),
                last_event_seq: record.last_event_seq,
                min_event_seq: record.min_event_seq,
                server_time: now,
            };
            Ok(Some((record, state)))
        })
        .await
    }

    pub async fn list_problem_summaries(&self) -> AppResult<Vec<ProblemSummaryView>> {
        let records = self.list_problem_records().await?;
        let data = self
            .read(|conn| {
                let mut out: HashMap<String, (u64, u64, u64)> = HashMap::new();
                {
                    let mut stmt = conn.prepare("SELECT problem_id, COUNT(*) FROM tasks GROUP BY problem_id")?;
                    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
                    for row in rows {
                        let (pid, count) = row?;
                        out.entry(pid).or_default().0 = count as u64;
                    }
                }
                {
                    let mut stmt = conn.prepare(
                        "SELECT problem_id, COUNT(*) FROM candidates WHERE status='pending' GROUP BY problem_id",
                    )?;
                    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
                    for row in rows {
                        let (pid, count) = row?;
                        out.entry(pid).or_default().1 = count as u64;
                    }
                }
                {
                    let mut stmt = conn.prepare(
                        "SELECT problem_id, COUNT(*) FROM tasks WHERE status IN ('completed','failed') GROUP BY problem_id",
                    )?;
                    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
                    for row in rows {
                        let (pid, count) = row?;
                        out.entry(pid).or_default().2 = count as u64;
                    }
                }
                Ok(out)
            })
            .await?;
        let mut out = Vec::new();
        for rec in records {
            let counts = data.get(&rec.id).cloned().unwrap_or_default();
            out.push(ProblemSummaryView {
                id: rec.id.clone(),
                title: rec.title.clone(),
                target_preview: crate::util::truncate_chars(&rec.target.replace('\n', " "), 100),
                status: rec.status,
                control_version: rec.control_version,
                waiting_reason: rec.waiting.clone(),
                outcome: rec.outcome,
                task_count: counts.0,
                pending_candidates: counts.1,
                created_at: rec.created_at,
                updated_at: rec.updated_at,
            });
        }
        Ok(out)
    }

    // ------------------------------------------------------------------
    // Candidate persistence (used by Observer and candidate decisions)
    // ------------------------------------------------------------------

    pub async fn candidate_decision(
        &self,
        problem_id: &str,
        candidate_id: &str,
        action: &str,
        note: Option<&str>,
    ) -> AppResult<CandidateDecisionResult> {
        let retention = self.event_retention;
        let pid = problem_id.to_string();
        let cid = candidate_id.to_string();
        let action = action.to_string();
        let note = note.map(|s| s.to_string());
        self.with_tx(move |tx| {
            let row = tx
                .query_row(
                    "SELECT status, value, material_versions_json FROM candidates WHERE id=?1 AND problem_id=?2",
                    params![cid, pid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
                )
                .optional()?;
            let Some((old_status, _value, versions_json)) = row else {
                return Err(AppError::not_found("candidate_not_found", "候选不存在"));
            };
            let new_status = match action.as_str() {
                "confirm" => "confirmed",
                "exclude" => "excluded",
                _ => return Err(AppError::bad_request("invalid_action", "候选操作只能是 confirm 或 exclude")),
            };
            if old_status == new_status {
                return Ok(CandidateDecisionResult { candidate_id: cid, changed: false, status: new_status.to_string() });
            }
            let now = now_rfc3339();
            tx.execute(
                "UPDATE candidates SET status=?1, decided_at=?2, decision_note=?3, updated_at=?2 WHERE id=?4",
                params![new_status, now, note, cid],
            )?;
            let event_kind = if new_status == "confirmed" { "candidate_confirmed" } else { "candidate_excluded" };
            let versions: Vec<String> = serde_json::from_str(&versions_json).unwrap_or_default();
            Store::append_event_tx(
                tx,
                &pid,
                event_kind,
                json!({
                    "candidate_id": cid,
                    "status": new_status,
                    "material_versions": versions,
                    "note": note,
                }),
                retention,
                &now,
            )?;
            Ok(CandidateDecisionResult { candidate_id: cid, changed: true, status: new_status.to_string() })
        })
        .await
    }

    /// Insert or extend a candidate and record its event id. Used by Observer.
    pub async fn ingest_candidates(
        &self,
        problem_id: &str,
        detections: &[CandidateDetection],
    ) -> AppResult<Vec<CandidateIngestResult>> {
        let retention = self.event_retention;
        let pid = problem_id.to_string();
        let detections = detections.to_vec();
        self.with_tx(move |tx| {
            let problem_exists: Option<String> = tx
                .query_row("SELECT id FROM problems WHERE id=?1", params![pid], |r| r.get(0))
                .optional()?;
            if problem_exists.is_none() {
                return Err(AppError::not_found("problem_not_found", "题目不存在"));
            }
            let now = now_rfc3339();
            let mut results = Vec::new();
            for det in &detections {
                // Replay protection by stable detection event id.
                let seen: Option<String> = tx
                    .query_row(
                        "SELECT candidate_id FROM candidate_events WHERE problem_id=?1 AND event_id=?2",
                        params![pid, det.event_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(cid) = seen {
                    results.push(CandidateIngestResult {
                        event_id: det.event_id.clone(),
                        candidate_id: cid,
                        created: false,
                        merged_source: false,
                        skipped_replay: true,
                    });
                    continue;
                }
                let normalized = normalize_candidate_value(&det.value);
                if normalized.is_empty() {
                    continue;
                }
                let mut versions = det.material_version_ids.clone();
                versions.sort();
                versions.dedup();
                let key = candidate_group_key(&normalized, &versions);
                let existing: Option<(String, String, String, String)> = tx
                    .query_row(
                        "SELECT id, status, sources_json, material_versions_json FROM candidates WHERE problem_id=?1 AND candidate_key=?2",
                        params![pid, key],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?;
                let source = CandidateSource {
                    task_id: det.task_id.clone(),
                    attempt_id: det.attempt_id.clone(),
                    report_id: det.report_id.clone(),
                    log_path: det.log_path.clone(),
                    line: det.line,
                    excerpt: det.excerpt.clone(),
                    source_kind: det.source_kind.clone(),
                };
                if let Some((cid, status, sources_json, _)) = existing {
                    let mut sources: Vec<CandidateSource> =
                        serde_json::from_str(&sources_json).unwrap_or_default();
                    let before = sources.len();
                    if !sources.iter().any(|s| candidate_source_eq(s, &source)) {
                        sources.push(source);
                    }
                    let merged = sources.len() > before;
                    if merged {
                        tx.execute(
                            "UPDATE candidates SET sources_json=?1, updated_at=?2 WHERE id=?3",
                            params![serde_json::to_string(&sources).unwrap_or_else(|_| "[]".into()), now, cid],
                        )?;
                        // Excluded candidates stay excluded and never re-alert.
                        if status != "excluded" {
                            let task_ids = collect_task_ids(&sources);
                            let report_ids = collect_report_ids(&sources);
                            Store::append_event_tx(
                                tx,
                                &pid,
                                "candidate_updated",
                                json!({
                                    "candidate_id": cid,
                                    "value": det.value,
                                    "task_ids": task_ids,
                                    "report_ids": report_ids,
                                    "source_count": sources.len(),
                                }),
                                retention,
                                &now,
                            )?;
                        }
                    }
                    tx.execute(
                        "INSERT INTO candidate_events(problem_id, event_id, candidate_id, created_at) VALUES (?1,?2,?3,?4)",
                        params![pid, det.event_id, cid, now],
                    )?;
                    results.push(CandidateIngestResult {
                        event_id: det.event_id.clone(),
                        candidate_id: cid,
                        created: false,
                        merged_source: merged,
                        skipped_replay: false,
                    });
                    continue;
                }
                // New candidate.
                let cid = crate::util::new_id("cand");
                let sources = vec![source];
                tx.execute(
                    "INSERT INTO candidates(id, problem_id, candidate_key, value, normalized_value, status, material_versions_json, sources_json, first_seen_at, updated_at)
                     VALUES (?1,?2,?3,?4,?5,'pending',?6,?7,?8,?8)",
                    params![
                        cid,
                        pid,
                        key,
                        det.value.trim(),
                        normalized,
                        serde_json::to_string(&versions).unwrap_or_else(|_| "[]".into()),
                        serde_json::to_string(&sources).unwrap_or_else(|_| "[]".into()),
                        now,
                    ],
                )?;
                tx.execute(
                    "INSERT INTO candidate_events(problem_id, event_id, candidate_id, created_at) VALUES (?1,?2,?3,?4)",
                    params![pid, det.event_id, cid, now],
                )?;
                let task_ids = collect_task_ids(&sources);
                let report_ids = collect_report_ids(&sources);
                Store::append_event_tx(
                    tx,
                    &pid,
                    "candidate_detected",
                    json!({
                        "candidate_id": cid,
                        "value": det.value.trim(),
                        "material_versions": versions,
                        "task_ids": task_ids,
                        "report_ids": report_ids,
                        "log_path": det.log_path,
                        "log_line": det.line,
                        "excerpt": det.excerpt,
                    }),
                    retention,
                    &now,
                )?;
                results.push(CandidateIngestResult {
                    event_id: det.event_id.clone(),
                    candidate_id: cid,
                    created: true,
                    merged_source: false,
                    skipped_replay: false,
                });
            }
            Ok(results)
        })
        .await
    }

    /// List reports the Observer has not scanned yet.
    pub async fn list_observer_pending_reports(
        &self,
        limit: usize,
    ) -> AppResult<Vec<ObserverReportRow>> {
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT r.id, r.problem_id, r.task_id, r.attempt_id, r.status, r.summary,
                        r.known_json, r.unknown_json, r.blockers_json, r.candidates_json, r.error,
                        r.snapshot_id, r.late, r.created_at,
                        a.log_path, a.workspace_path, a.material_versions_json,
                        t.title
                 FROM reports r
                 LEFT JOIN task_attempts a ON a.id = r.attempt_id
                 LEFT JOIN tasks t ON t.id = r.task_id
                 WHERE r.observer_processed = 0
                 ORDER BY r.created_at ASC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], |r| {
                let known: String = r.get(6)?;
                let unknown: String = r.get(7)?;
                let blockers: String = r.get(8)?;
                let candidates: String = r.get(9)?;
                let material_versions: String = r.get(16)?;
                let status: String = r.get(4)?;
                Ok(ObserverReportRow {
                    report_id: r.get(0)?,
                    problem_id: r.get(1)?,
                    task_id: r.get(2)?,
                    attempt_id: r.get(3)?,
                    status,
                    summary: r.get(5)?,
                    known: serde_json::from_str(&known).unwrap_or_default(),
                    unknown: serde_json::from_str(&unknown).unwrap_or_default(),
                    blockers: serde_json::from_str(&blockers).unwrap_or_default(),
                    candidates: serde_json::from_str(&candidates).unwrap_or_default(),
                    error: r.get(10)?,
                    snapshot_id: r.get(11)?,
                    late: r.get::<_, i64>(12)? != 0,
                    created_at: r.get(13)?,
                    log_path: r.get(14)?,
                    workspace_path: r.get(15)?,
                    material_versions: serde_json::from_str(&material_versions).unwrap_or_default(),
                    task_title: r.get(17)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn mark_observer_processed(&self, report_ids: &[String]) -> AppResult<()> {
        if report_ids.is_empty() {
            return Ok(());
        }
        let ids = report_ids.to_vec();
        self.with_tx(move |tx| {
            for id in ids {
                tx.execute(
                    "UPDATE reports SET observer_processed=1 WHERE id=?1",
                    params![id],
                )?;
            }
            Ok(())
        })
        .await
    }

    pub async fn set_report_observer_processed(&self, report_id: &str) -> AppResult<()> {
        self.mark_observer_processed(&[report_id.to_string()]).await
    }

    pub async fn validate_candidate_event_refs(&self, event: &CandidateEvent) -> AppResult<()> {
        let pid = event.problem_id.clone();
        let task_id = event.task_id.clone();
        let report_id = event.report_id.clone();
        let version_ids = event.material_version_ids.clone();
        self.read(move |conn| {
            let exists: Option<String> = conn
                .query_row("SELECT id FROM problems WHERE id=?1", params![pid], |r| {
                    r.get(0)
                })
                .optional()?;
            if exists.is_none() {
                return Err(AppError::not_found("problem_not_found", "题目不存在"));
            }
            if let Some(tid) = task_id {
                let found: Option<String> = conn
                    .query_row(
                        "SELECT id FROM tasks WHERE id=?1 AND problem_id=?2",
                        params![tid, pid],
                        |r| r.get(0),
                    )
                    .optional()?;
                if found.is_none() {
                    return Err(AppError::bad_request(
                        "task_not_in_problem",
                        "候选事件引用的任务不属于该题目",
                    ));
                }
            }
            if let Some(rid) = &report_id {
                let found: Option<String> = conn
                    .query_row(
                        "SELECT id FROM reports WHERE id=?1 AND problem_id=?2",
                        params![rid, pid],
                        |r| r.get(0),
                    )
                    .optional()?;
                if found.is_none() {
                    return Err(AppError::bad_request(
                        "report_not_in_problem",
                        "候选事件引用的报告不属于该题目",
                    ));
                }
            }
            for vid in version_ids {
                let found: Option<String> = conn
                    .query_row(
                        "SELECT id FROM materials WHERE id=?1 AND problem_id=?2",
                        params![vid, pid],
                        |r| r.get(0),
                    )
                    .optional()?;
                if found.is_none() {
                    return Err(AppError::bad_request(
                        "material_not_in_problem",
                        "候选事件引用的材料不属于该题目",
                    ));
                }
            }
            Ok(())
        })
        .await
    }

    // ------------------------------------------------------------------
    // Startup / recovery helpers
    // ------------------------------------------------------------------

    pub async fn boot_recover_attempts(&self) -> AppResult<Vec<(ProblemId, AttemptId, TaskId)>> {
        let retention = self.event_retention;
        self.with_tx(move |tx| {
            let now = now_rfc3339();
            let mut rows = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT a.id, a.problem_id, a.task_id, a.attempt_no, t.current_attempt_id, p.status
                     FROM task_attempts a
                     JOIN tasks t ON t.id = a.task_id
                     JOIN problems p ON p.id = a.problem_id
                     WHERE a.status = 'running'",
                )?;
                let mapped = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                })?;
                for row in mapped {
                    rows.push(row?);
                }
            }
            for (attempt_id, problem_id, task_id, attempt_no, current_attempt, _problem_status) in &rows {
                let is_current = current_attempt.as_deref() == Some(attempt_id.as_str());
                tx.execute(
                    "UPDATE task_attempts SET status='interrupted', error=?1, finished_at=?2 WHERE id=?3",
                    params!["服务重启时运行尚未结束，已标记为中断", now, attempt_id],
                )?;
                // Create an interrupted report if none exists for this attempt.
                let report_id = format!("rep_int_{attempt_id}");
                let existing_report: Option<String> = tx
                    .query_row(
                        "SELECT id FROM reports WHERE attempt_id=?1",
                        params![attempt_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let had_report = existing_report.is_some();
                let report_id = existing_report.unwrap_or(report_id);
                if !had_report {
                    let late = if is_current { 0i64 } else { 1i64 };
                    let processed_round: Option<i64> = if late == 1 { Some(-1) } else { None };
                    tx.execute(
                        "INSERT INTO reports(id, problem_id, task_id, attempt_id, status, summary, error, late, processed_round, observer_processed, created_at)
                         VALUES (?1,?2,?3,?4,'interrupted','服务重启，运行被中断；最后有效快照保留用于恢复。',?5,?6,?7,1,?8)",
                        params![
                            report_id,
                            problem_id,
                            task_id,
                            attempt_id,
                            "服务重启时运行尚未结束，已标记为中断",
                            late,
                            processed_round,
                            now,
                        ],
                    )?;
                }
                tx.execute(
                    "UPDATE task_attempts SET report_id=?1 WHERE id=?2",
                    params![report_id, attempt_id],
                )?;
                if is_current {
                    tx.execute(
                        "UPDATE tasks SET status='interrupted', updated_at=?1 WHERE id=?2",
                        params![now, task_id],
                    )?;
                }
                Store::append_event_tx(
                    tx,
                    problem_id,
                    "task_interrupted",
                    json!({
                        "task_id": task_id,
                        "attempt_id": attempt_id,
                        "attempt_no": attempt_no,
                        "report_id": report_id,
                        "late": !is_current,
                        "message": "服务重启时运行被标记为中断，可从最后有效快照恢复",
                    }),
                    retention,
                    &now,
                )?;
            }
            // Mark in-flight decision runs as interrupted.
            let run_rows: Vec<(String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, problem_id FROM decision_runs WHERE status='running'",
                )?;
                let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                let mut out = Vec::new();
                for row in mapped {
                    out.push(row?);
                }
                out
            };
            for (run_id, problem_id) in run_rows {
                tx.execute(
                    "UPDATE decision_runs SET status='interrupted', error_code='interrupted', error_message='服务重启时决策尚未提交', finished_at=?1 WHERE id=?2",
                    params![now, run_id],
                )?;
                Store::append_event_tx(
                    tx,
                    &problem_id,
                    "run_interrupted",
                    json!({"run_id": run_id, "message": "服务重启时决策尚未提交，已保留待处理报告"}),
                    retention,
                    &now,
                )?;
            }
            // Stopping problems with no running attempts become stopped.
            let stopping: Vec<(String, i64)> = {
                let mut stmt = tx.prepare(
                    "SELECT p.id, p.control_version FROM problems p
                     WHERE p.status='stopping'
                       AND NOT EXISTS (SELECT 1 FROM task_attempts a WHERE a.problem_id=p.id AND a.status='running')",
                )?;
                let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                let mut out = Vec::new();
                for row in mapped {
                    out.push(row?);
                }
                out
            };
            for (pid, version) in stopping {
                let change_set_id = new_id("chs");
                tx.execute(
                    "UPDATE problems SET status='stopped', control_version=?1, waiting_json=NULL, updated_at=?2 WHERE id=?3 AND status='stopping'",
                    params![version + 1, now, pid],
                )?;
                resolve_open_blockers_tx(
                    tx,
                    &pid,
                    "engine",
                    "engine",
                    "engine",
                    "stopped_after_recovery",
                    "启动恢复完成停止状态，解除旧的等待条件",
                    None,
                    Some(&change_set_id),
                    &now,
                )?;
                let mut status_change = StateChangeInput::new(
                    "engine",
                    "engine",
                    "engine",
                    "problem",
                    &pid,
                    "status_changed",
                );
                status_change.before_ref = Some("status:stopping".to_string());
                status_change.after_ref = Some(format!("status:stopped@v{}", version + 1));
                status_change.reason_code = Some("stopped_after_recovery".to_string());
                status_change.change_set_id = Some(change_set_id.clone());
                record_state_change_tx(tx, &pid, &status_change, &now)?;
                Store::append_event_tx(
                    tx,
                    &pid,
                    "control_changed",
                    json!({"action": "stopped_after_recovery", "status": "stopped", "control_version": version + 1}),
                    retention,
                    &now,
                )?;
            }
            Ok(rows
                .into_iter()
                .map(|(attempt_id, problem_id, task_id, _, _, _)| (problem_id, attempt_id, task_id))
                .collect())
        })
        .await
    }

    pub fn event_retention(&self) -> Option<usize> {
        self.event_retention
    }

    pub fn blob_path(&self, sha256: &str) -> PathBuf {
        self.data_dir.join("blobs").join(sha256)
    }

    pub fn attempt_abs_dir(&self, workspace_path: &str) -> PathBuf {
        // workspace_path is relative to data_dir, e.g.
        // problems/<pid>/attempts/<aid>/workspace
        self.data_dir.join(workspace_path)
    }

    // ------------------------------------------------------------------
    // Executor: claim, context, finalize
    // ------------------------------------------------------------------

    /// Atomically claim the next queued current attempt while respecting the
    /// global worker limit.
    pub async fn claim_next_attempt(&self, limit: usize) -> AppResult<Option<ClaimedAttempt>> {
        self.claim_next_attempt_excluding(limit, &[]).await
    }

    /// Like [`Self::claim_next_attempt`], but skips attempts belonging to the
    /// supplied problems (used while a budget/time limit is being enforced).
    pub async fn claim_next_attempt_excluding(
        &self,
        limit: usize,
        exclude_problems: &[String],
    ) -> AppResult<Option<ClaimedAttempt>> {
        let retention = self.event_retention;
        let exclude = exclude_problems.to_vec();
        self.with_tx(move |tx| {
            let running: i64 = tx.query_row(
                "SELECT COUNT(*) FROM task_attempts WHERE status='running'",
                [],
                |r| r.get(0),
            )?;
            if running >= limit as i64 {
                return Ok(None);
            }
            let candidates: Vec<ClaimedAttemptRow> = {
                let mut stmt = tx.prepare(
                    "SELECT a.id, a.task_id, a.problem_id, a.attempt_no, a.workspace_path, a.log_path, a.restored_from_snapshot_id, a.cancel_requested
                     FROM task_attempts a
                     JOIN tasks t ON t.id = a.task_id
                     JOIN problems p ON p.id = a.problem_id
                     WHERE a.status='queued' AND t.current_attempt_id = a.id AND p.status='running'
                     ORDER BY a.created_at ASC, a.attempt_no ASC
                     LIMIT 200",
                )?;
                let mut out = Vec::new();
                let mapped = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, i64>(7)? != 0,
                    ))
                })?;
                for row in mapped {
                    out.push(row?);
                }
                out
            };
            // Claim and budget check happen in the same transaction: a round
            // commit that just reached a cost/time limit can create queued
            // attempts, and those must not be started after the limit.
            let mut selected = None;
            for candidate in candidates {
                if exclude.contains(&candidate.2) {
                    continue;
                }
                if problem_limit_reached_tx(tx, &candidate.2)? {
                    continue;
                }
                selected = Some(candidate);
                break;
            }
            let Some((
                attempt_id,
                task_id,
                problem_id,
                attempt_no,
                workspace_path,
                log_path,
                restored_from_snapshot_id,
                cancel_requested,
            )) = selected
            else {
                return Ok(None);
            };
            let now = now_rfc3339();
            if cancel_requested {
                // A stop raced with dispatch: do not start this attempt.
                tx.execute(
                    "UPDATE task_attempts SET status='cancelled', error=?1, finished_at=?2 WHERE id=?3",
                    params!["停止请求已生效，任务未启动", now, attempt_id],
                )?;
                let report_id = format!("rep_cancel_{attempt_id}");
                let existing: Option<String> = tx
                    .query_row(
                        "SELECT id FROM reports WHERE attempt_id=?1",
                        params![attempt_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if existing.is_none() {
                    tx.execute(
                        "INSERT INTO reports(id, problem_id, task_id, attempt_id, status, summary, error, late, processed_round, observer_processed, created_at)
                         VALUES (?1,?2,?3,?4,'cancelled','停止请求已生效，任务未启动。','停止请求已生效，任务未启动',0,0,1,?5)",
                        params![report_id, problem_id, task_id, attempt_id, now],
                    )?;
                    tx.execute(
                        "UPDATE task_attempts SET report_id=?1 WHERE id=?2",
                        params![report_id, attempt_id],
                    )?;
                }
                let is_current: Option<String> = tx
                    .query_row(
                        "SELECT current_attempt_id FROM tasks WHERE id=?1",
                        params![task_id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                if is_current.as_deref() == Some(attempt_id.as_str()) {
                    tx.execute(
                        "UPDATE tasks SET status='cancelled', updated_at=?1 WHERE id=?2",
                        params![now, task_id],
                    )?;
                }
                Store::append_event_tx(
                    tx,
                    &problem_id,
                    "task_cancelled",
                    json!({"task_id": task_id, "attempt_id": attempt_id, "reason": "停止请求已生效"}),
                    retention,
                    &now,
                )?;
                return Ok(None);
            }
            tx.execute(
                "UPDATE task_attempts SET status='running', started_at=?1, error=NULL WHERE id=?2",
                params![now, attempt_id],
            )?;
            tx.execute(
                "UPDATE tasks SET status='running', updated_at=?1 WHERE id=?2",
                params![now, task_id],
            )?;
            Store::append_event_tx(
                tx,
                &problem_id,
                "task_started",
                json!({
                    "task_id": task_id,
                    "attempt_id": attempt_id,
                    "attempt_no": attempt_no,
                    "restored": restored_from_snapshot_id.is_some(),
                }),
                retention,
                &now,
            )?;
            Ok(Some(ClaimedAttempt {
                problem_id,
                task_id,
                attempt_id,
                attempt_no,
                workspace_path,
                log_path,
            }))
        })
        .await
    }

    /// Persist the material versions actually used by an attempt. Called by
    /// the executor after resolving requirements so Observer candidate grouping
    /// records the correct material versions.
    pub async fn set_attempt_material_versions(
        &self,
        attempt_id: &str,
        material_versions: &[String],
    ) -> AppResult<()> {
        let aid = attempt_id.to_string();
        let versions = serde_json::to_string(material_versions).unwrap_or_else(|_| "[]".into());
        self.with_tx(move |tx| {
            tx.execute(
                "UPDATE task_attempts SET material_versions_json=?1 WHERE id=?2",
                params![versions, aid],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn load_attempt_context(
        &self,
        problem_id: &str,
        task_id: &str,
        attempt_id: &str,
        global_markers: &[String],
    ) -> AppResult<AttemptExecutionContext> {
        let problem = self
            .get_problem_record(problem_id)
            .await?
            .ok_or_else(|| AppError::not_found("problem_not_found", "题目不存在"))?;
        let pid = problem_id.to_string();
        let tid = task_id.to_string();
        let aid = attempt_id.to_string();
        let (task, attempt, materials) = self
            .read(move |conn| {
                let task = conn
                    .query_row(
                        "SELECT id, problem_id, kind, title, input_json, requirements_json, status, current_attempt_id, attempt_count
                         FROM tasks WHERE id=?1 AND problem_id=?2",
                        params![tid, pid],
                        |r| {
                            let kind: String = r.get(2)?;
                            let input: String = r.get(4)?;
                            let requirements: String = r.get(5)?;
                            let status: String = r.get(6)?;
                            Ok(ExecutionTask {
                                id: r.get(0)?,
                                problem_id: r.get(1)?,
                                kind: parse_task_kind(&kind).unwrap_or(TaskKind::Inspect),
                                title: r.get(3)?,
                                input: serde_json::from_str(&input).unwrap_or(Value::Null),
                                requirements: serde_json::from_str(&requirements).unwrap_or_default(),
                                status: parse_task_status(&status).unwrap_or(TaskStatus::Interrupted),
                                current_attempt_id: r.get(7)?,
                                attempt_count: r.get(8)?,
                            })
                        },
                    )
                    .optional()?
                    .ok_or_else(|| AppError::not_found("task_not_found", "任务不存在"))?;
                let attempt = conn
                    .query_row(
                        "SELECT id, task_id, problem_id, attempt_no, status, workspace_path, log_path, snapshot_id, report_id, restored_from_snapshot_id, material_versions_json, cancel_requested, error, started_at, finished_at, created_at
                         FROM task_attempts WHERE id=?1 AND task_id=?2 AND problem_id=?3",
                        params![aid, tid, pid],
                        |r| {
                            let status: String = r.get(4)?;
                            let versions: String = r.get(10)?;
                            Ok(ExecutionAttempt {
                                id: r.get(0)?,
                                task_id: r.get(1)?,
                                problem_id: r.get(2)?,
                                attempt_no: r.get(3)?,
                                status: parse_attempt_status(&status).unwrap_or(AttemptStatus::Interrupted),
                                workspace_path: r.get(5)?,
                                log_path: r.get(6)?,
                                snapshot_id: r.get(7)?,
                                report_id: r.get(8)?,
                                restored_from_snapshot_id: r.get(9)?,
                                material_versions: serde_json::from_str(&versions).unwrap_or_default(),
                                cancel_requested: r.get::<_, i64>(11)? != 0,
                                error: r.get(12)?,
                                started_at: r.get(13)?,
                                finished_at: r.get(14)?,
                                created_at: r.get(15)?,
                            })
                        },
                    )
                    .optional()?
                    .ok_or_else(|| AppError::not_found("attempt_not_found", "运行记录不存在"))?;
                let mut stmt = conn.prepare(
                    "SELECT id, problem_id, version_no, filename, sha256, size, kind, mime, encoding, share_allowed, probe_json, created_at
                     FROM materials WHERE problem_id=?1 ORDER BY created_at ASC, version_no ASC",
                )?;
                let rows = stmt.query_map(params![pid], material_from_row)?;
                let mut materials = Vec::new();
                for row in rows {
                    materials.push(row?);
                }
                Ok((task, attempt, materials))
            })
            .await?;
        let policy = problem.policy(global_markers);
        Ok(AttemptExecutionContext {
            problem,
            task,
            attempt,
            materials,
            policy,
        })
    }

    pub async fn coordinator_snapshot(
        &self,
        problem_id: &str,
    ) -> AppResult<Option<CoordinatorSnapshot>> {
        let pid = problem_id.to_string();
        self.read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT status, input_revision, decided_revision, retry_granted, target_revision, control_version, control_epoch, model_retry_count
                     FROM problems WHERE id=?1",
                    params![pid],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, i64>(3)? != 0,
                            r.get::<_, i64>(4)?,
                            r.get::<_, i64>(5)?,
                            r.get::<_, i64>(6)?,
                            r.get::<_, i64>(7)?,
                        ))
                    },
                )
                .optional()?;
            let Some((status_s, input_revision, decided_revision, retry_granted, target_revision, control_version, control_epoch, model_retry_count)) = row else {
                return Ok(None);
            };
            let mut pending_reports = Vec::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT id, status FROM reports WHERE problem_id=?1 AND processed_round IS NULL AND late=0 ORDER BY created_at ASC",
                )?;
                let rows = stmt.query_map(params![pid], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (id, status) = row?;
                    pending_reports.push((id, parse_report_status(&status).unwrap_or(ReportStatus::Failed)));
                }
            }
            let pending_message_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE problem_id=?1 AND processed_round IS NULL",
                params![pid],
                |r| r.get(0),
            )?;
            let running_attempts: i64 = conn.query_row(
                "SELECT COUNT(*) FROM task_attempts WHERE problem_id=?1 AND status='running'",
                params![pid],
                |r| r.get(0),
            )?;
            let queued_current_attempts: i64 = conn.query_row(
                "SELECT COUNT(*) FROM task_attempts a JOIN tasks t ON t.id=a.task_id WHERE a.problem_id=?1 AND a.status='queued' AND t.current_attempt_id=a.id",
                params![pid],
                |r| r.get(0),
            )?;
            let waiting_material_tasks: i64 = conn.query_row(
                "SELECT COUNT(*) FROM tasks WHERE problem_id=?1 AND status='waiting_material'",
                params![pid],
                |r| r.get(0),
            )?;
            let round_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM decision_runs WHERE problem_id=?1",
                params![pid],
                |r| r.get(0),
            )?;
            let latest_plan: Option<String> = conn
                .query_row(
                    "SELECT plan_json FROM decision_runs WHERE problem_id=?1 AND status='committed' ORDER BY round_no DESC LIMIT 1",
                    params![pid],
                    |r| r.get(0),
                )
                .optional()?;
            let latest_plan_waiting = latest_plan
                .and_then(|s| serde_json::from_str::<PlanOutput>(&s).ok())
                .and_then(|p| p.waiting);
            Ok(Some(CoordinatorSnapshot {
                status: parse_problem_status(&status_s).unwrap_or(ProblemStatus::WaitingUser),
                input_revision,
                decided_revision,
                retry_granted,
                model_retry_count: model_retry_count.max(0),
                target_revision,
                control_version,
                control_epoch,
                pending_reports,
                pending_message_count,
                running_attempts,
                queued_current_attempts,
                waiting_material_tasks,
                round_count,
                latest_plan_waiting,
            }))
        })
        .await
    }

    pub async fn list_running_attempt_ids(&self, problem_id: &str) -> AppResult<Vec<String>> {
        let pid = problem_id.to_string();
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id FROM task_attempts WHERE problem_id=?1 AND status='running' ORDER BY created_at ASC",
            )?;
            let rows = stmt.query_map(params![pid], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn count_running_attempts(&self) -> AppResult<usize> {
        self.read(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM task_attempts WHERE status='running'",
                [],
                |r| r.get(0),
            )?;
            Ok(count.max(0) as usize)
        })
        .await
    }

    /// Finalize one attempt, publish its snapshot index and report atomically.
    pub async fn finalize_attempt(&self, fin: AttemptFinalization) -> AppResult<FinalizeResult> {
        let retention = self.event_retention;
        self.with_tx(move |tx| finalize_attempt_tx(tx, fin, retention))
            .await
    }

    pub async fn revert_attempt_to_queued_for_restart(&self, problem_id: &str) -> AppResult<usize> {
        // Used only by startup recovery if a queued attempt belongs to a
        // problem that is now stopped/finished.
        let retention = self.event_retention;
        let pid = problem_id.to_string();
        self.with_tx(move |tx| {
            let now = now_rfc3339();
            let mut ids = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT a.id, a.task_id FROM task_attempts a JOIN tasks t ON t.id=a.task_id
                     WHERE a.problem_id=?1 AND a.status='queued' AND t.current_attempt_id=a.id
                       AND EXISTS (SELECT 1 FROM problems p WHERE p.id=a.problem_id AND p.status IN ('stopping','stopped','completed','ended'))",
                )?;
                let rows = stmt.query_map(params![pid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                for row in rows {
                    ids.push(row?);
                }
            }
            for (attempt_id, task_id) in &ids {
                tx.execute(
                    "UPDATE task_attempts SET status='cancelled', error=?1, finished_at=?2 WHERE id=?3",
                    params!["题目已停止，排队任务已取消", now, attempt_id],
                )?;
                let report_id = format!("rep_cancel_{attempt_id}");
                let existing: Option<String> = tx
                    .query_row("SELECT id FROM reports WHERE attempt_id=?1", params![attempt_id], |r| r.get(0))
                    .optional()?;
                if existing.is_none() {
                    tx.execute(
                        "INSERT INTO reports(id, problem_id, task_id, attempt_id, status, summary, error, late, processed_round, observer_processed, created_at)
                         VALUES (?1,?2,?3,?4,'cancelled','题目已停止，排队任务已取消。',?5,0,0,1,?6)",
                        params![report_id, pid, task_id, attempt_id, "题目已停止，排队任务已取消", now],
                    )?;
                    tx.execute("UPDATE task_attempts SET report_id=?1 WHERE id=?2", params![report_id, attempt_id])?;
                }
                tx.execute("UPDATE tasks SET status='cancelled', updated_at=?1 WHERE id=?2", params![now, task_id])?;
                Store::append_event_tx(
                    tx,
                    &pid,
                    "task_cancelled",
                    json!({"task_id": task_id, "attempt_id": attempt_id, "reason": "题目已停止"}),
                    retention,
                    &now,
                )?;
            }
            Ok(ids.len())
        })
        .await
    }
}

// ---------------------------------------------------------------------------
// Row conversion helpers
// ---------------------------------------------------------------------------

fn event_from_row(r: &Row<'_>) -> rusqlite::Result<EventView> {
    let payload: String = r.get(3)?;
    Ok(EventView {
        seq: r.get(0)?,
        event_id: r.get(1)?,
        kind: r.get(2)?,
        payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
        created_at: r.get(4)?,
    })
}

fn snapshot_from_row(r: &Row<'_>) -> rusqlite::Result<SnapshotView> {
    let status: String = r.get("status")?;
    let material_versions: String = r.get("material_versions_json")?;
    Ok(SnapshotView {
        id: r.get("id")?,
        problem_id: r.get("problem_id")?,
        task_id: r.get("task_id")?,
        attempt_id: r.get("attempt_id")?,
        attempt_no: r.get("attempt_no")?,
        recoverable: status == "ready",
        status,
        file_count: r.get("file_count")?,
        total_bytes: r.get("total_bytes")?,
        material_versions: serde_json::from_str(&material_versions).unwrap_or_default(),
        manifest_path: r.get("manifest_path")?,
        created_at: r.get("created_at")?,
    })
}

fn problem_from_row(r: &Row<'_>) -> rusqlite::Result<ProblemRecord> {
    let waiting_json: Option<String> = r.get("waiting_json")?;
    let outcome: Option<String> = r.get("outcome")?;
    let completion_json: Option<String> = r.get("completion_json")?;
    let private_markers_json: String = r.get("private_markers_json")?;
    let budget_json: String = r.get("budget_json")?;
    let usage_json: String = r.get("usage_json")?;
    let state_json: String = r.get("state_json")?;
    let status_str: String = r.get("status")?;
    let created_at: String = r.get("created_at")?;
    let mut budget: BudgetState = serde_json::from_str(&budget_json).unwrap_or(BudgetState {
        max_cost_usd: None,
        max_wall_seconds: None,
        window_started_at: created_at.clone(),
    });
    if budget.window_started_at.is_empty() {
        budget.window_started_at = created_at.clone();
    }
    let tokens: Value = serde_json::from_str(&usage_json).unwrap_or(Value::Null);
    let usage = UsageView {
        workflow_calls: r.get::<_, i64>("workflow_calls")?.max(0) as u64,
        external_calls: r.get::<_, i64>("external_calls")?.max(0) as u64,
        prompt_tokens: tokens
            .get("prompt_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        completion_tokens: tokens
            .get("completion_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        cost_spent_usd: r.get::<_, f64>("cost_spent_usd")?,
    };
    let status = parse_problem_status(&status_str).unwrap_or(ProblemStatus::WaitingUser);
    Ok(ProblemRecord {
        id: r.get("id")?,
        request_id: r.get("request_id")?,
        request_hash: r.get("request_hash")?,
        title: r.get("title")?,
        target: r.get("target")?,
        target_revision: r.get("target_revision")?,
        status,
        control_version: r.get("control_version")?,
        control_epoch: r.get("control_epoch")?,
        waiting: waiting_json.and_then(|s| serde_json::from_str::<WaitingReason>(&s).ok()),
        outcome: outcome.as_deref().and_then(parse_outcome),
        completion: completion_json.and_then(|s| serde_json::from_str(&s).ok()),
        private_markers: serde_json::from_str(&private_markers_json).unwrap_or_default(),
        budget,
        usage,
        state: serde_json::from_str(&state_json).unwrap_or_default(),
        input_revision: r.get("input_revision")?,
        decided_revision: r.get("decided_revision")?,
        retry_granted: r.get::<_, i64>("retry_granted")? != 0,
        created_at,
        updated_at: r.get("updated_at")?,
        last_event_seq: r.get("last_event_seq")?,
        min_event_seq: r.get("min_event_seq")?,
    })
}

pub fn parse_problem_status(s: &str) -> Option<ProblemStatus> {
    Some(match s {
        "running" => ProblemStatus::Running,
        "paused" => ProblemStatus::Paused,
        "stopping" => ProblemStatus::Stopping,
        "stopped" => ProblemStatus::Stopped,
        "waiting_user" => ProblemStatus::WaitingUser,
        "completed" => ProblemStatus::Completed,
        "ended" => ProblemStatus::Ended,
        _ => return None,
    })
}

pub fn parse_outcome(s: &str) -> Option<Outcome> {
    match s {
        "solved" => Some(Outcome::Solved),
        "ended" => Some(Outcome::Ended),
        _ => None,
    }
}

pub fn parse_task_status(s: &str) -> Option<TaskStatus> {
    Some(match s {
        "queued" => TaskStatus::Queued,
        "running" => TaskStatus::Running,
        "completed" => TaskStatus::Completed,
        "failed" => TaskStatus::Failed,
        "waiting_material" => TaskStatus::WaitingMaterial,
        "cancelled" => TaskStatus::Cancelled,
        "interrupted" => TaskStatus::Interrupted,
        _ => return None,
    })
}

pub fn parse_attempt_status(s: &str) -> Option<AttemptStatus> {
    Some(match s {
        "queued" => AttemptStatus::Queued,
        "running" => AttemptStatus::Running,
        "completed" => AttemptStatus::Completed,
        "failed" => AttemptStatus::Failed,
        "waiting_material" => AttemptStatus::WaitingMaterial,
        "cancelled" => AttemptStatus::Cancelled,
        "interrupted" => AttemptStatus::Interrupted,
        "superseded" => AttemptStatus::Superseded,
        _ => return None,
    })
}

pub fn parse_report_status(s: &str) -> Option<ReportStatus> {
    Some(match s {
        "completed" => ReportStatus::Completed,
        "failed" => ReportStatus::Failed,
        "waiting_material" => ReportStatus::WaitingMaterial,
        "cancelled" => ReportStatus::Cancelled,
        "interrupted" => ReportStatus::Interrupted,
        _ => return None,
    })
}

pub fn parse_kind(s: &str) -> MaterialKind {
    match s {
        "text" => MaterialKind::Text,
        "elf" => MaterialKind::Elf,
        "archive" => MaterialKind::Archive,
        "image" => MaterialKind::Image,
        "pdf" => MaterialKind::Pdf,
        "binary" => MaterialKind::Binary,
        "document" => MaterialKind::Document,
        _ => MaterialKind::Other,
    }
}

pub fn parse_task_kind(s: &str) -> Option<TaskKind> {
    Some(match s {
        "text_analysis" => TaskKind::TextAnalysis,
        "inspect" => TaskKind::Inspect,
        "shell" => TaskKind::Shell,
        "search" => TaskKind::Search,
        "fingerprint" => TaskKind::Fingerprint,
        "dialogue" => TaskKind::Dialogue,
        "model_probe" => TaskKind::ModelProbe,
        "remote_probe" => TaskKind::RemoteProbe,
        "read_evidence" => TaskKind::ReadEvidence,
        "custom" => TaskKind::Custom,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// State-loading data structures and builders
// ---------------------------------------------------------------------------

struct LoadedData {
    materials: Vec<MaterialView>,
    fingerprints: Vec<FingerprintView>,
    reports: Vec<ReportView>,
    raw_tasks: Vec<RawTask>,
    raw_attempts: Vec<RawAttempt>,
    conclusions: Vec<ConclusionView>,
    messages: Vec<MessageView>,
    runs: Vec<DecisionRunView>,
    snapshots: Vec<SnapshotView>,
    raw_candidates: Vec<RawCandidate>,
    latest_summary: Option<String>,
    last_activity_at: Option<String>,
}

struct RawTask {
    id: String,
    problem_id: String,
    kind: TaskKind,
    title: String,
    input: Value,
    requirements: Vec<MaterialRequirement>,
    status: TaskStatus,
    current_attempt_id: Option<String>,
    attempt_count: i64,
    suppressed_count: i64,
    last_suppressed_at: Option<String>,
    created_at: String,
    updated_at: String,
}

struct RawAttempt {
    id: String,
    task_id: String,
    attempt_no: i64,
    status: AttemptStatus,
    workspace_path: String,
    log_path: String,
    snapshot_id: Option<String>,
    report_id: Option<String>,
    restored_from_snapshot_id: Option<String>,
    material_versions: Vec<String>,
    error: Option<String>,
    started_at: Option<String>,
    finished_at: Option<String>,
    created_at: String,
}

struct RawCandidate {
    id: String,
    value: String,
    status: CandidateStatus,
    material_versions: Vec<String>,
    sources: Vec<CandidateSource>,
    first_seen_at: String,
    updated_at: String,
    decided_at: Option<String>,
    decision_note: Option<String>,
}

fn load_problem_data(conn: &Connection, problem_id: &str) -> AppResult<LoadedData> {
    // Materials.
    let mut materials = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, problem_id, version_no, filename, sha256, size, kind, mime, encoding, share_allowed, probe_json, created_at
             FROM materials WHERE problem_id=?1 ORDER BY created_at ASC, version_no ASC",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            let probe_json: String = r.get(10)?;
            Ok(MaterialView {
                id: r.get(0)?,
                problem_id: r.get(1)?,
                version_no: r.get(2)?,
                filename: r.get(3)?,
                sha256: r.get(4)?,
                size: r.get::<_, i64>(5)?.max(0) as u64,
                kind: parse_kind(&r.get::<_, String>(6)?),
                mime: r.get(7)?,
                encoding: r.get(8)?,
                share_allowed: r.get::<_, i64>(9)? != 0,
                probe: serde_json::from_str(&probe_json).unwrap_or_default(),
                created_at: r.get(11)?,
            })
        })?;
        for row in rows {
            materials.push(row?);
        }
    }

    // Fingerprints.
    let mut fingerprints = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, problem_id, material_id, kind, task_id, attempt_id, status, backend, candidates_json, error, created_at
             FROM fingerprints WHERE problem_id=?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            let status: String = r.get(6)?;
            let candidates: String = r.get(8)?;
            Ok(FingerprintView {
                id: r.get(0)?,
                problem_id: r.get(1)?,
                material_id: r.get(2)?,
                kind: r.get(3)?,
                task_id: r.get(4)?,
                attempt_id: r.get(5)?,
                status: match status.as_str() {
                    "ok" => ModuleStatus::Ok,
                    "no_match" => ModuleStatus::NoMatch,
                    "unconfigured" => ModuleStatus::Unconfigured,
                    "timeout" => ModuleStatus::Timeout,
                    _ => ModuleStatus::Error,
                },
                backend: r.get(7)?,
                candidates: serde_json::from_str(&candidates).unwrap_or_default(),
                error: r.get(9)?,
                created_at: r.get(10)?,
            })
        })?;
        for row in rows {
            fingerprints.push(row?);
        }
    }

    // Tasks.
    let mut raw_tasks = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, problem_id, kind, title, input_json, requirements_json, status, current_attempt_id, attempt_count, suppressed_count, last_suppressed_at, created_at, updated_at
             FROM tasks WHERE problem_id=?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            let kind: String = r.get(2)?;
            let input: String = r.get(4)?;
            let requirements: String = r.get(5)?;
            let status: String = r.get(6)?;
            Ok(RawTask {
                id: r.get(0)?,
                problem_id: r.get(1)?,
                kind: parse_task_kind(&kind).unwrap_or(TaskKind::Inspect),
                title: r.get(3)?,
                input: serde_json::from_str(&input).unwrap_or(Value::Null),
                requirements: serde_json::from_str(&requirements).unwrap_or_default(),
                status: parse_task_status(&status).unwrap_or(TaskStatus::Interrupted),
                current_attempt_id: r.get(7)?,
                attempt_count: r.get(8)?,
                suppressed_count: r.get(9)?,
                last_suppressed_at: r.get(10)?,
                created_at: r.get(11)?,
                updated_at: r.get(12)?,
            })
        })?;
        for row in rows {
            raw_tasks.push(row?);
        }
    }

    // Attempts.
    let mut raw_attempts = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, task_id, attempt_no, status, workspace_path, log_path, snapshot_id, report_id, restored_from_snapshot_id, material_versions_json, error, started_at, finished_at, created_at
             FROM task_attempts WHERE problem_id=?1 ORDER BY attempt_no ASC, created_at ASC",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            let status: String = r.get(3)?;
            let versions: String = r.get(9)?;
            Ok(RawAttempt {
                id: r.get(0)?,
                task_id: r.get(1)?,
                attempt_no: r.get(2)?,
                status: parse_attempt_status(&status).unwrap_or(AttemptStatus::Interrupted),
                workspace_path: r.get(4)?,
                log_path: r.get(5)?,
                snapshot_id: r.get(6)?,
                report_id: r.get(7)?,
                restored_from_snapshot_id: r.get(8)?,
                material_versions: serde_json::from_str(&versions).unwrap_or_default(),
                error: r.get(10)?,
                started_at: r.get(11)?,
                finished_at: r.get(12)?,
                created_at: r.get(13)?,
            })
        })?;
        for row in rows {
            raw_attempts.push(row?);
        }
    }

    // Reports.
    let mut reports: Vec<ReportView> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT r.id, r.problem_id, r.task_id, r.attempt_id, r.status, r.summary, r.known_json, r.unknown_json, r.blockers_json, r.candidates_json, r.error, r.snapshot_id, r.late, r.processed_round, r.created_at, t.title, a.log_path
             FROM reports r
             LEFT JOIN tasks t ON t.id = r.task_id
             LEFT JOIN task_attempts a ON a.id = r.attempt_id
             WHERE r.problem_id=?1 ORDER BY r.created_at ASC",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            let status: String = r.get(4)?;
            let known: String = r.get(6)?;
            let unknown: String = r.get(7)?;
            let blockers: String = r.get(8)?;
            let candidates: String = r.get(9)?;
            Ok(ReportView {
                id: r.get(0)?,
                problem_id: r.get(1)?,
                task_id: r.get(2)?,
                task_title: r.get(15)?,
                attempt_id: r.get(3)?,
                status: parse_report_status(&status).unwrap_or(ReportStatus::Failed),
                summary: r.get(5)?,
                known: serde_json::from_str(&known).unwrap_or_default(),
                unknown: serde_json::from_str(&unknown).unwrap_or_default(),
                blockers: serde_json::from_str(&blockers).unwrap_or_default(),
                error: r.get(10)?,
                snapshot_id: r.get(11)?,
                log_path: r.get(16)?,
                late: r.get::<_, i64>(12)? != 0,
                processed_round: r.get(13)?,
                candidates: serde_json::from_str(&candidates).unwrap_or_default(),
                created_at: r.get(14)?,
            })
        })?;
        for row in rows {
            reports.push(row?);
        }
    }

    // Conclusions.
    let mut conclusions = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, problem_id, run_id, round_no, content, facts_json, evidence_json, reused_from, request_text, created_at
             FROM conclusions WHERE problem_id=?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            let facts: String = r.get(5)?;
            let evidence: String = r.get(6)?;
            Ok(ConclusionView {
                id: r.get(0)?,
                problem_id: r.get(1)?,
                run_id: r.get(2)?,
                round_no: r.get(3)?,
                content: r.get(4)?,
                facts: serde_json::from_str(&facts).unwrap_or_default(),
                evidence: serde_json::from_str(&evidence).unwrap_or_default(),
                reused_from: r.get(7)?,
                request_text: r.get(8)?,
                created_at: r.get(9)?,
            })
        })?;
        for row in rows {
            conclusions.push(row?);
        }
    }

    // Messages.
    let mut messages = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, request_id, role, kind, content, force_redo, grant_retry, processed_round, reused_conclusion_id, created_at
             FROM messages WHERE problem_id=?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            Ok(MessageView {
                id: r.get(0)?,
                request_id: r.get(1)?,
                role: r.get(2)?,
                kind: r.get(3)?,
                content: r.get(4)?,
                force_redo: r.get::<_, i64>(5)? != 0,
                grant_retry: r.get::<_, i64>(6)? != 0,
                processed_round: r.get(7)?,
                reused_conclusion_id: r.get(8)?,
                created_at: r.get(9)?,
            })
        })?;
        for row in rows {
            messages.push(row?);
        }
    }

    // Runs.
    let mut runs = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, problem_id, round_no, status, mode, target_revision, input_revision, report_ids_json, message_ids_json, error_code, error_message, started_at, finished_at, usage_json
             FROM decision_runs WHERE problem_id=?1 ORDER BY round_no ASC",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            let report_ids: String = r.get(7)?;
            let message_ids: String = r.get(8)?;
            let usage_json: Option<String> = r.get(13)?;
            let attempts = usage_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<ModelUsage>(raw).ok())
                .map(|usage| usage.attempts)
                .unwrap_or_default();
            Ok(DecisionRunView {
                id: r.get(0)?,
                problem_id: r.get(1)?,
                round_no: r.get(2)?,
                status: r.get(3)?,
                mode: r.get(4)?,
                target_revision: r.get(5)?,
                input_revision: r.get(6)?,
                report_ids: serde_json::from_str(&report_ids).unwrap_or_default(),
                message_ids: serde_json::from_str(&message_ids).unwrap_or_default(),
                error_code: r.get(9)?,
                error_message: r.get(10)?,
                attempts,
                started_at: r.get(11)?,
                finished_at: r.get(12)?,
            })
        })?;
        for row in rows {
            runs.push(row?);
        }
    }

    // Snapshots.
    let mut snapshots = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT * FROM snapshots WHERE problem_id=?1 ORDER BY created_at ASC, attempt_no ASC",
        )?;
        let rows = stmt.query_map(params![problem_id], snapshot_from_row)?;
        for row in rows {
            snapshots.push(row?);
        }
    }

    // Candidates.
    let mut raw_candidates = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, value, status, material_versions_json, sources_json, first_seen_at, updated_at, decided_at, decision_note
             FROM candidates WHERE problem_id=?1 ORDER BY first_seen_at ASC",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            let status: String = r.get(2)?;
            let versions: String = r.get(3)?;
            let sources: String = r.get(4)?;
            Ok(RawCandidate {
                id: r.get(0)?,
                value: r.get(1)?,
                status: match status.as_str() {
                    "confirmed" => CandidateStatus::Confirmed,
                    "excluded" => CandidateStatus::Excluded,
                    _ => CandidateStatus::Pending,
                },
                material_versions: serde_json::from_str(&versions).unwrap_or_default(),
                sources: serde_json::from_str(&sources).unwrap_or_default(),
                first_seen_at: r.get(5)?,
                updated_at: r.get(6)?,
                decided_at: r.get(7)?,
                decision_note: r.get(8)?,
            })
        })?;
        for row in rows {
            raw_candidates.push(row?);
        }
    }

    let latest_summary = conclusions
        .last()
        .map(|c| c.content.clone())
        .or_else(|| reports.last().map(|r| r.summary.clone()));
    let mut last_activity_at: Option<String> = None;
    for s in reports
        .iter()
        .map(|r| r.created_at.clone())
        .chain(messages.iter().map(|m| m.created_at.clone()))
        .chain(conclusions.iter().map(|c| c.created_at.clone()))
        .chain(raw_candidates.iter().map(|c| c.updated_at.clone()))
    {
        if last_activity_at
            .as_ref()
            .map(|cur| s > *cur)
            .unwrap_or(true)
        {
            last_activity_at = Some(s);
        }
    }

    Ok(LoadedData {
        materials,
        fingerprints,
        reports,
        raw_tasks,
        raw_attempts,
        conclusions,
        messages,
        runs,
        snapshots,
        raw_candidates,
        latest_summary,
        last_activity_at,
    })
}

fn build_task_views(data: &LoadedData) -> Vec<TaskView> {
    let report_by_attempt: HashMap<&str, &ReportView> = data
        .reports
        .iter()
        .map(|r| (r.attempt_id.as_str(), r))
        .collect();
    let mut attempts_by_task: HashMap<&str, Vec<&RawAttempt>> = HashMap::new();
    for attempt in &data.raw_attempts {
        attempts_by_task
            .entry(attempt.task_id.as_str())
            .or_default()
            .push(attempt);
    }
    let mut out = Vec::new();
    for task in &data.raw_tasks {
        let attempts_raw = attempts_by_task
            .get(task.id.as_str())
            .cloned()
            .unwrap_or_default();
        let attempts: Vec<AttemptView> = attempts_raw
            .iter()
            .map(|a| {
                let report = report_by_attempt.get(a.id.as_str());
                AttemptView {
                    id: a.id.clone(),
                    task_id: a.task_id.clone(),
                    attempt_no: a.attempt_no,
                    status: a.status,
                    is_current: task.current_attempt_id.as_deref() == Some(a.id.as_str()),
                    snapshot_id: a.snapshot_id.clone(),
                    report_id: a.report_id.clone().or_else(|| report.map(|r| r.id.clone())),
                    restored_from_snapshot_id: a.restored_from_snapshot_id.clone(),
                    material_versions: a.material_versions.clone(),
                    log_path: a.log_path.clone(),
                    workspace_path: a.workspace_path.clone(),
                    error: a.error.clone(),
                    started_at: a.started_at.clone(),
                    finished_at: a.finished_at.clone(),
                    created_at: a.created_at.clone(),
                }
            })
            .collect();
        // Latest non-late report for this task. A report that arrives late
        // from a superseded attempt stays traceable in `reports`/`attempts`
        // but must never replace the current result. While a new attempt is
        // still running, the previous valid (non-late) report remains visible.
        let latest_report = data
            .reports
            .iter()
            .rev()
            .find(|r| r.task_id == task.id && !r.late)
            .cloned();
        out.push(TaskView {
            id: task.id.clone(),
            problem_id: task.problem_id.clone(),
            kind: task.kind,
            title: task.title.clone(),
            input: task.input.clone(),
            requirements: task.requirements.clone(),
            status: task.status,
            current_attempt_id: task.current_attempt_id.clone(),
            attempt_count: task.attempt_count,
            suppressed_count: task.suppressed_count,
            last_suppressed_at: task.last_suppressed_at.clone(),
            latest_report,
            attempts,
            created_at: task.created_at.clone(),
            updated_at: task.updated_at.clone(),
        });
    }
    out
}

fn build_candidate_views(problem_id: &str, data: &LoadedData) -> Vec<CandidateView> {
    let mut version_no: HashMap<&str, i64> = HashMap::new();
    let mut latest_by_filename: HashMap<&str, i64> = HashMap::new();
    for mat in &data.materials {
        version_no.insert(mat.id.as_str(), mat.version_no);
        let entry = latest_by_filename.entry(mat.filename.as_str()).or_insert(0);
        if mat.version_no > *entry {
            *entry = mat.version_no;
        }
    }
    let mut out = Vec::new();
    for cand in &data.raw_candidates {
        let mut nos = Vec::new();
        let mut stale = false;
        for vid in &cand.material_versions {
            let no = version_no.get(vid.as_str()).copied();
            if let Some(n) = no {
                nos.push(n);
            }
            if let Some(mat) = data.materials.iter().find(|m| &m.id == vid) {
                if latest_by_filename
                    .get(mat.filename.as_str())
                    .copied()
                    .unwrap_or(mat.version_no)
                    > mat.version_no
                {
                    stale = true;
                }
            }
        }
        let task_ids = collect_task_ids(&cand.sources);
        let report_ids = collect_report_ids(&cand.sources);
        let log_source = cand
            .sources
            .iter()
            .find(|s| s.log_path.is_some())
            .or_else(|| cand.sources.first());
        out.push(CandidateView {
            id: cand.id.clone(),
            problem_id: problem_id.to_string(),
            value: cand.value.clone(),
            status: cand.status,
            material_versions: cand.material_versions.clone(),
            material_version_nos: nos,
            sources: cand.sources.clone(),
            task_ids,
            report_ids,
            first_seen_at: cand.first_seen_at.clone(),
            updated_at: cand.updated_at.clone(),
            decided_at: cand.decided_at.clone(),
            decision_note: cand.decision_note.clone(),
            log_path: log_source.and_then(|s| s.log_path.clone()),
            log_line: log_source.and_then(|s| s.line),
            excerpt: log_source.and_then(|s| s.excerpt.clone()),
            stale_material: stale,
        });
    }
    out
}

fn build_missing_groups(problem_id: &str, data: &LoadedData) -> Vec<MissingMaterialGroup> {
    let report_by_attempt: HashMap<&str, &ReportView> = data
        .reports
        .iter()
        .map(|r| (r.attempt_id.as_str(), r))
        .collect();
    let mut groups: BTreeMap<String, MissingMaterialGroup> = BTreeMap::new();
    for task in &data.raw_tasks {
        if task.status != TaskStatus::WaitingMaterial {
            continue;
        }
        let latest = task
            .current_attempt_id
            .as_deref()
            .and_then(|aid| report_by_attempt.get(aid).copied())
            .or_else(|| data.reports.iter().rev().find(|r| r.task_id == task.id));
        let mut missing: Vec<(String, Option<String>, Option<String>)> = Vec::new();
        if let Some(report) = latest {
            for b in &report.blockers {
                if b.code == "missing_material" {
                    if let Some(name) = &b.name {
                        missing.push((name.clone(), b.sha256.clone(), Some(b.message.clone())));
                    }
                }
            }
            if missing.is_empty() {
                for req in &task.requirements {
                    if !requirement_satisfied(&data.materials, req) {
                        missing.push((
                            req.name.clone(),
                            req.sha256.clone(),
                            Some(
                                Blocker::missing_material(&req.name, req.sha256.as_deref()).message,
                            ),
                        ));
                    }
                }
            }
        } else {
            for req in &task.requirements {
                if !requirement_satisfied(&data.materials, req) {
                    missing.push((
                        req.name.clone(),
                        req.sha256.clone(),
                        Some(Blocker::missing_material(&req.name, req.sha256.as_deref()).message),
                    ));
                }
            }
        }
        for (name, sha, message) in missing {
            let key = format!("{problem_id}|{name}|{}", sha.as_deref().unwrap_or("*"));
            let group = groups
                .entry(key.clone())
                .or_insert_with(|| MissingMaterialGroup {
                    key: key.clone(),
                    name: name.clone(),
                    expected_sha256: sha.clone(),
                    message: message
                        .clone()
                        .unwrap_or_else(|| format!("缺少附件 {name}")),
                    task_ids: Vec::new(),
                    task_titles: Vec::new(),
                    report_ids: Vec::new(),
                    current_versions: data
                        .materials
                        .iter()
                        .filter(|m| m.filename == name)
                        .map(|m| MaterialVersionRef {
                            material_id: m.id.clone(),
                            version_no: m.version_no,
                            sha256: m.sha256.clone(),
                        })
                        .collect(),
                });
            if !group.task_ids.contains(&task.id) {
                group.task_ids.push(task.id.clone());
                group.task_titles.push(task.title.clone());
            }
            if let Some(report) = latest {
                if !group.report_ids.contains(&report.id) {
                    group.report_ids.push(report.id.clone());
                }
            }
        }
    }
    let mut out: Vec<MissingMaterialGroup> = groups.into_values().collect();
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

fn requirement_satisfied(materials: &[MaterialView], req: &MaterialRequirement) -> bool {
    materials.iter().any(|m| {
        m.filename == req.name
            && req
                .sha256
                .as_deref()
                .map(|sha| m.sha256 == sha)
                .unwrap_or(true)
    })
}

fn build_budget_view(record: &ProblemRecord, now: &str) -> BudgetView {
    let elapsed = parse_rfc3339(&record.budget.window_started_at)
        .map(|then| Utc::now().signed_duration_since(then).num_seconds().max(0) as u64)
        .unwrap_or_else(|| crate::util::elapsed_seconds_since(&record.created_at));
    let _ = now;
    let cost_reached = record
        .budget
        .max_cost_usd
        .map(|max| record.usage.cost_spent_usd >= max);
    let time_reached = record.budget.max_wall_seconds.map(|max| elapsed >= max);
    BudgetView {
        max_cost_usd: record.budget.max_cost_usd,
        max_wall_seconds: record.budget.max_wall_seconds,
        cost_spent_usd: record.usage.cost_spent_usd,
        elapsed_wall_seconds: elapsed,
        cost_limit_reached: cost_reached,
        time_limit_reached: time_reached,
    }
}

fn build_progress(
    data: &LoadedData,
    candidates: &[CandidateView],
    tasks: &[TaskView],
) -> ProgressView {
    let mut progress = ProgressView {
        tasks_total: tasks.len() as u64,
        reports_total: data.reports.len() as u64,
        pending_candidates: candidates
            .iter()
            .filter(|c| c.status == CandidateStatus::Pending)
            .count() as u64,
        last_activity_at: data.last_activity_at.clone(),
        latest_summary: data.latest_summary.clone(),
        ..Default::default()
    };
    for task in tasks {
        match task.status {
            TaskStatus::Queued => progress.tasks_queued += 1,
            TaskStatus::Running => progress.tasks_running += 1,
            TaskStatus::Completed => progress.tasks_completed += 1,
            TaskStatus::Failed => progress.tasks_failed += 1,
            TaskStatus::WaitingMaterial => progress.tasks_waiting += 1,
            _ => {}
        }
    }
    progress
}

#[derive(Clone, Debug)]
pub struct CoordinatorSnapshot {
    pub status: ProblemStatus,
    pub input_revision: i64,
    pub decided_revision: i64,
    pub retry_granted: bool,
    pub model_retry_count: i64,
    pub target_revision: i64,
    pub control_version: i64,
    pub control_epoch: i64,
    pub pending_reports: Vec<(String, ReportStatus)>,
    pub pending_message_count: i64,
    pub running_attempts: i64,
    pub queued_current_attempts: i64,
    pub waiting_material_tasks: i64,
    pub round_count: i64,
    pub latest_plan_waiting: Option<WaitingHint>,
}

// ---------------------------------------------------------------------------
// Executor-facing records
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ClaimedAttempt {
    pub problem_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub attempt_no: i64,
    pub workspace_path: String,
    pub log_path: String,
}

#[derive(Clone, Debug)]
pub struct ExecutionTask {
    pub id: String,
    pub problem_id: String,
    pub kind: TaskKind,
    pub title: String,
    pub input: Value,
    pub requirements: Vec<MaterialRequirement>,
    pub status: TaskStatus,
    pub current_attempt_id: Option<String>,
    pub attempt_count: i64,
}

#[derive(Clone, Debug)]
pub struct ExecutionAttempt {
    pub id: String,
    pub task_id: String,
    pub problem_id: String,
    pub attempt_no: i64,
    pub status: AttemptStatus,
    pub workspace_path: String,
    pub log_path: String,
    pub snapshot_id: Option<String>,
    pub report_id: Option<String>,
    pub restored_from_snapshot_id: Option<String>,
    pub material_versions: Vec<String>,
    pub cancel_requested: bool,
    pub error: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub created_at: String,
}

#[derive(Clone, Debug)]
pub struct AttemptExecutionContext {
    pub problem: ProblemRecord,
    pub task: ExecutionTask,
    pub attempt: ExecutionAttempt,
    pub materials: Vec<MaterialView>,
    pub policy: SharePolicy,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotRecordInput {
    pub id: String,
    pub manifest_path: String,
    pub file_count: i64,
    pub total_bytes: i64,
    pub material_versions: Vec<String>,
    pub created_at: String,
}

#[derive(Clone, Debug)]
pub struct AttemptFinalization {
    pub problem_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub status: ReportStatus,
    pub summary: String,
    pub known: Vec<String>,
    pub unknown: Vec<String>,
    pub blockers: Vec<Blocker>,
    pub candidates: Vec<CandidateFinding>,
    pub error: Option<String>,
    pub snapshot: Option<SnapshotRecordInput>,
    pub report_id: Option<String>,
    pub usage: Option<ModelUsage>,
    pub external_calls: u64,
}

#[derive(Clone, Debug)]
pub struct FinalizeResult {
    pub report_id: String,
    pub attempt_id: String,
    pub task_id: String,
    pub late: bool,
    pub snapshot_id: Option<String>,
    pub task_status: TaskStatus,
    pub problem_status: ProblemStatus,
    pub replayed: bool,
    pub stopped_transition: bool,
}

fn material_from_row(r: &Row<'_>) -> rusqlite::Result<MaterialView> {
    let probe_json: String = r.get(10)?;
    Ok(MaterialView {
        id: r.get(0)?,
        problem_id: r.get(1)?,
        version_no: r.get(2)?,
        filename: r.get(3)?,
        sha256: r.get(4)?,
        size: r.get::<_, i64>(5)?.max(0) as u64,
        kind: parse_kind(&r.get::<_, String>(6)?),
        mime: r.get(7)?,
        encoding: r.get(8)?,
        share_allowed: r.get::<_, i64>(9)? != 0,
        probe: serde_json::from_str(&probe_json).unwrap_or_default(),
        created_at: r.get(11)?,
    })
}

/// Merge one usage record into `problems.usage_json` (preserving the existing
/// token schema and any unknown fields), accumulate cost and external calls.
pub(crate) fn add_usage_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    usage: Option<&ModelUsage>,
    external_calls: u64,
    now: &str,
) -> AppResult<()> {
    let old_json: String = tx.query_row(
        "SELECT usage_json FROM problems WHERE id=?1",
        params![problem_id],
        |r| r.get(0),
    )?;
    let mut map = match serde_json::from_str::<Value>(&old_json) {
        Ok(Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    if let Some(usage) = usage {
        let old_prompt = map
            .get("prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let old_completion = map
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        map.insert(
            "prompt_tokens".to_string(),
            json!(old_prompt.saturating_add(usage.prompt_tokens.unwrap_or(0))),
        );
        map.insert(
            "completion_tokens".to_string(),
            json!(old_completion.saturating_add(usage.completion_tokens.unwrap_or(0))),
        );
    }
    let cost = usage
        .map(|u| u.cost_usd)
        .filter(|cost| cost.is_finite() && *cost > 0.0)
        .unwrap_or(0.0);
    tx.execute(
        "UPDATE problems SET usage_json=?1, cost_spent_usd=cost_spent_usd+?2, external_calls=external_calls+?3, updated_at=?4 WHERE id=?5",
        params![
            Value::Object(map).to_string(),
            cost,
            external_calls as i64,
            now,
            problem_id,
        ],
    )?;
    Ok(())
}

fn finalize_attempt_tx(
    tx: &Transaction<'_>,
    fin: AttemptFinalization,
    retention: Option<usize>,
) -> AppResult<FinalizeResult> {
    let now = now_rfc3339();
    let task_row = tx
        .query_row(
            "SELECT current_attempt_id, status FROM tasks WHERE id=?1 AND problem_id=?2",
            params![fin.task_id, fin.problem_id],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
        .ok_or_else(|| AppError::not_found("task_not_found", "任务不存在"))?;
    let problem_status_str: String = tx
        .query_row(
            "SELECT status FROM problems WHERE id=?1",
            params![fin.problem_id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| AppError::not_found("problem_not_found", "题目不存在"))?;
    let attempt_row = tx
        .query_row(
            "SELECT attempt_no, workspace_path, status FROM task_attempts WHERE id=?1 AND task_id=?2 AND problem_id=?3",
            params![fin.attempt_id, fin.task_id, fin.problem_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
        )
        .optional()?
        .ok_or_else(|| AppError::not_found("attempt_not_found", "运行记录不存在"))?;
    let (attempt_no, _workspace_path, _attempt_status_str) = attempt_row;

    // Idempotency: one report per attempt; duplicate finalize is a replay.
    if let Some((existing_report_id, existing_snapshot_id, existing_late)) = tx
        .query_row(
            "SELECT id, snapshot_id, late FROM reports WHERE attempt_id=?1",
            params![fin.attempt_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)? != 0,
                ))
            },
        )
        .optional()?
    {
        let problem_status =
            parse_problem_status(&problem_status_str).unwrap_or(ProblemStatus::WaitingUser);
        let task_status = parse_task_status(&task_row.1).unwrap_or(TaskStatus::Interrupted);
        return Ok(FinalizeResult {
            report_id: existing_report_id,
            attempt_id: fin.attempt_id,
            task_id: fin.task_id,
            late: existing_late,
            snapshot_id: existing_snapshot_id,
            task_status,
            problem_status,
            replayed: true,
            stopped_transition: false,
        });
    }

    let late = task_row.0.as_deref() != Some(fin.attempt_id.as_str());
    let report_id = fin.report_id.unwrap_or_else(|| crate::util::new_id("rep"));

    // Publish snapshot index only; files must already have been written and
    // atomically renamed into place by the executor.
    let mut snapshot_id_out = None;
    if let Some(snapshot) = &fin.snapshot {
        if snapshot.id.is_empty() {
            return Err(AppError::internal("快照编号为空"));
        }
        tx.execute(
            "INSERT INTO snapshots(id, problem_id, task_id, attempt_id, attempt_no, status, manifest_path, file_count, total_bytes, material_versions_json, created_at)
             VALUES (?1,?2,?3,?4,?5,'ready',?6,?7,?8,?9,?10)",
            params![
                snapshot.id,
                fin.problem_id,
                fin.task_id,
                fin.attempt_id,
                attempt_no,
                snapshot.manifest_path,
                snapshot.file_count,
                snapshot.total_bytes,
                serde_json::to_string(&snapshot.material_versions).unwrap_or_else(|_| "[]".into()),
                snapshot.created_at,
            ],
        )?;
        snapshot_id_out = Some(snapshot.id.clone());
    }

    let processed_round: Option<i64> = if late { Some(-1) } else { None };
    tx.execute(
        "INSERT INTO reports(id, problem_id, task_id, attempt_id, status, summary, known_json, unknown_json, blockers_json, candidates_json, error, snapshot_id, late, processed_round, observer_processed, created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,0,?15)",
        params![
            report_id,
            fin.problem_id,
            fin.task_id,
            fin.attempt_id,
            fin.status.as_str(),
            fin.summary,
            serde_json::to_string(&fin.known).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&fin.unknown).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&fin.blockers).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&fin.candidates).unwrap_or_else(|_| "[]".into()),
            fin.error,
            snapshot_id_out,
            if late { 1 } else { 0 },
            processed_round,
            now,
        ],
    )?;
    let log_path: Option<String> = tx
        .query_row(
            "SELECT log_path FROM task_attempts WHERE id=?1",
            params![fin.attempt_id],
            |r| r.get(0),
        )
        .optional()?;
    let digest = build_report_digest(
        &report_id,
        &fin.problem_id,
        &fin.task_id,
        &fin.attempt_id,
        fin.status.as_str(),
        &fin.summary,
        &fin.known,
        &fin.unknown,
        &fin.blockers,
        fin.error.as_deref(),
        snapshot_id_out.as_deref(),
        log_path.as_deref(),
        &now,
    );
    insert_report_digest_tx(tx, &digest, &now)?;
    tx.execute(
        "UPDATE task_attempts SET status=?1, error=?2, finished_at=?3, report_id=?4, snapshot_id=COALESCE(?5, snapshot_id) WHERE id=?6",
        params![
            fin.status.attempt_status().as_str(),
            fin.error,
            now,
            report_id,
            snapshot_id_out,
            fin.attempt_id,
        ],
    )?;
    let mut stopped_transition = false;
    if !late {
        tx.execute(
            "UPDATE tasks SET status=?1, updated_at=?2 WHERE id=?3",
            params![fin.status.task_status().as_str(), now, fin.task_id],
        )?;
        tx.execute(
            "UPDATE problems SET input_revision = input_revision + 1, updated_at=?1 WHERE id=?2",
            params![now, fin.problem_id],
        )?;
        // Merge task usage with any existing (for example workflow) token
        // usage instead of overwriting `usage_json`; accumulate cost and
        // external calls monotonically.
        add_usage_tx(
            tx,
            &fin.problem_id,
            fin.usage.as_ref(),
            fin.external_calls,
            &now,
        )?;
    } else {
        tx.execute(
            "UPDATE problems SET updated_at=?1 WHERE id=?2",
            params![now, fin.problem_id],
        )?;
    }

    if let Some(sid) = &snapshot_id_out {
        Store::append_event_tx(
            tx,
            &fin.problem_id,
            "snapshot_created",
            json!({
                "snapshot_id": sid,
                "task_id": fin.task_id,
                "attempt_id": fin.attempt_id,
                "attempt_no": attempt_no,
                "late": late,
            }),
            retention,
            &now,
        )?;
    }
    Store::append_event_tx(
        tx,
        &fin.problem_id,
        "task_finished",
        json!({
            "task_id": fin.task_id,
            "attempt_id": fin.attempt_id,
            "attempt_no": attempt_no,
            "status": fin.status.as_str(),
            "report_id": report_id,
            "snapshot_id": snapshot_id_out,
            "late": late,
        }),
        retention,
        &now,
    )?;
    Store::append_event_tx(
        tx,
        &fin.problem_id,
        "report_received",
        json!({
            "report_id": report_id,
            "task_id": fin.task_id,
            "attempt_id": fin.attempt_id,
            "status": fin.status.as_str(),
            "late": late,
        }),
        retention,
        &now,
    )?;

    // If the user asked to stop and this was the last running attempt, finish
    // the stop transition now.
    let mut problem_status =
        parse_problem_status(&problem_status_str).unwrap_or(ProblemStatus::WaitingUser);
    if problem_status == ProblemStatus::Stopping {
        let running: i64 = tx.query_row(
            "SELECT COUNT(*) FROM task_attempts WHERE problem_id=?1 AND status='running'",
            params![fin.problem_id],
            |r| r.get(0),
        )?;
        if running == 0 {
            let version: i64 = tx.query_row(
                "SELECT control_version FROM problems WHERE id=?1",
                params![fin.problem_id],
                |r| r.get(0),
            )?;
            let new_version = version + 1;
            let change_set_id = new_id("chs");
            tx.execute(
                "UPDATE problems SET status='stopped', control_version=?1, waiting_json=NULL, retry_granted=0, updated_at=?2 WHERE id=?3 AND status='stopping'",
                params![new_version, now, fin.problem_id],
            )?;
            resolve_open_blockers_tx(
                tx,
                &fin.problem_id,
                "engine",
                "engine",
                "engine",
                "stopping_finished",
                "运行中的任务结束后停止生效，解除旧的等待条件",
                None,
                Some(&change_set_id),
                &now,
            )?;
            let mut status_change = StateChangeInput::new(
                "engine",
                "engine",
                "engine",
                "problem",
                &fin.problem_id,
                "status_changed",
            );
            status_change.before_ref = Some("status:stopping".to_string());
            status_change.after_ref = Some(format!("status:stopped@v{new_version}"));
            status_change.reason_code = Some("stopping_finished".to_string());
            status_change.change_set_id = Some(change_set_id.clone());
            record_state_change_tx(tx, &fin.problem_id, &status_change, &now)?;
            Store::append_event_tx(
                tx,
                &fin.problem_id,
                "control_changed",
                json!({"action": "stopped", "status": "stopped", "control_version": new_version}),
                retention,
                &now,
            )?;
            problem_status = ProblemStatus::Stopped;
            stopped_transition = true;
        }
    }
    let task_status = tx
        .query_row(
            "SELECT status FROM tasks WHERE id=?1",
            params![fin.task_id],
            |r| r.get::<_, String>(0),
        )
        .map(|s| parse_task_status(&s).unwrap_or(fin.status.task_status()))?;
    Ok(FinalizeResult {
        report_id,
        attempt_id: fin.attempt_id,
        task_id: fin.task_id,
        late,
        snapshot_id: snapshot_id_out,
        task_status,
        problem_status,
        replayed: false,
        stopped_transition,
    })
}

// ---------------------------------------------------------------------------
// Contradictory report claims and shared evidence sources
// ---------------------------------------------------------------------------

fn strip_shell_claim_line(line: &str) -> &str {
    let mut l = line.trim();
    loop {
        let before = l;
        for prefix in ["stdout:", "stderr:", "- ", "* ", "• ", "· ", "> "] {
            if let Some(rest) = l.strip_prefix(prefix) {
                l = rest.trim_start();
            }
        }
        if l == before {
            break;
        }
    }
    l
}

fn strip_claim_value_suffix(mut value: &str) -> &str {
    for marker in [
        "（stdout 共",
        "（stderr 共",
        "（stdout共",
        "（stderr共",
        "（记录 ",
    ] {
        if let Some(idx) = value.find(marker) {
            value = &value[..idx];
        }
    }
    value
}

fn parse_claim_key_value(entry: &str) -> Option<(String, String)> {
    let e = entry.trim();
    if e.is_empty() || e.len() > 2000 {
        return None;
    }
    let mut parsed: Option<(&str, &str)> = None;
    if let Some((k, v)) = e.split_once('=') {
        parsed = Some((k, v));
    } else {
        for sep in ["：", ": "] {
            if let Some((k, v)) = e.split_once(sep) {
                if k.chars().count() <= 48 {
                    parsed = Some((k, v));
                    break;
                }
            }
        }
    }
    let (k, v) = parsed?;
    let key = k.trim().to_ascii_lowercase();
    if key.len() < 2 || key.chars().count() > 48 {
        return None;
    }
    // Structured claim keys start like identifiers (letters or `_`): this
    // rejects JSON fragments (`"answer": ...`), numeric timestamps/ratios
    // (`12: 34`) and ordinary prose with punctuation in the key.
    let mut key_chars = key.chars();
    let first = key_chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    if !key
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return None;
    }
    let value = strip_claim_value_suffix(
        v.trim()
            .trim_matches(|c| matches!(c, '"' | '\'' | '`'))
            .trim(),
    )
    .trim();
    if value.is_empty() || value.len() > 500 {
        return None;
    }
    if value.starts_with("http://") || value.starts_with("https://") {
        return None;
    }
    // JSON fragments/objects are data snippets, not flat conclusions.
    if value.starts_with('{') || value.starts_with('[') {
        return None;
    }
    Some((key, value.to_string()))
}

fn http_status_re() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        // Matches `HTTP/1.0 200 OK`, `HTTP/1.1 400 Bad Request`, `HTTP/2 204`
        // and similar status lines, including ones embedded mid-line.
        regex::Regex::new(r"(?i)\bHTTP/(?:1\.[01]|2(?:\.0)?|3)\s+\d{3}\b")
            .expect("http status regex")
    })
}

fn contains_http_status_line(line: &str) -> bool {
    http_status_re().is_match(line)
}

/// Extract structured claims from a report known entry. Multi-line values (for
/// example shell `stdout: answer=left` captures) are inspected line by line so
/// two tasks that print contradictory `key=value` claims are flagged.
///
/// Raw HTTP responses (`curl -i` output, scripted requests, ...) are skipped
/// from the status line through the blank line ending the header block, so
/// per-request headers such as `content-length` are never mistaken for
/// contradictory conclusions. Multiple responses in one entry are handled;
/// body lines after the blank line are parsed normally.
fn extract_report_claims(entry: &str) -> Vec<(String, String)> {
    let normalized = entry.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = Vec::new();
    let mut in_http_headers = false;
    for raw_line in normalized.lines() {
        let line = strip_shell_claim_line(raw_line);
        if in_http_headers {
            if line.is_empty() {
                in_http_headers = false;
            }
            continue;
        }
        if line.is_empty() {
            continue;
        }
        if contains_http_status_line(line) {
            in_http_headers = true;
            continue;
        }
        if let Some(claim) = parse_claim_key_value(line) {
            out.push(claim);
        }
    }
    out
}

fn claim_key_is_metadata(key: &str) -> bool {
    matches!(
        key,
        "file"
            | "filename"
            | "file_name"
            | "sha256"
            | "sha"
            | "size"
            | "kind"
            | "mime"
            | "encoding"
            | "path"
            | "workspace"
            | "log_path"
            | "exit_code"
            | "status"
            | "snapshot_id"
            | "material_id"
            | "material_version_id"
            | "task_id"
            | "attempt_id"
            | "report_id"
            | "source"
            | "url"
            | "mode"
            | "line_count"
            | "token_count"
            | "distinct_tokens"
            | "distinct_lines"
            | "distinct_nonempty_lines"
            | "char_count"
            | "word_count"
            | "entry_count"
            | "file_count"
            | "page_count"
            | "width"
            | "height"
            | "bytes"
            | "version_no"
            | "attempt_no"
            | "count"
            | "length"
            | "len"
            | "content_length"
            | "content_type"
            | "status_code"
            | "total"
            | "total_count"
            | "lines"
            | "words"
            | "chars"
            | "note"
            | "notes"
            | "summary"
            | "description"
            | "message"
            | "detail"
            | "details"
            | "warning"
            | "warnings"
            | "hint"
            | "hints"
            | "info"
            | "comment"
            | "comments"
            | "log"
            | "logs"
            | "content-length"
            | "content-type"
            | "content-encoding"
            | "content-language"
            | "content-disposition"
            | "content-security-policy"
            | "transfer-encoding"
            | "connection"
            | "keep-alive"
            | "server"
            | "date"
            | "etag"
            | "last-modified"
            | "expires"
            | "age"
            | "cache-control"
            | "pragma"
            | "vary"
            | "via"
            | "location"
            | "set-cookie"
            | "accept-ranges"
            | "accept"
            | "accept-encoding"
            | "accept-language"
            | "allow"
            | "upgrade"
            | "host"
            | "origin"
            | "referer"
            | "user-agent"
            | "authorization"
            | "cookie"
            | "link"
            | "te"
            | "trailer"
            | "forwarded"
            | "priority"
            | "content-range"
            | "if-match"
            | "if-none-match"
            | "if-modified-since"
            | "if-unmodified-since"
            | "if-range"
            | "dnt"
            | "strict-transport-security"
            | "referrer-policy"
            | "www-authenticate"
            | "proxy-authenticate"
            | "retry-after"
            | "alt-svc"
            | "expect-ct"
    ) || key.ends_with("_id")
        || key.starts_with("x-")
        || key.starts_with("sec-")
        || key.starts_with("access-control-")
        || key.starts_with("cross-origin-")
}

fn build_conflict_views(data: &LoadedData) -> Vec<ConflictView> {
    let attempt_versions: HashMap<&str, Vec<String>> = data
        .raw_attempts
        .iter()
        .map(|a| (a.id.as_str(), a.material_versions.clone()))
        .collect();
    let mut claims: BTreeMap<String, BTreeMap<String, ConflictSide>> = BTreeMap::new();
    for report in &data.reports {
        if report.late || report.status != ReportStatus::Completed {
            continue;
        }
        let material_versions = attempt_versions
            .get(report.attempt_id.as_str())
            .cloned()
            .unwrap_or_default();
        for entry in &report.known {
            for (key, value) in extract_report_claims(entry) {
                if claim_key_is_metadata(&key) {
                    continue;
                }
                let norm = value.split_whitespace().collect::<Vec<_>>().join(" ");
                let side = ConflictSide {
                    value: value.clone(),
                    report_id: report.id.clone(),
                    task_id: report.task_id.clone(),
                    task_title: report.task_title.clone(),
                    attempt_id: report.attempt_id.clone(),
                    material_versions: material_versions.clone(),
                    summary: report.summary.clone(),
                    evidence: report.known.clone(),
                };
                claims.entry(key).or_default().entry(norm).or_insert(side);
            }
        }
    }
    let mut out = Vec::new();
    for (key, values) in claims {
        if values.len() <= 1 {
            continue;
        }
        let sides: Vec<ConflictSide> = values.into_values().collect();
        out.push(ConflictView {
            key,
            status: "pending".to_string(),
            message: "检测到互相矛盾的报告结论，已并列保留双方依据与适用材料版本，等待人工确认；不会按到达先后覆盖。".to_string(),
            sides,
        });
    }
    out
}

fn canonical_source_url(raw: &str) -> Option<(String, String)> {
    let trimmed = raw
        .trim()
        .trim_end_matches(['.', ',', ';', ')', ']', '}', '。', '，', '；', '）', '】']);
    let mut url = url::Url::parse(trimmed).ok()?;
    let scheme = url.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    url.set_host(Some(&host)).ok()?;
    url.set_fragment(None);
    let filtered: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| {
            let k = k.to_ascii_lowercase();
            !(k.starts_with("utm_")
                || matches!(
                    k.as_str(),
                    "fbclid" | "gclid" | "msclkid" | "yclid" | "mc_cid" | "mc_eid" | "ref"
                ))
        })
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    if filtered.is_empty() {
        url.set_query(None);
    } else {
        let mut q = url.query_pairs_mut();
        q.clear();
        for (k, v) in &filtered {
            q.append_pair(k, v);
        }
    }
    if url.path() != "/" {
        let path = url.path().trim_end_matches('/').to_string();
        if !path.is_empty() {
            url.set_path(&path);
        }
    }
    Some((url.to_string(), trimmed.to_string()))
}

fn extract_urls(text: &str) -> Vec<String> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r#"https?://[^\s<>"'`\]\[\)\u{3000}-\u{303f}\u{ff00}-\u{ffef}]+"#)
            .expect("url regex")
    });
    re.find_iter(text)
        .map(|m| {
            m.as_str()
                .trim_end_matches(['.', ',', ';', ':', ')', ']', '}', '。', '，', '；'])
                .to_string()
        })
        .filter(|s| s.len() > 8)
        .collect()
}

fn build_source_references(data: &LoadedData) -> Vec<SourceReference> {
    let task_kind: HashMap<&str, TaskKind> = data
        .raw_tasks
        .iter()
        .map(|t| (t.id.as_str(), t.kind))
        .collect();
    let mut map: BTreeMap<String, SourceReference> = BTreeMap::new();

    let mut add_origin = |raw_source: &str, origin: SourceOrigin, title_hint: Option<String>| {
        let (key, original_url) = match canonical_source_url(raw_source) {
            Some((canon, orig)) => (format!("url:{canon}"), Some((canon, orig))),
            None => {
                let normalized = raw_source.split_whitespace().collect::<Vec<_>>().join(" ");
                if normalized.len() < 3 {
                    return;
                }
                (format!("src:{normalized}"), None)
            }
        };
        let entry = map.entry(key).or_insert_with(|| SourceReference {
            key: String::new(),
            url: None,
            title: None,
            origins: Vec::new(),
            kinds: Vec::new(),
            shared: false,
            independent_evidence_count: 0,
        });
        entry.key = entry.key.clone();
        if let Some((_, orig)) = &original_url {
            if entry.url.is_none() {
                entry.url = Some(orig.clone());
            }
        }
        if entry.key.is_empty() {
            // filled below
        }
        if entry.title.is_none() {
            entry.title = title_hint.clone().or_else(|| Some(raw_source.to_string()));
        }
        if let Some(existing) = entry.origins.iter_mut().find(|o| {
            o.kind == origin.kind && o.ref_id == origin.ref_id && o.task_id == origin.task_id
        }) {
            existing.mentions += origin.mentions.max(1);
        } else {
            let mut origin = origin;
            if origin.mentions == 0 {
                origin.mentions = 1;
            }
            entry.origins.push(origin);
        }
    };

    // Fingerprint candidates reference local knowledge sources.
    for fp in &data.fingerprints {
        for cand in &fp.candidates {
            add_origin(
                &cand.source,
                SourceOrigin {
                    kind: "fingerprint".to_string(),
                    ref_id: fp.id.clone(),
                    label: Some(cand.title.clone()),
                    task_id: fp.task_id.clone(),
                    material_versions: fp.material_id.clone().into_iter().collect(),
                    mentions: 1,
                },
                Some(cand.title.clone()),
            );
        }
    }

    // Reports from search/dialogue/fingerprint tasks carry source links.
    for report in &data.reports {
        if report.late {
            continue;
        }
        let kind = match task_kind.get(report.task_id.as_str()).copied() {
            Some(TaskKind::Search) => "search",
            Some(TaskKind::Dialogue) => "dialogue",
            Some(TaskKind::Fingerprint) => "fingerprint",
            Some(TaskKind::ModelProbe) | Some(TaskKind::RemoteProbe) => "probe",
            _ => "report",
        };
        let attempts = data.raw_attempts.iter().find(|a| a.id == report.attempt_id);
        let material_versions = attempts
            .map(|a| a.material_versions.clone())
            .unwrap_or_default();
        let mut texts: Vec<String> = Vec::new();
        texts.push(report.summary.clone());
        texts.extend(report.known.iter().cloned());
        texts.extend(report.unknown.iter().cloned());
        if let Some(e) = &report.error {
            texts.push(e.clone());
        }
        let mut seen_urls = std::collections::BTreeSet::new();
        for text in texts {
            for raw_url in extract_urls(&text) {
                let canon_key = canonical_source_url(&raw_url)
                    .map(|(c, _)| c)
                    .unwrap_or_else(|| raw_url.clone());
                if !seen_urls.insert(canon_key) {
                    continue;
                }
                add_origin(
                    &raw_url,
                    SourceOrigin {
                        kind: kind.to_string(),
                        ref_id: report.id.clone(),
                        label: report.task_title.clone(),
                        task_id: Some(report.task_id.clone()),
                        material_versions: material_versions.clone(),
                        mentions: 1,
                    },
                    report.task_title.clone(),
                );
            }
        }
    }

    let mut out: Vec<SourceReference> = Vec::new();
    for (key, mut src) in map {
        src.key = key;
        src.origins
            .sort_by(|a, b| a.kind.cmp(&b.kind).then(a.ref_id.cmp(&b.ref_id)));
        let mut kinds: Vec<String> = src.origins.iter().map(|o| o.kind.clone()).collect();
        kinds.sort();
        kinds.dedup();
        src.independent_evidence_count = kinds.len();
        src.shared = kinds.len() >= 2;
        src.kinds = kinds;
        if src.origins.is_empty() {
            continue;
        }
        if src.title.is_none() {
            src.title = src.url.clone();
        }
        out.push(src);
    }
    out.sort_by(|a, b| {
        b.shared
            .cmp(&a.shared)
            .then(
                b.independent_evidence_count
                    .cmp(&a.independent_evidence_count),
            )
            .then(a.key.cmp(&b.key))
    });
    out.truncate(120);
    out
}

// Candidate helper structs/types.

#[derive(Clone, Debug)]
pub struct CandidateDetection {
    pub event_id: String,
    pub value: String,
    pub task_id: Option<String>,
    pub attempt_id: Option<String>,
    pub report_id: Option<String>,
    pub log_path: Option<String>,
    pub line: Option<u32>,
    pub excerpt: Option<String>,
    pub material_version_ids: Vec<String>,
    pub source_kind: String,
}

#[derive(Clone, Debug)]
pub struct CandidateIngestResult {
    pub event_id: String,
    pub candidate_id: String,
    pub created: bool,
    pub merged_source: bool,
    pub skipped_replay: bool,
}

#[derive(Clone, Debug)]
pub struct CandidateDecisionResult {
    pub candidate_id: String,
    pub changed: bool,
    pub status: String,
}

#[derive(Clone, Debug)]
pub struct ObserverReportRow {
    pub report_id: String,
    pub problem_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub status: String,
    pub summary: String,
    pub known: Vec<String>,
    pub unknown: Vec<String>,
    pub blockers: Vec<Blocker>,
    pub candidates: Vec<CandidateFinding>,
    pub error: Option<String>,
    pub snapshot_id: Option<String>,
    pub late: bool,
    pub created_at: String,
    pub log_path: Option<String>,
    pub workspace_path: Option<String>,
    pub material_versions: Vec<String>,
    pub task_title: Option<String>,
}

pub fn normalize_candidate_value(value: &str) -> String {
    value
        .trim()
        .trim_matches(['`', '"', '\'', '“', '”', '‘', '’'])
        .trim_end_matches([
            '.', ',', ';', ':', '!', '?', '。', '，', '；', '：', '！', '？',
        ])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn candidate_group_key(normalized_value: &str, material_versions: &[String]) -> String {
    let joined = material_versions.join(",");
    sha256_hex(format!("{normalized_value}\n{joined}").as_bytes())
}

fn candidate_source_eq(a: &CandidateSource, b: &CandidateSource) -> bool {
    a.task_id == b.task_id
        && a.attempt_id == b.attempt_id
        && a.report_id == b.report_id
        && a.log_path == b.log_path
        && a.line == b.line
        && a.source_kind == b.source_kind
}

fn collect_task_ids(sources: &[CandidateSource]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for s in sources {
        if let Some(id) = &s.task_id {
            set.insert(id.clone());
        }
    }
    set.into_iter().collect()
}

fn collect_report_ids(sources: &[CandidateSource]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for s in sources {
        if let Some(id) = &s.report_id {
            set.insert(id.clone());
        }
    }
    set.into_iter().collect()
}

/// Build a canonical task dedupe key from kind, input and requirements (title
/// is presentation only and is ignored so repeated proposals are suppressed).
pub fn task_dedupe_key(spec: &TaskSpec) -> String {
    let mut reqs: Vec<String> = spec
        .requirements
        .iter()
        .map(|r| format!("{}@{}", r.name, r.sha256.clone().unwrap_or_default()))
        .collect();
    reqs.sort();
    let value = json!({
        "kind": spec.kind.as_str(),
        "input": spec.input,
        "requirements": reqs,
    });
    sha256_hex(canonical_json(&value).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_problem(id: &str, now: &str) -> ProblemRecord {
        ProblemRecord {
            id: id.to_string(),
            request_id: Some(format!("req_{id}")),
            request_hash: Some("hash".into()),
            title: "demo".into(),
            target: "统计".into(),
            target_revision: 1,
            status: ProblemStatus::Running,
            control_version: 1,
            control_epoch: 0,
            waiting: None,
            outcome: None,
            completion: None,
            private_markers: vec![],
            budget: BudgetState::initial(None, None, now),
            usage: UsageView::default(),
            state: FactState::default(),
            input_revision: 1,
            decided_revision: 0,
            retry_granted: false,
            created_at: now.to_string(),
            updated_at: now.to_string(),
            last_event_seq: 0,
            min_event_seq: 1,
        }
    }

    #[tokio::test]
    async fn create_is_idempotent_and_events_have_sequence() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path(), None).unwrap();
        let now = now_rfc3339();
        let rec = sample_problem("p1", &now);
        let (id, replayed) = store.create_problem(&rec, &[]).await.unwrap();
        assert_eq!(id, "p1");
        assert!(!replayed);
        let (id2, replayed2) = store.create_problem(&rec, &[]).await.unwrap();
        assert_eq!(id2, "p1");
        assert!(replayed2);
        let events = store.list_events("p1", 0).await.unwrap();
        assert_eq!(events.events.len(), 1);
        assert_eq!(events.events[0].seq, 1);
    }

    #[test]
    fn http_response_headers_are_not_report_claims() {
        let entry = "stdout: HTTP/1.1 200 OK\ncontent-length: 10\ncontent-type: text/plain\nx-trace-id: abc\n\nHTTP/1.1 404 Not Found\ncontent-length: 283\nset-cookie: sid=1\n\n";
        assert!(
            extract_report_claims(entry).is_empty(),
            "HTTP headers must never become claims: {:?}",
            extract_report_claims(entry)
        );

        // Status line embedded mid-line with headers on the same line.
        let inline = "stdout: response HTTP/2 204 No Content content-length: 10 x-request-id: 7";
        assert!(extract_report_claims(inline).is_empty());

        // Lone carriage returns and multiple responses in one entry.
        let cr_only =
            "HTTP/1.1 200 OK\rcontent-length: 10\r\rHTTP/1.0 500 Error\rcontent-length: 283\r\r";
        assert!(extract_report_claims(cr_only).is_empty());

        // A body after the blank line is still parsed normally.
        let body =
            "stdout: HTTP/1.1 200 OK\ncontent-length: 10\nx-powered-by: test\n\nanswer=left\n";
        assert_eq!(
            extract_report_claims(body),
            vec![("answer".to_string(), "left".to_string())]
        );

        // Header names are also metadata when they appear without a status line.
        for key in [
            "content-length",
            "content-type",
            "transfer-encoding",
            "server",
            "date",
            "etag",
            "cache-control",
            "strict-transport-security",
            "location",
            "set-cookie",
            "accept-ranges",
            "x-powered-by",
            "sec-fetch-mode",
            "access-control-allow-origin",
        ] {
            assert!(claim_key_is_metadata(key), "{key} should be metadata");
            assert!(
                extract_report_claims(&format!("{key}: value")).len() == 1
                    && claim_key_is_metadata(&extract_report_claims(&format!("{key}: value"))[0].0)
            );
        }
        assert!(!claim_key_is_metadata("answer"));

        // Prose, JSON fragments, numeric-only keys and URLs are not claims.
        for line in [
            "The answer is left",
            "{\"answer\": \"left\"}",
            "\"answer\": \"left\",",
            "answer: {\"nested\": 1}",
            "12: 34",
            "http://example.invalid/answer",
            "1+1=2",
        ] {
            assert!(
                extract_report_claims(line).is_empty(),
                "line should not parse as a structured claim: {line}"
            );
        }
        // Real structured conclusions and statistics remain recognized.
        assert_eq!(
            extract_report_claims("stdout: answer=left"),
            vec![("answer".to_string(), "left".to_string())]
        );
        assert_eq!(
            extract_report_claims("answer: right"),
            vec![("answer".to_string(), "right".to_string())]
        );
        for key in [
            "line_count",
            "content_length",
            "length",
            "count",
            "note",
            "summary",
        ] {
            assert!(claim_key_is_metadata(key), "{key} should be metadata");
        }
    }

    #[tokio::test]
    async fn legacy_problems_table_is_migrated_with_model_retry_count() {
        let dir = TempDir::new().unwrap();
        {
            let conn = Connection::open(dir.path().join("baton.db")).unwrap();
            conn.execute_batch(
                r#"
CREATE TABLE problems (
  id TEXT PRIMARY KEY,
  request_id TEXT UNIQUE,
  request_hash TEXT,
  title TEXT NOT NULL,
  target TEXT NOT NULL,
  target_revision INTEGER NOT NULL DEFAULT 1,
  status TEXT NOT NULL,
  control_version INTEGER NOT NULL DEFAULT 1,
  control_epoch INTEGER NOT NULL DEFAULT 0,
  waiting_json TEXT,
  outcome TEXT,
  completion_json TEXT,
  private_markers_json TEXT NOT NULL DEFAULT '[]',
  budget_json TEXT NOT NULL DEFAULT '{}',
  usage_json TEXT NOT NULL DEFAULT '{}',
  cost_spent_usd REAL NOT NULL DEFAULT 0,
  workflow_calls INTEGER NOT NULL DEFAULT 0,
  external_calls INTEGER NOT NULL DEFAULT 0,
  state_json TEXT NOT NULL DEFAULT '{"facts":[],"assumptions":[],"excluded":[]}',
  input_revision INTEGER NOT NULL DEFAULT 1,
  decided_revision INTEGER NOT NULL DEFAULT 0,
  retry_granted INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  last_event_seq INTEGER NOT NULL DEFAULT 0,
  min_event_seq INTEGER NOT NULL DEFAULT 1
);
"#,
            )
            .unwrap();
            let ts = now_rfc3339();
            conn.execute(
                "INSERT INTO problems(id, title, target, status, created_at, updated_at)
                 VALUES ('legacy', '旧库题目', '旧目标', 'waiting_user', ?1, ?1)",
                rusqlite::params![ts],
            )
            .unwrap();
        }
        let store = Store::open(dir.path(), None).unwrap();
        let columns: Vec<String> = {
            let conn = Connection::open(dir.path().join("baton.db")).unwrap();
            let mut stmt = conn.prepare("PRAGMA table_info(problems)").unwrap();
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            rows
        };
        assert!(
            columns.iter().any(|c| c == "model_retry_count"),
            "migration must add model_retry_count: {columns:?}"
        );
        let legacy = store
            .get_problem_record("legacy")
            .await
            .unwrap()
            .expect("legacy row still readable");
        assert_eq!(store.model_retry_count("legacy").await.unwrap(), 0);
        assert_eq!(legacy.title, "旧库题目");

        store
            .with_tx(|tx| {
                tx.execute(
                    "UPDATE problems SET model_retry_count=4 WHERE id='legacy'",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        drop(store);
        let reopened = Store::open(dir.path(), None).unwrap();
        let after = reopened
            .get_problem_record("legacy")
            .await
            .unwrap()
            .expect("legacy row after reopen");
        assert_eq!(after.id, "legacy");
        let after_count = reopened.model_retry_count("legacy").await.unwrap();
        assert_eq!(
            after_count, 4,
            "retry count must survive reopening the same data dir"
        );
    }

    #[tokio::test]
    async fn event_retention_reports_history_expired() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path(), Some(2)).unwrap();
        let now = now_rfc3339();
        let rec = sample_problem("p1", &now);
        store.create_problem(&rec, &[]).await.unwrap();
        for i in 0..4 {
            let now = now_rfc3339();
            store
                .with_tx(|tx| {
                    Store::append_event_tx(tx, "p1", "test", json!({"i": i}), Some(2), &now)?;
                    Ok(())
                })
                .await
                .unwrap();
        }
        let err = store.list_events("p1", 0).await.unwrap_err();
        assert_eq!(err.code, "history_expired");
        let ok = store.list_events("p1", 3).await.unwrap();
        assert_eq!(ok.events.len(), 2);
        assert_eq!(ok.min_seq, 4);
    }
}

#[cfg(test)]
mod state_v2_tests {
    use super::*;
    use tempfile::TempDir;

    fn record(id: &str, now: &str) -> ProblemRecord {
        ProblemRecord {
            id: id.to_string(),
            request_id: Some(format!("req_{id}")),
            request_hash: Some("hash".into()),
            title: "state v2".into(),
            target: "goal".into(),
            target_revision: 1,
            status: ProblemStatus::Running,
            control_version: 1,
            control_epoch: 0,
            waiting: None,
            outcome: None,
            completion: None,
            private_markers: vec![],
            budget: BudgetState::initial(None, None, now),
            usage: UsageView::default(),
            state: FactState::default(),
            input_revision: 1,
            decided_revision: 0,
            retry_granted: false,
            created_at: now.to_string(),
            updated_at: now.to_string(),
            last_event_seq: 0,
            min_event_seq: 1,
        }
    }

    fn actor_strict() -> KnowledgeActor<'static> {
        KnowledgeActor {
            actor_type: "model",
            actor_id: "workflow",
            component: "workflow",
            round: Some(1),
            run_id: Some("run_test"),
            request_id: None,
            reason: None,
            strict_evidence: true,
            change_set_id: None,
        }
    }

    fn legacy_actor() -> KnowledgeActor<'static> {
        KnowledgeActor {
            actor_type: "model",
            actor_id: "workflow",
            component: "workflow",
            round: Some(1),
            run_id: Some("run_test"),
            request_id: None,
            reason: None,
            strict_evidence: false,
            change_set_id: None,
        }
    }

    fn input(text: &str, refs: &[&str]) -> KnowledgeInput {
        KnowledgeInput {
            text: text.to_string(),
            evidence_refs: refs.iter().map(|s| s.to_string()).collect(),
            confidence: Some("medium".to_string()),
            verify_by: None,
        }
    }

    async fn store_with_problem(id: &str) -> (Arc<Store>, TempDir, String) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path(), None).unwrap();
        let now = now_rfc3339();
        store
            .create_problem(&record(id, &now), &[])
            .await
            .expect("create problem");
        (store, dir, now)
    }

    async fn add_message(store: &Store, problem_id: &str, id: &str) {
        let now = now_rfc3339();
        store
            .with_tx(|tx| {
                tx.execute(
                    "INSERT INTO messages(id, problem_id, kind, content, created_at) VALUES (?1,?2,'note','evidence',?3)",
                    params![id, problem_id, now],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn add_material_row(
        store: &Store,
        problem_id: &str,
        id: &str,
        version_no: i64,
        sha: &str,
    ) {
        let now = now_rfc3339();
        let pid = problem_id.to_string();
        let id = id.to_string();
        let sha = sha.to_string();
        store
            .with_tx(move |tx| {
                tx.execute(
                    "INSERT INTO materials(id, problem_id, version_no, filename, sha256, size, kind, mime, share_allowed, probe_json, created_at)
                     VALUES (?1,?2,?3,'same.bin',?4,10,'binary','application/octet-stream',0,'{}',?5)",
                    params![id, pid, version_no, sha, now],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn legacy_lists_are_add_only_and_never_invalidate_missing_items() {
        let (store, _dir, _now) = store_with_problem("p1").await;
        add_message(&store, "p1", "msg_1").await;
        let refs = vec!["message:msg_1".to_string()];
        store
            .with_tx(|tx| {
                let now = now_rfc3339();
                sync_knowledge_from_lists_tx(
                    tx,
                    "p1",
                    &["old fact".to_string()],
                    &["old assumption".to_string()],
                    &["old excluded".to_string()],
                    &refs,
                    Some(1),
                    Some("run1"),
                    &now,
                )
            })
            .await
            .unwrap();
        // Second legacy round only mentions a new fact; old items must remain
        // active (no inference of supersession from a truncated/partial list).
        store
            .with_tx(|tx| {
                let now = now_rfc3339();
                sync_knowledge_from_lists_tx(
                    tx,
                    "p1",
                    &["new fact".to_string()],
                    &[],
                    &[],
                    &refs,
                    Some(2),
                    Some("run2"),
                    &now,
                )
            })
            .await
            .unwrap();
        let items = store.load_knowledge_items("p1").await.unwrap();
        assert_eq!(items.len(), 4);
        for text in ["old fact", "old assumption", "old excluded", "new fact"] {
            let item = items.iter().find(|i| i.text == text).unwrap();
            assert_eq!(item.lifecycle, "active", "{text} must stay active");
            assert_eq!(item.status, "active");
        }
    }

    #[tokio::test]
    async fn exact_text_identity_never_uses_normalized_merge() {
        let (store, _dir, _now) = store_with_problem("p2").await;
        let actor = legacy_actor();
        let texts = ["1.2", "12", "Alpha!", "alpha", "Alpha "];
        let mut ids = BTreeSet::new();
        store
            .with_tx(|tx| {
                let now = now_rfc3339();
                for text in texts {
                    let mutation = add_knowledge_item_tx(
                        tx,
                        "p2",
                        "fact",
                        &input(text, &[]),
                        "active",
                        &actor,
                        &now,
                    )?;
                    ids.insert(mutation.knowledge_id);
                }
                // Exact repeat reuses identity and writes no new revision when
                // evidence is identical.
                let repeat = add_knowledge_item_tx(
                    tx,
                    "p2",
                    "fact",
                    &input("1.2", &[]),
                    "active",
                    &actor,
                    &now,
                )?;
                assert!(!repeat.created);
                assert!(!repeat.changed);
                assert_eq!(repeat.revision, 1);
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            ids.len(),
            5,
            "no punctuation/case/number normalization merge"
        );
        let items = store.load_knowledge_items("p2").await.unwrap();
        assert_eq!(items.len(), 5);
        assert!(items.iter().any(|i| i.text == "1.2"));
        assert!(items.iter().any(|i| i.text == "12"));
        assert!(items.iter().any(|i| i.text == "Alpha!"));
        assert!(items.iter().any(|i| i.text == "alpha"));
        let alpha_upper = items.iter().find(|i| i.text == "Alpha!").unwrap();
        let history = store
            .list_knowledge_revisions("p2", &alpha_upper.id)
            .await
            .unwrap();
        assert_eq!(history.len(), 1);
    }

    #[tokio::test]
    async fn batch_failure_rolls_back_revisions_evidence_projection_and_changes() {
        let (store, _dir, _now) = store_with_problem("p3").await;
        add_message(&store, "p3", "msg_a").await;
        let id = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                Ok(add_knowledge_item_tx(
                    tx,
                    "p3",
                    "fact",
                    &input("initial claim", &["message:msg_a"]),
                    "active",
                    &actor_strict(),
                    &now,
                )?
                .knowledge_id)
            })
            .await
            .unwrap();
        let before = store.list_state_changes("p3", None, 200).await.unwrap();
        let before_items = store.load_knowledge_items("p3").await.unwrap();
        let before_evidence = store
            .list_knowledge_evidence_revision("p3", &id, 1)
            .await
            .unwrap();
        // Inject failure after a mutation inside the same transaction.
        let result: AppResult<()> = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                retract_knowledge_tx(tx, "p3", &id, &actor_strict(), &now)?;
                Err(AppError::conflict("injected_failure", "simulated failure"))
            })
            .await;
        assert!(result.is_err());
        let after = store.list_state_changes("p3", None, 200).await.unwrap();
        assert_eq!(after.changes.len(), before.changes.len());
        assert_eq!(after.as_of_change_seq, before.as_of_change_seq);
        let after_items = store.load_knowledge_items("p3").await.unwrap();
        assert_eq!(after_items.len(), before_items.len());
        assert_eq!(after_items[0].lifecycle, "active");
        assert_eq!(after_items[0].revision, 1);
        assert_eq!(
            store
                .list_knowledge_evidence_revision("p3", &id, 1)
                .await
                .unwrap(),
            before_evidence
        );

        // Successful retract then produces revision 2, keeping evidence.
        store
            .with_tx(|tx| {
                let now = now_rfc3339();
                retract_knowledge_tx(tx, "p3", &id, &actor_strict(), &now)?;
                Ok(())
            })
            .await
            .unwrap();
        let history = store.list_knowledge_revisions("p3", &id).await.unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].lifecycle, "active");
        assert_eq!(history[1].lifecycle, "retracted");
        assert_eq!(history[1].revision, 2);
        let rev2_evidence = store
            .list_knowledge_evidence_revision("p3", &id, 2)
            .await
            .unwrap();
        assert_eq!(rev2_evidence.len(), 1);
        let changes = store.list_state_changes("p3", None, 200).await.unwrap();
        assert!(changes
            .changes
            .iter()
            .any(|c| c.change_type == "knowledge_retracted"));
    }

    #[tokio::test]
    async fn material_versions_are_isolated_in_evidence_and_scope() {
        let (store, _dir, _now) = store_with_problem("p4").await;
        add_material_row(&store, "p4", "mat_v1", 1, "sha_v1").await;
        add_material_row(&store, "p4", "mat_v2", 2, "sha_v2").await;
        let id = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                Ok(add_knowledge_item_tx(
                    tx,
                    "p4",
                    "fact",
                    &input("same text", &["material:mat_v1"]),
                    "active",
                    &actor_strict(),
                    &now,
                )?
                .knowledge_id)
            })
            .await
            .unwrap();
        let m2 = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                add_knowledge_item_tx(
                    tx,
                    "p4",
                    "fact",
                    &input("same text", &["material:mat_v2"]),
                    "active",
                    &actor_strict(),
                    &now,
                )
            })
            .await
            .unwrap();
        // Different material versions are different identities even when the
        // text is identical (§4.3 / T05).
        assert_ne!(m2.knowledge_id, id);
        assert!(m2.created);
        assert_eq!(m2.revision, 1);
        let rev1 = store
            .list_knowledge_evidence_revision("p4", &id, 1)
            .await
            .unwrap();
        assert_eq!(rev1.len(), 1);
        assert_eq!(rev1[0]["id"], "mat_v1");
        assert_eq!(rev1[0]["source_revision"], "v1:sha_v1");
        let m2_evidence = store
            .list_knowledge_evidence_revision("p4", &m2.knowledge_id, 1)
            .await
            .unwrap();
        assert_eq!(m2_evidence.len(), 1);
        assert_eq!(m2_evidence[0]["id"], "mat_v2");
        assert_eq!(m2_evidence[0]["source_revision"], "v2:sha_v2");
        let items = store.load_knowledge_items("p4").await.unwrap();
        assert_eq!(items.len(), 2);
        let first = items.iter().find(|i| i.id == id).unwrap();
        assert_eq!(
            first.material_scope["materials"].as_array().unwrap().len(),
            1
        );
        let second = items.iter().find(|i| i.id == m2.knowledge_id).unwrap();
        assert_eq!(
            second.material_scope["materials"].as_array().unwrap().len(),
            1
        );
        // Repeating exactly the same material reference reuses that identity.
        let repeat = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                add_knowledge_item_tx(
                    tx,
                    "p4",
                    "fact",
                    &input("same text", &["material:mat_v2"]),
                    "active",
                    &actor_strict(),
                    &now,
                )
            })
            .await
            .unwrap();
        assert_eq!(repeat.knowledge_id, m2.knowledge_id);
        assert!(!repeat.changed);
        // Another text with no evidence has unknown scope (never project_only).
        let no_scope = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                add_knowledge_item_tx(
                    tx,
                    "p4",
                    "assumption",
                    &input("guess", &[]),
                    "active",
                    &actor_strict(),
                    &now,
                )
            })
            .await
            .unwrap();
        let items = store.load_knowledge_items("p4").await.unwrap();
        let guess = items
            .iter()
            .find(|i| i.id == no_scope.knowledge_id)
            .unwrap();
        assert_eq!(guess.material_scope["kind"], "unknown");
    }

    #[tokio::test]
    async fn retract_and_supersede_never_reactivate_revoked_history() {
        let (store, _dir, _now) = store_with_problem("p5").await;
        let (alpha, beta) = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                let actor = legacy_actor();
                let a = add_knowledge_item_tx(
                    tx,
                    "p5",
                    "fact",
                    &input("alpha", &[]),
                    "active",
                    &actor,
                    &now,
                )?
                .knowledge_id;
                let b = add_knowledge_item_tx(
                    tx,
                    "p5",
                    "fact",
                    &input("beta", &[]),
                    "active",
                    &actor,
                    &now,
                )?
                .knowledge_id;
                Ok((a, b))
            })
            .await
            .unwrap();
        // Conflict: new text collides with another active record -> whole
        // operation rejects and old record stays active.
        let failed = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                supersede_knowledge_tx(tx, "p5", &alpha, &input("beta", &[]), &legacy_actor(), &now)
            })
            .await;
        assert!(failed.is_err());
        let items = store.load_knowledge_items("p5").await.unwrap();
        let alpha_item = items.iter().find(|i| i.id == alpha).unwrap();
        assert_eq!(alpha_item.lifecycle, "active");
        assert_eq!(alpha_item.revision, 1);
        assert!(!items.iter().any(|i| i.text == "beta" && i.id != beta));

        // Valid supersede links both directions.
        let (new_item, old_item) = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                supersede_knowledge_tx(
                    tx,
                    "p5",
                    &alpha,
                    &input("gamma", &[]),
                    &legacy_actor(),
                    &now,
                )
            })
            .await
            .unwrap();
        assert!(new_item.created);
        assert!(old_item.changed);
        let old_history = store.list_knowledge_revisions("p5", &alpha).await.unwrap();
        assert_eq!(old_history.last().unwrap().lifecycle, "superseded");
        assert_eq!(
            old_history.last().unwrap().superseded_by.as_deref(),
            Some(new_item.knowledge_id.as_str())
        );
        let item = store.load_knowledge_items("p5").await.unwrap();
        let new_view = item.iter().find(|i| i.id == new_item.knowledge_id).unwrap();
        assert_eq!(new_view.supersedes.as_deref(), Some(alpha.as_str()));
        assert_eq!(new_view.lifecycle, "active");

        // Ordinary re-add of superseded text is rejected.
        let err = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                add_knowledge_item_tx(
                    tx,
                    "p5",
                    "fact",
                    &input("alpha", &[]),
                    "active",
                    &legacy_actor(),
                    &now,
                )
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "knowledge_reactivation_required");
        // Explicit retract, then legacy list still containing the text conflicts.
        store
            .with_tx(|tx| {
                let now = now_rfc3339();
                retract_knowledge_tx(tx, "p5", &new_item.knowledge_id, &legacy_actor(), &now)?;
                Ok(())
            })
            .await
            .unwrap();
        let err = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                sync_knowledge_from_lists_tx(
                    tx,
                    "p5",
                    &["gamma".to_string()],
                    &[],
                    &[],
                    &[],
                    Some(2),
                    Some("run2"),
                    &now,
                )
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "knowledge_reactivation_required");
        let items = store.load_knowledge_items("p5").await.unwrap();
        let gamma = items
            .iter()
            .find(|i| i.id == new_item.knowledge_id)
            .unwrap();
        assert_eq!(gamma.lifecycle, "retracted");
    }

    #[tokio::test]
    async fn cross_problem_and_missing_evidence_refs_reject_without_partial_writes() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path(), None).unwrap();
        let now = now_rfc3339();
        store
            .create_problem(&record("pa", &now), &[])
            .await
            .unwrap();
        store
            .create_problem(&record("pb", &now), &[])
            .await
            .unwrap();
        add_message(&store, "pb", "msg_b").await;
        let before = store.load_knowledge_items("pa").await.unwrap();
        let err = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                add_knowledge_item_tx(
                    tx,
                    "pa",
                    "fact",
                    &input("cross", &["message:msg_b"]),
                    "active",
                    &actor_strict(),
                    &now,
                )
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid_evidence_ref");
        let err = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                add_knowledge_item_tx(
                    tx,
                    "pa",
                    "fact",
                    &input("missing", &["message:no_such"]),
                    "active",
                    &actor_strict(),
                    &now,
                )
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid_evidence_ref");
        assert_eq!(
            store.load_knowledge_items("pa").await.unwrap().len(),
            before.len()
        );
    }

    #[tokio::test]
    async fn project_revisions_are_immutable_and_copy_previous_definition() {
        let (store, _dir, now) = store_with_problem("p6").await;
        let rev1 = store.load_project_revision("p6").await.unwrap().unwrap();
        assert_eq!(rev1.revision, 1);
        assert_eq!(rev1.objective, "goal");
        store
            .with_tx(|tx| {
                tx.execute(
                    "UPDATE problems SET target='new goal', target_revision=2 WHERE id='p6'",
                    [],
                )?;
                insert_project_revision_tx(
                    tx,
                    "p6",
                    2,
                    "state v2",
                    "new goal",
                    Some(1),
                    "user",
                    "local",
                    Some("target updated"),
                    &now,
                )
            })
            .await
            .unwrap();
        let revisions = store.list_project_revisions("p6").await.unwrap();
        assert_eq!(revisions.len(), 2);
        assert_eq!(revisions[0].objective, "goal");
        assert_eq!(revisions[1].objective, "new goal");
        assert_eq!(revisions[1].previous_revision, Some(1));
        let current = store.load_project_revision("p6").await.unwrap().unwrap();
        assert_eq!(current.revision, 2);
        assert_eq!(current.objective, "new goal");

        // Re-proposing the same text under a new project revision creates a
        // new identity; old knowledge stays bound to the old revision.
        let (old_id, new_id) = store
            .with_tx(|tx| {
                let actor = legacy_actor();
                let now = now_rfc3339();
                // Simulate the pre-update item.
                tx.execute("UPDATE problems SET target_revision=1 WHERE id='p6'", [])?;
                let old = add_knowledge_item_tx(
                    tx,
                    "p6",
                    "fact",
                    &input("carried fact", &[]),
                    "active",
                    &actor,
                    &now,
                )?;
                tx.execute("UPDATE problems SET target_revision=2 WHERE id='p6'", [])?;
                let new = add_knowledge_item_tx(
                    tx,
                    "p6",
                    "fact",
                    &input("carried fact", &[]),
                    "active",
                    &actor,
                    &now,
                )?;
                Ok((old.knowledge_id, new.knowledge_id))
            })
            .await
            .unwrap();
        assert_ne!(old_id, new_id);
        let items = store.load_knowledge_items("p6").await.unwrap();
        let old = items.iter().find(|i| i.id == old_id).unwrap();
        let new = items.iter().find(|i| i.id == new_id).unwrap();
        assert_eq!(old.project_revision, 1);
        assert_eq!(new.project_revision, 2);
        assert_eq!(old.lifecycle, "active");
        assert_eq!(new.lifecycle, "active");
    }

    fn create_legacy_db(dir: &Path) {
        let conn = Connection::open(dir.join("baton.db")).unwrap();
        conn.execute_batch(
            r#"
CREATE TABLE problems (
  id TEXT PRIMARY KEY,
  request_id TEXT UNIQUE,
  request_hash TEXT,
  title TEXT NOT NULL,
  target TEXT NOT NULL,
  target_revision INTEGER NOT NULL DEFAULT 1,
  status TEXT NOT NULL,
  control_version INTEGER NOT NULL DEFAULT 1,
  control_epoch INTEGER NOT NULL DEFAULT 0,
  waiting_json TEXT,
  outcome TEXT,
  completion_json TEXT,
  private_markers_json TEXT NOT NULL DEFAULT '[]',
  budget_json TEXT NOT NULL DEFAULT '{}',
  usage_json TEXT NOT NULL DEFAULT '{}',
  cost_spent_usd REAL NOT NULL DEFAULT 0,
  workflow_calls INTEGER NOT NULL DEFAULT 0,
  external_calls INTEGER NOT NULL DEFAULT 0,
  state_json TEXT NOT NULL DEFAULT '{"facts":[],"assumptions":[],"excluded":[]}',
  input_revision INTEGER NOT NULL DEFAULT 1,
  decided_revision INTEGER NOT NULL DEFAULT 0,
  retry_granted INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  last_event_seq INTEGER NOT NULL DEFAULT 0,
  min_event_seq INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE knowledge_items (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  text TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'active',
  confidence TEXT NOT NULL DEFAULT 'medium',
  verify_by TEXT,
  created_round INTEGER,
  updated_round INTEGER,
  supersedes TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE TABLE knowledge_evidence (
  knowledge_id TEXT NOT NULL,
  evidence_kind TEXT NOT NULL,
  evidence_id TEXT NOT NULL,
  material_version_id TEXT,
  created_at TEXT NOT NULL,
  PRIMARY KEY (knowledge_id, evidence_kind, evidence_id)
);
"#,
        )
        .unwrap();
        let ts = "2026-01-01T00:00:00Z";
        conn.execute(
            "INSERT INTO problems(id, title, target, target_revision, status, state_json, created_at, updated_at)
             VALUES ('p1', '旧题', '旧目标', 3, 'waiting_user', '{\"facts\":[\"迁移事实\"],\"assumptions\":[],\"excluded\":[]}', ?1, ?1)",
            params![ts],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO problems(id, title, target, target_revision, status, state_json, created_at, updated_at)
             VALUES ('p2', '旧题二', '目标二', 1, 'running', '{\"facts\":[\"旧事实\",\"仅 JSON 事实\"],\"assumptions\":[],\"excluded\":[]}', ?1, ?1)",
            params![ts],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO knowledge_items(id, problem_id, kind, text, status, confidence, created_round, updated_round, created_at, updated_at)
             VALUES ('kn_old', 'p2', 'fact', '旧事实', 'superseded', 'high', 2, 3, ?1, ?1)",
            params![ts],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO knowledge_evidence(knowledge_id, evidence_kind, evidence_id, created_at)
             VALUES ('kn_old', 'report', 'rep_old', ?1)",
            params![ts],
        )
        .unwrap();
        // Pre-FK orphan reference: must be preserved in a restricted list.
        conn.execute(
            "INSERT INTO knowledge_evidence(knowledge_id, evidence_kind, evidence_id, created_at)
             VALUES ('missing_kn', 'report', 'rep_orphan', ?1)",
            params![ts],
        )
        .unwrap();
    }

    #[tokio::test]
    async fn migration_baselines_versions_revisions_evidence_and_history() {
        let dir = TempDir::new().unwrap();
        create_legacy_db(dir.path());
        let store = Store::open(dir.path(), None).unwrap();
        let raw = Connection::open(dir.path().join("baton.db")).unwrap();
        let version: i64 = raw
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        drop(raw);

        // Project baseline is the observed target_revision (3), never fake 1..2.
        let revs = store.list_project_revisions("p1").await.unwrap();
        assert_eq!(revs.len(), 1);
        assert_eq!(revs[0].revision, 3);
        assert_eq!(revs[0].actor_type, "migration");
        assert_eq!(revs[0].scope["kind"], "unknown");

        // JSON-only fact imported as unverified claim bound to project rev 3.
        let p1_record = store.get_problem_record("p1").await.unwrap().unwrap();
        assert!(p1_record.state.facts.is_empty());
        assert!(p1_record.state.claims.iter().any(|c| c == "迁移事实"));
        let p1_items = store.load_knowledge_items("p1").await.unwrap();
        assert_eq!(p1_items.len(), 1);
        assert_eq!(p1_items[0].text, "迁移事实");
        assert_eq!(p1_items[0].nature, "claim");
        assert_eq!(p1_items[0].verification, "unverified");
        assert_eq!(p1_items[0].lifecycle, "active");
        assert_eq!(p1_items[0].project_revision, 3);
        assert_eq!(p1_items[0].material_scope["kind"], "unknown");

        // Existing knowledge row preserved with its status and legacy evidence
        // bound to revision 1 as unresolved provenance.
        let p2_items = store.load_knowledge_items("p2").await.unwrap();
        assert_eq!(p2_items.len(), 2, "partial backfill keeps JSON-only rows");
        let old_item = p2_items.iter().find(|item| item.id == "kn_old").unwrap();
        assert_eq!(old_item.lifecycle, "superseded");
        assert_eq!(old_item.verification, "unverified");
        let json_only = p2_items
            .iter()
            .find(|item| item.text == "仅 JSON 事实")
            .expect("JSON-only fact imported");
        assert_eq!(json_only.lifecycle, "active");
        assert_eq!(json_only.verification, "unverified");
        let evidence = store
            .list_knowledge_evidence_revision("p2", "kn_old", 1)
            .await
            .unwrap();
        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0]["source_revision"], "unknown");
        assert_eq!(evidence[0]["relation"], "provenance");
        let anomalies: (String, String) = {
            let conn = Connection::open(dir.path().join("baton.db")).unwrap();
            conn.query_row(
                "SELECT anomaly_type, detail_json FROM migration_anomalies",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(anomalies.0, "orphan_knowledge_evidence");
        assert!(anomalies.1.contains("rep_orphan"), "{}", anomalies.1);

        // Migration audit baseline recorded; reopening does not duplicate it.
        let changes = store.list_state_changes("p2", None, 200).await.unwrap();
        assert!(changes
            .changes
            .iter()
            .any(|c| c.change_type == "schema_migrated" && c.migration_batch.is_some()));
        let before_changes = changes.changes.len();
        drop(store);
        let reopened = Store::open(dir.path(), None).unwrap();
        let again = reopened.list_state_changes("p2", None, 200).await.unwrap();
        assert_eq!(again.changes.len(), before_changes);
        assert_eq!(
            reopened
                .list_knowledge_revisions("p2", "kn_old")
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn migration_failure_rolls_back_and_retry_is_clean() {
        let dir = TempDir::new().unwrap();
        create_legacy_db(dir.path());
        {
            let conn = Connection::open(dir.path().join("baton.db")).unwrap();
            // A conflicting view makes CREATE TABLE knowledge_revisions fail
            // mid-migration, after earlier DDL statements inside the tx.
            conn.execute_batch("CREATE VIEW knowledge_revisions AS SELECT 1 AS revision;")
                .unwrap();
        }
        assert!(Store::open(dir.path(), None).is_err());
        {
            let conn = Connection::open(dir.path().join("baton.db")).unwrap();
            let version: i64 = conn
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap();
            assert_eq!(version, 0, "failed migration must not advance user_version");
            let state_changes_exists: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='state_changes'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(state_changes_exists, 0, "DDL inside tx must roll back");
            conn.execute_batch("DROP VIEW knowledge_revisions;")
                .unwrap();
        }
        let store = Store::open(dir.path(), None).unwrap();
        assert_eq!(store.list_project_revisions("p1").await.unwrap().len(), 1);
        let changes = store.list_state_changes("p1", None, 200).await.unwrap();
        let migrated = changes
            .changes
            .iter()
            .filter(|c| c.change_type == "schema_migrated")
            .count();
        assert_eq!(migrated, 1, "retry after rollback migrates exactly once");
    }

    #[tokio::test]
    async fn human_verification_requires_evidence_and_blocks_model_override() {
        let (store, _dir, _now) = store_with_problem("pv").await;
        add_message(&store, "pv", "msg_v").await;
        let id = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                Ok(add_knowledge_item_tx(
                    tx,
                    "pv",
                    "fact",
                    &input("verified claim", &["message:msg_v"]),
                    "active",
                    &actor_strict(),
                    &now,
                )?
                .knowledge_id)
            })
            .await
            .unwrap();
        let user_actor = KnowledgeActor {
            actor_type: "user",
            actor_id: "local",
            component: "engine",
            round: None,
            run_id: None,
            request_id: Some("req_v"),
            reason: Some("human check"),
            strict_evidence: true,
            change_set_id: None,
        };
        // Missing expected_revision -> 428.
        let err = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                verify_knowledge_tx(
                    tx,
                    "pv",
                    &id,
                    "verified",
                    "check",
                    &["message:msg_v".to_string()],
                    None,
                    &user_actor,
                    &now,
                )?;
                Ok(())
            })
            .await
            .unwrap_err();
        assert_eq!(err.status, 428);
        // No resolvable evidence -> conflict, no revision written.
        let err = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                verify_knowledge_tx(
                    tx,
                    "pv",
                    &id,
                    "verified",
                    "check",
                    &["source:freeform".to_string()],
                    Some(1),
                    &user_actor,
                    &now,
                )?;
                Ok(())
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "verification_evidence_required");
        // A judgment/derived object (conclusion) is provenance only and cannot
        // independently justify human verification.
        store
            .with_tx(|tx| {
                let now = now_rfc3339();
                tx.execute(
                    "INSERT INTO conclusions(id, problem_id, content, created_at) VALUES ('con_v','pv','claim conclusion',?1)",
                    params![now],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let err = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                verify_knowledge_tx(
                    tx,
                    "pv",
                    &id,
                    "verified",
                    "self-referential",
                    &["conclusion:con_v".to_string()],
                    Some(1),
                    &user_actor,
                    &now,
                )?;
                Ok(())
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "verification_evidence_required");
        // Valid verification -> revision 2, verified.
        store
            .with_tx(|tx| {
                let now = now_rfc3339();
                verify_knowledge_tx(
                    tx,
                    "pv",
                    &id,
                    "verified",
                    "confirmed by human",
                    &["message:msg_v".to_string()],
                    Some(1),
                    &user_actor,
                    &now,
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let items = store.load_knowledge_items("pv").await.unwrap();
        assert_eq!(items[0].verification, "verified");
        assert_eq!(items[0].revision, 2);
        // Model cannot retract or supersede human verification.
        let err = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                retract_knowledge_tx(tx, "pv", &id, &actor_strict(), &now)?;
                Ok(())
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "human_verification_protected");
        let err = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                supersede_knowledge_tx(
                    tx,
                    "pv",
                    &id,
                    &input("model replacement", &[]),
                    &actor_strict(),
                    &now,
                )?;
                Ok(())
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "human_verification_protected");
        let changes = store.list_state_changes("pv", None, 200).await.unwrap();
        assert!(changes
            .changes
            .iter()
            .any(|c| { c.change_type == "knowledge_verified" && c.actor_type == "user" }));

        // Same source cannot be both supports and contradicts in one revision:
        // changing the relation replaces the old row in the new revision.
        store
            .with_tx(|tx| {
                let now = now_rfc3339();
                verify_knowledge_tx(
                    tx,
                    "pv",
                    &id,
                    "disputed",
                    "later doubt",
                    &["message:msg_v".to_string()],
                    Some(2),
                    &user_actor,
                    &now,
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let rev3 = store
            .list_knowledge_evidence_revision("pv", &id, 3)
            .await
            .unwrap();
        assert_eq!(rev3.len(), 1);
        assert_eq!(rev3[0]["relation"], "contradicts");
        let history = store.list_knowledge_revisions("pv", &id).await.unwrap();
        assert_eq!(history.last().unwrap().verification, "disputed");
        assert_eq!(history.last().unwrap().material_scope["kind"], "unknown");
    }

    #[tokio::test]
    async fn kb_reference_is_context_only_and_cannot_verify_or_become_fact() {
        let (store, _dir, _now) = store_with_problem("pkb").await;
        let reference = store
            .record_kb_reference(
                "pkb",
                KbReferenceInput {
                    ref_id: Some("kbr1".to_string()),
                    catalog_id: "cat".to_string(),
                    kb_id: "ctfwiki:rsa".to_string(),
                    kb_revision: 3,
                    content_sha256: "abc123".to_string(),
                    release_id: "r17".to_string(),
                    relation: "context".to_string(),
                    applicability: "unknown".to_string(),
                    reason: Some("background".to_string()),
                    fingerprint_id: None,
                    run_id: None,
                    record_type: "cited".to_string(),
                    display_excerpt_sha256: None,
                    truncated: false,
                    legacy_unresolved: false,
                    display_excerpt: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(reference.ref_id, "kbr1");
        // A KB reference may be recorded but is context-only.
        let id = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                Ok(add_knowledge_item_tx(
                    tx,
                    "pkb",
                    "fact",
                    &input("rsa idea", &["kb_ref:kbr1"]),
                    "active",
                    &actor_strict(),
                    &now,
                )?
                .knowledge_id)
            })
            .await
            .unwrap();
        let evidence = store
            .list_knowledge_evidence_revision("pkb", &id, 1)
            .await
            .unwrap();
        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0]["relation"], "context");
        // KB background alone cannot satisfy human verification.
        let user_actor = KnowledgeActor {
            actor_type: "user",
            actor_id: "local",
            component: "engine",
            round: None,
            run_id: None,
            request_id: Some("req_kb"),
            reason: Some("kb only"),
            strict_evidence: true,
            change_set_id: None,
        };
        let err = store
            .with_tx(|tx| {
                let now = now_rfc3339();
                verify_knowledge_tx(
                    tx,
                    "pkb",
                    &id,
                    "verified",
                    "kb only",
                    &["kb_ref:kbr1".to_string()],
                    Some(1),
                    &user_actor,
                    &now,
                )?;
                Ok(())
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "verification_evidence_required");
        let problem_record = store.get_problem_record("pkb").await.unwrap().unwrap();
        assert!(problem_record.state.facts.is_empty());
        assert!(problem_record.state.claims.iter().any(|c| c == "rsa idea"));
        let changes = store.list_state_changes("pkb", None, 200).await.unwrap();
        assert!(changes
            .changes
            .iter()
            .any(|c| c.change_type == "kb_reference_recorded"));
        // Invalid relation is rejected.
        let err = store
            .record_kb_reference(
                "pkb",
                KbReferenceInput {
                    ref_id: Some("kbr2".to_string()),
                    catalog_id: "cat".to_string(),
                    kb_id: "ctfwiki:rsa".to_string(),
                    kb_revision: 3,
                    content_sha256: "abc123".to_string(),
                    release_id: "r17".to_string(),
                    relation: "supports".to_string(),
                    applicability: "unknown".to_string(),
                    reason: None,
                    fingerprint_id: None,
                    run_id: None,
                    record_type: "cited".to_string(),
                    display_excerpt_sha256: None,
                    truncated: false,
                    legacy_unresolved: false,
                    display_excerpt: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid_kb_relation");
        // A reference from another problem cannot be borrowed across problems.
        let dir2 = TempDir::new().unwrap();
        let other = Store::open(dir2.path(), None).unwrap();
        let now2 = now_rfc3339();
        other
            .create_problem(&record("pother", &now2), &[])
            .await
            .unwrap();
        let err = other
            .with_tx(|tx| {
                let now = now_rfc3339();
                add_knowledge_item_tx(
                    tx,
                    "pother",
                    "fact",
                    &input("cross kb", &["kb_ref:kbr1"]),
                    "active",
                    &actor_strict(),
                    &now,
                )
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid_evidence_ref");
    }

    #[tokio::test]
    async fn future_schema_version_is_opened_read_only_and_rejects_writes() {
        let (store, dir, _now) = store_with_problem("p7").await;
        drop(store);
        {
            let conn = Connection::open(dir.path().join("baton.db")).unwrap();
            conn.execute_batch("PRAGMA user_version = 99;").unwrap();
        }
        let store = Store::open(dir.path(), None).unwrap();
        assert!(store.is_read_only());
        let rec = store
            .get_problem_record("p7")
            .await
            .unwrap()
            .expect("read still allowed");
        assert_eq!(rec.id, "p7");
        let err = store
            .with_tx(|tx| {
                tx.execute("UPDATE problems SET title='x' WHERE id='p7'", [])?;
                Ok(())
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "schema_version_unsupported");
        assert_eq!(err.status, 409);
    }
}
