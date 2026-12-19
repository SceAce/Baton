//! O — Observer: independent candidate observation and human decisions.
//!
//! The Observer reads reports that have not been observed yet (report text,
//! structured candidates and attempt logs), extracts flag-like candidates, and
//! stores them through [`Store::ingest_candidates`]. It never drives the
//! Workflow, never changes problem/task/report state, and never confirms or
//! excludes a candidate on the human's behalf: every candidate is surfaced for
//! a person to confirm or exclude.
//!
//! Detection is idempotent and crash-safe: each detection has a stable event
//! id derived from the report and the candidate's location, and a report is
//! only marked observed *after* its detections were ingested. Re-scanning a
//! report after a crash therefore replays the same event ids and produces no
//! new alerts.
//!
//! Candidate values, report text and log lines are untrusted data. They are
//! only parsed/stored/surfaced as plain text, are never executed, and are never
//! written to application tracing logs or echoed in error messages.

mod detect;

pub use detect::{
    detect_candidate_values, detect_candidates_in_text, sanitize_excerpt, TextCandidate,
    MAX_EXCERPT_CHARS, MAX_LOG_BYTES, MAX_LOG_LINES,
};

use crate::error::{AppError, AppResult};
use crate::store::{
    normalize_candidate_value, CandidateDetection, CandidateIngestResult, ObserverReportRow, Store,
};
use crate::types::{CandidateEvent, CandidateFinding};
use crate::util::safe_join;
use serde_json::json;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex;

/// Number of pending reports fetched per batch while draining the observer
/// backlog. Small enough to keep each transaction modest on large runs.
pub const PENDING_BATCH_LIMIT: usize = 100;

/// Summary of one [`ObserverService::process_pending`] pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObserverProcessReport {
    /// Reports that were fully observed and marked processed in this pass.
    pub reports_scanned: usize,
    /// Candidate detections handed to the store in this pass.
    pub detections: usize,
    /// Detections that created a new candidate.
    pub new_candidates: usize,
    /// Detections that added a new source to an existing candidate.
    pub merged_sources: usize,
    /// Detections whose event id had already been ingested (replay).
    pub skipped_replays: usize,
}

/// Result of replaying one explicit candidate event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateIngestOutcome {
    pub candidate_id: String,
    pub created: bool,
    pub merged_source: bool,
    pub skipped_replay: bool,
}

/// Observer service. Cheap to clone around the shared [`Store`]; `process_pending`
/// calls on the same service are serialized so repeated coordinator ticks do not
/// duplicate work.
pub struct ObserverService {
    pub(crate) store: Arc<Store>,
    scan_lock: Mutex<()>,
}

