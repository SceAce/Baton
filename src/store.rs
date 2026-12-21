//! SQLite persistence for Baton V1.
//!
//! A single serialized connection keeps state transitions consistent: every
//! write runs in one transaction, appends its events in the same transaction,
//! and wakes SSE/coordinator/observer subscribers only after the commit.

use crate::error::{AppError, AppResult};
use crate::types::*;
use crate::util::{canonical_json, now_rfc3339, parse_rfc3339, sha256_hex};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex};

const SCHEMA: &str = r#"
PRAGMA foreign_keys = ON;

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

/// Bring an existing `baton.db` up to the current schema without losing data.
///
/// `CREATE TABLE IF NOT EXISTS` cannot add columns to an existing table, so
/// additive columns are checked with `PRAGMA table_info` and added with
/// `ALTER TABLE`. Each migration is idempotent and safe across restarts.
fn migrate_problem_columns(conn: &Connection) -> AppResult<()> {
    let columns: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(problems)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        out
    };
    if !columns.iter().any(|name| name == "model_retry_count") {
        conn.execute(
            "ALTER TABLE problems ADD COLUMN model_retry_count INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

impl Store {
    pub fn open(data_dir: &Path, event_retention: Option<usize>) -> AppResult<Arc<Self>> {
        std::fs::create_dir_all(data_dir)?;
        let db_path = data_dir.join("baton.db");
        let conn = Connection::open(&db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        migrate_problem_columns(&conn)?;
        let (event_tx, _) = broadcast::channel(1024);
        Ok(Arc::new(Self {
            conn: Mutex::new(conn),
            event_tx,
            event_retention,
            data_dir: data_dir.to_path_buf(),
            db_path,
        }))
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
        let mut guard = self.conn.lock().await;
        let before = guard.total_changes();
        let tx = guard.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        let after = guard.total_changes();
        drop(guard);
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
                if let Some((existing_id, existing_share)) = existing {
                    if mat.share_allowed && !existing_share {
                        tx.execute(
                            "UPDATE materials SET share_allowed=1 WHERE id=?1",
                            params![existing_id],
                        )?;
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
                ids.push(mat.id.clone());
                new_ids.push(mat.id.clone());
            }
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
            tx.execute(
                "UPDATE snapshots SET status=?1 WHERE id=?2",
                params![status, sid],
            )?;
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
                    assumptions: record.state.assumptions.clone(),
                    excluded: record.state.excluded.clone(),
                },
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
                tx.execute(
                    "UPDATE problems SET status='stopped', control_version=?1, waiting_json=NULL, updated_at=?2 WHERE id=?3 AND status='stopping'",
                    params![version + 1, now, pid],
                )?;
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
            tx.execute(
                "UPDATE problems SET status='stopped', control_version=?1, waiting_json=NULL, retry_granted=0, updated_at=?2 WHERE id=?3 AND status='stopping'",
                params![new_version, now, fin.problem_id],
            )?;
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