impl ObserverService {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            scan_lock: Mutex::new(()),
        }
    }

    /// Drain all pending reports: scan, ingest detections, then mark observed.
    ///
    /// The loop continues until no pending report remains. A report that fails
    /// to ingest (or whose processed mark fails) is *not* marked processed; the
    /// remaining reports in the same batch are still attempted best-effort, and
    /// the pass stops with an error carrying the counts already committed plus
    /// the failed report ids. Re-running the pass is safe: already-ingested
    /// event ids are reported as replays and no new alerts are emitted.
    ///
    /// Problem status is intentionally ignored: paused, stopped or waiting
    /// problems are scanned just like running ones.
    pub async fn process_pending(&self) -> AppResult<ObserverProcessReport> {
        let _guard = self.scan_lock.lock().await;
        let mut total = ObserverProcessReport::default();
        // Reports fully processed in this pass; used only as a defensive guard
        // against a store that fails to persist `observer_processed`.
        let mut completed: HashSet<String> = HashSet::new();
        let mut failed_ids: Vec<String> = Vec::new();
        let mut first_error: Option<AppError> = None;

        loop {
            let rows = self
                .store
                .list_observer_pending_reports(PENDING_BATCH_LIMIT)
                .await?;
            if rows.is_empty() {
                break;
            }

            let mut progressed = false;
            for row in &rows {
                if completed.contains(&row.report_id) || failed_ids.contains(&row.report_id) {
                    continue;
                }
                match self.process_report(row).await {
                    Ok(stats) => {
                        total.reports_scanned += 1;
                        total.detections += stats.detections;
                        total.new_candidates += stats.new_candidates;
                        total.merged_sources += stats.merged_sources;
                        total.skipped_replays += stats.skipped_replays;
                        completed.insert(row.report_id.clone());
                        progressed = true;
                    }
                    Err(err) => {
                        // Do not mark the report processed; continue with the
                        // rest of the batch so one bad report cannot starve the
                        // others, then stop and report the failure.
                        failed_ids.push(row.report_id.clone());
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                }
            }

            if let Some(err) = first_error {
                return Err(observer_failure(err, &total, &failed_ids));
            }
            if !progressed {
                // Every pending row in this batch was either already completed
                // or failed earlier. Stop instead of spinning forever.
                return Err(observer_failure(
                    AppError::internal("observer 未能推进待处理报告，请检查报告标记逻辑"),
                    &total,
                    &failed_ids,
                ));
            }
        }

        Ok(total)
    }

    /// Replay one explicit candidate event (used by the M1 demo, EC-06 and
    /// integration tests).
    ///
    /// * `event_id` and `value` must be non-empty; `problem_id` must exist and
    ///   every referenced task/report/material must belong to that problem.
    /// * The same `event_id` replayed again returns `skipped_replay = true` and
    ///   never emits a second alert.
    /// * A candidate already excluded by the human stays excluded: new sources
    ///   are retained silently and no `candidate_detected`/`candidate_updated`
    ///   event is emitted (the store enforces this).
    ///
    /// The Observer itself never notifies the human directly; the store emits
    /// events that the HTTP/SSE layer relays.
    pub async fn ingest_candidate_event(
        &self,
        event: CandidateEvent,
    ) -> AppResult<CandidateIngestOutcome> {
        let event = normalize_event(event);
        if event.event_id.is_empty() {
            return Err(AppError::bad_request(
                "invalid_event_id",
                "候选事件编号不能为空",
            ));
        }
        if normalize_candidate_value(&event.value).is_empty() {
            return Err(AppError::bad_request(
                "empty_candidate_value",
                "候选值不能为空",
            ));
        }

        // Validates problem existence plus task/report/material ownership in one
        // place. `attempt_id` is carried as provenance only; the store does not
        // validate it (see the Observer report for this limitation).
        self.store.validate_candidate_event_refs(&event).await?;

        let detection = detection_from_event(&event);
        let results = self
            .store
            .ingest_candidates(&event.problem_id, std::slice::from_ref(&detection))
            .await?;
        let first = results
            .into_iter()
            .next()
            .ok_or_else(|| AppError::internal("候选事件未产生入库结果"))?;
        Ok(CandidateIngestOutcome {
            candidate_id: first.candidate_id,
            created: first.created,
            merged_source: first.merged_source,
            skipped_replay: first.skipped_replay,
        })
    }

    /// Scan one report, ingest its detections and mark it processed.
    ///
    /// Order is deliberately ingest-then-mark: if the process crashes in
    /// between, the next pass replays the same event ids and emits nothing new.
    async fn process_report(&self, row: &ObserverReportRow) -> AppResult<ReportStats> {
        let data_dir = self.store.data_dir().to_path_buf();
        let detections = build_report_detections(row, &data_dir).await;
        let results = self
            .store
            .ingest_candidates(&row.problem_id, &detections)
            .await?;
        let stats = ReportStats::from_results(&detections, &results);
        let ids = [row.report_id.clone()];
        self.store.mark_observer_processed(&ids).await?;
        Ok(stats)
    }
}

#[derive(Clone, Debug, Default)]
struct ReportStats {
    detections: usize,
    new_candidates: usize,
    merged_sources: usize,
    skipped_replays: usize,
}

impl ReportStats {
    fn from_results(detections: &[CandidateDetection], results: &[CandidateIngestResult]) -> Self {
        let mut stats = Self {
            detections: detections.len(),
            ..Self::default()
        };
        for result in results {
            if result.created {
                stats.new_candidates += 1;
            }
            if result.merged_source {
                stats.merged_sources += 1;
            }
            if result.skipped_replay {
                stats.skipped_replays += 1;
            }
        }
        stats
    }
}

fn observer_failure(
    error: AppError,
    total: &ObserverProcessReport,
    failed_ids: &[String],
) -> AppError {
    // Only ids and counters are attached; never report/log text or candidate
    // values, which may contain secrets or private markers.
    let details = json!({
        "processed": {
            "reports_scanned": total.reports_scanned,
            "detections": total.detections,
            "new_candidates": total.new_candidates,
            "merged_sources": total.merged_sources,
            "skipped_replays": total.skipped_replays,
        },
        "failed_report_ids": failed_ids,
    });
    error.with_details(details)
}

// ---------------------------------------------------------------------------
// Report detection
// ---------------------------------------------------------------------------

/// Identifies one detection location inside a report for within-report dedupe.
///
/// The tuple mirrors the store's source identity: the same normalized value at
/// the same `(source_kind, line, log_path)` in the same report is one detection.
/// Summary/known/unknown/error/blocker repetitions and structured candidates
/// repeating report text therefore collapse into a single candidate event,
/// while log lines (or a report field vs. a log line) stay distinct.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DetectionKey {
    value: String,
    source_kind: String,
    line: Option<u32>,
    log_path: Option<String>,
}

fn detection_key(det: &CandidateDetection) -> DetectionKey {
    DetectionKey {
        value: normalize_candidate_value(&det.value),
        source_kind: det.source_kind.clone(),
        line: det.line,
        log_path: det.log_path.clone(),
    }
}

fn push_unique(
    detections: &mut Vec<CandidateDetection>,
    seen: &mut HashSet<DetectionKey>,
    det: CandidateDetection,
) {
    // Blank values (after store normalization) can never become candidates.
    if normalize_candidate_value(&det.value).is_empty() {
        return;
    }
    if seen.insert(detection_key(&det)) {
        detections.push(det);
    }
}

fn nonempty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

fn opt_trim(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn short_hash(value: &str) -> String {
    crate::util::sha256_hex(value.as_bytes())
        .chars()
        .take(12)
        .collect()
}

/// Build the ordered, deduplicated detections for one pending report.
///
/// Order matters only for the first source that creates a candidate:
/// 1. attempt log lines (line-level provenance; preferred first source),
/// 2. structured `CandidateFinding`s (kept even when not flag-like; a human
///    judges them; finding event ids are index based),
/// 3. free-text report fields: summary, each known item, each unknown item,
///    error and each blocker message.
///
/// Log read failures (missing file, directory, symlink, traversal, size cap)
/// are non-fatal: the report text is still scanned.
async fn build_report_detections(
    row: &ObserverReportRow,
    data_dir: &Path,
) -> Vec<CandidateDetection> {
    let mut detections: Vec<CandidateDetection> = Vec::new();
    let mut seen: HashSet<DetectionKey> = HashSet::new();
    let report_log_path = nonempty(row.log_path.as_deref());

    // 1. Attempt log.
    if let Some(rel) = report_log_path.as_deref() {
        if let Some(text) = read_log_text(data_dir, rel).await {
            for found in detect::scan_log_candidates(&text) {
                push_unique(&mut detections, &mut seen, log_detection(row, rel, &found));
            }
        }
    }

    // 2. Structured candidates. A finding's excerpt is preferred; the finding's
    //    location is appended to the excerpt when it is not already present (or
    //    the value is used when there is no excerpt), so the human still sees
    //    where the candidate came from.
    for (index, finding) in row.candidates.iter().enumerate() {
        if let Some(det) = finding_detection(row, index, finding, report_log_path.as_deref()) {
            push_unique(&mut detections, &mut seen, det);
        }
    }

    // 3. Free-text report fields. Each field is scanned line by line so the
    //    excerpt is the containing line rather than the whole field.
    let mut scan_field = |text: &str| {
        for found in detect_candidates_in_text(text) {
            let det = report_text_detection(row, &found, report_log_path.as_deref());
            push_unique(&mut detections, &mut seen, det);
        }
    };
    scan_field(&row.summary);
    for item in &row.known {
        scan_field(item);
    }
    for item in &row.unknown {
        scan_field(item);
    }
    if let Some(error) = row.error.as_deref() {
        scan_field(error);
    }
    for blocker in &row.blockers {
        scan_field(&blocker.message);
    }

    detections
}

/// A detection from a structured `CandidateFinding`.
///
/// The event id uses the finding index and a hash of the value, so re-scanning
/// the same report produces identical ids. Findings are retained even when the
/// value does not match the flag-like regex.
fn finding_detection(
    row: &ObserverReportRow,
    index: usize,
    finding: &CandidateFinding,
    log_path: Option<&str>,
) -> Option<CandidateDetection> {
    let value = finding.value.trim();
    if normalize_candidate_value(value).is_empty() {
        return None;
    }
    Some(CandidateDetection {
        event_id: format!(
            "auto:{}:finding:{}:{}",
            row.report_id,
            index,
            short_hash(value)
        ),
        value: value.to_string(),
        task_id: opt_trim(&row.task_id),
        attempt_id: opt_trim(&row.attempt_id),
        report_id: opt_trim(&row.report_id),
        log_path: log_path.map(str::to_string),
        line: None,
        excerpt: Some(finding_excerpt(finding, value)),
        material_version_ids: row.material_versions.clone(),
        source_kind: "report".to_string(),
    })
}

fn finding_excerpt(finding: &CandidateFinding, value: &str) -> String {
    let provided = finding
        .excerpt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let location = finding
        .location
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // Keep the report's own excerpt when given; surface the finding's location
    // in the excerpt unless it is already present there (the store has no
    // separate location column on a candidate source).
    let raw = match (provided, location) {
        (Some(excerpt), Some(loc)) if !excerpt.contains(loc) => format!("{excerpt} @ {loc}"),
        (Some(excerpt), _) => excerpt.to_string(),
        (None, Some(loc)) => format!("{value} @ {loc}"),
        (None, None) => value.to_string(),
    };
    sanitize_excerpt(&raw)
}

/// A detection from report free text. Report text is report-level, so `line` is
/// always `None`; the excerpt carries the containing line.
fn report_text_detection(
    row: &ObserverReportRow,
    found: &TextCandidate,
    log_path: Option<&str>,
) -> CandidateDetection {
    let value = found.value.trim().to_string();
    CandidateDetection {
        event_id: format!("auto:{}:report:{}", row.report_id, short_hash(&value)),
        value,
        task_id: opt_trim(&row.task_id),
        attempt_id: opt_trim(&row.attempt_id),
        report_id: opt_trim(&row.report_id),
        log_path: log_path.map(str::to_string),
        line: None,
        excerpt: Some(found.excerpt.clone()),
        material_version_ids: row.material_versions.clone(),
        source_kind: "report".to_string(),
    }
}

/// A detection from one attempt-log line.
fn log_detection(
    row: &ObserverReportRow,
    log_path: &str,
    found: &TextCandidate,
) -> CandidateDetection {
    let value = found.value.trim().to_string();
    CandidateDetection {
        event_id: format!(
            "auto:{}:log:{}:{}",
            row.report_id,
            found.line,
            short_hash(&value)
        ),
        value,
        task_id: opt_trim(&row.task_id),
        attempt_id: opt_trim(&row.attempt_id),
        report_id: opt_trim(&row.report_id),
        log_path: Some(log_path.to_string()),
        line: Some(found.line),
        excerpt: Some(found.excerpt.clone()),
        material_version_ids: row.material_versions.clone(),
        source_kind: "log".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Attempt log reading (untrusted filesystem data)
// ---------------------------------------------------------------------------

/// Read an attempt log relative to the store data directory.
///
/// Returns `None` (and the caller simply skips log scanning) when the path is
/// absolute or escapes the data dir, the target is not a regular file (this
/// rejects symlinks, directories and devices), the canonical path leaves the
/// data dir through a symlinked parent, or the file cannot be opened. At most
/// [`MAX_LOG_BYTES`] are read; invalid UTF-8 is decoded lossily.
async fn read_log_text(data_dir: &Path, rel: &str) -> Option<String> {
    let rel = rel.trim();
    if rel.is_empty() {
        return None;
    }
    let path = safe_join(data_dir, rel).ok()?;
    // symlink_metadata does not follow the final link: a symlink is not a
    // regular file and is rejected here.
    let meta = tokio::fs::symlink_metadata(&path).await.ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    // Defense in depth for symlinked parent directories: read only files whose
    // canonical location is still inside the data directory.
    let canon_base = tokio::fs::canonicalize(data_dir).await.ok()?;
    let canon_file = tokio::fs::canonicalize(&path).await.ok()?;
    if !canon_file.starts_with(&canon_base) {
        return None;
    }
    let file = tokio::fs::File::open(&canon_file).await.ok()?;
    let capacity = meta.len().min(MAX_LOG_BYTES) as usize;
    let mut bytes = Vec::with_capacity(capacity);
    let mut limited = file.take(MAX_LOG_BYTES);
    limited.read_to_end(&mut bytes).await.ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

// ---------------------------------------------------------------------------
// Explicit candidate event replay
// ---------------------------------------------------------------------------

/// Trim/normalize an explicit event before validation and ingestion.
fn normalize_event(mut event: CandidateEvent) -> CandidateEvent {
    event.event_id = event.event_id.trim().to_string();
    event.value = event.value.trim().to_string();
    event.task_id = nonempty(event.task_id.as_deref());
    event.attempt_id = nonempty(event.attempt_id.as_deref());
    event.report_id = nonempty(event.report_id.as_deref());
    event.log_path = nonempty(event.log_path.as_deref());
    event.excerpt = event
        .excerpt
        .as_deref()
        .map(sanitize_excerpt)
        .filter(|s| !s.is_empty());
    event.material_version_ids = event
        .material_version_ids
        .into_iter()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .collect();
    event.source_kind = normalize_source_kind(&event.source_kind);
    event
}

fn normalize_source_kind(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "event".to_string();
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "event" => "event".to_string(),
        "log" => "log".to_string(),
        "report" => "report".to_string(),
        // Unknown non-empty kinds are preserved as caller-supplied labels.
        _ => trimmed.to_string(),
    }
}

fn detection_from_event(event: &CandidateEvent) -> CandidateDetection {
    CandidateDetection {
        event_id: event.event_id.clone(),
        value: event.value.clone(),
        task_id: event.task_id.clone(),
        attempt_id: event.attempt_id.clone(),
        report_id: event.report_id.clone(),
        log_path: event.log_path.clone(),
        line: event.line,
        excerpt: event.excerpt.clone(),
        material_version_ids: event.material_version_ids.clone(),
        source_kind: event.source_kind.clone(),
    }
}

#[cfg(test)]
mod tests;
