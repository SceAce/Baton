//! Workflow decision rounds: fresh-session planning, transactional commit,
//! stale-target handling and model failure recovery.

use super::{context_digest_tx, AppState};
use crate::error::{AppError, AppResult};
use crate::privacy::sanitize_text;
use crate::store::{
    add_knowledge_item_tx, load_knowledge_items_tx, record_blocker_opened_tx,
    record_state_change_tx, retract_knowledge_tx, supersede_knowledge_tx,
    sync_knowledge_from_lists_tx, task_dedupe_key, KnowledgeActor, ProblemRecord, StateChangeInput,
};
use crate::types::*;
use crate::util::{new_id, now_rfc3339, truncate_chars};
use crate::workflow::{PlannerError, PlannerErrorKind};
use futures_util::StreamExt;
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Maximum number of characters of report content fed to the fingerprint
/// matcher (same order of magnitude as the embedding query bound). Keeping
/// technical keywords while bounding the input avoids MB-sized logs turning
/// into huge outbound queries.
pub(crate) const REPORT_FINGERPRINT_MAX_CHARS: usize = 8_000;
/// Maximum number of automatic retries after a retryable model failure
/// (`model_invalid`, `model_timeout`, `model_error`). The first attempt plus
/// this many retries gives at most six failed model attempts before the
/// problem waits for an explicit human retry.
pub(crate) const MAX_MODEL_AUTO_RETRIES: i64 = 5;
/// Bound for the human-readable error carried by `model_retry` events.
const MODEL_RETRY_EVENT_MESSAGE_MAX_CHARS: usize = 300;
const REPORT_FP_SUMMARY_MAX_CHARS: usize = 1_200;
const REPORT_FP_KNOWN_MAX_CHARS: usize = 2_400;
const REPORT_FP_UNKNOWN_MAX_CHARS: usize = 1_000;
const REPORT_FP_BLOCKER_MAX_CHARS: usize = 600;
const REPORT_FP_ERROR_MAX_CHARS: usize = 800;
/// Bounded byte prefix read when building a decision-context material excerpt.
const DECISION_EXCERPT_PREFIX_BYTES: usize = 1024 * 1024;

/// Clip to at most `max_chars` characters, adding an ellipsis when clipped.
fn clip_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn append_fp_part(
    out: &mut String,
    policy: &SharePolicy,
    label: &str,
    raw: &str,
    per_item: usize,
    max_total: usize,
) {
    let remaining = max_total.saturating_sub(out.chars().count());
    let label_chars = label.chars().count() + usize::from(!out.is_empty());
    if remaining <= label_chars {
        return;
    }
    let safe = sanitize_text(policy, raw);
    let trimmed = safe.trim();
    if trimmed.is_empty() {
        return;
    }
    let budget = per_item.min(remaining.saturating_sub(label_chars));
    if budget == 0 {
        return;
    }
    let clipped = clip_chars(trimmed, budget);
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(label);
    out.push_str(&clipped);
}

/// Build the bounded text used for automatic report fingerprint matching:
/// summary + known + unknown + blockers + error, sanitized with the share
/// policy so secrets/private markers/candidate values never leave the process
/// even for local-model or embedding queries.
pub(crate) fn report_fingerprint_text(report: &ReportView, policy: &SharePolicy) -> String {
    let mut out = String::new();
    append_fp_part(
        &mut out,
        policy,
        "summary: ",
        &report.summary,
        REPORT_FP_SUMMARY_MAX_CHARS,
        REPORT_FINGERPRINT_MAX_CHARS,
    );
    if let Some(title) = report.task_title.as_deref() {
        append_fp_part(
            &mut out,
            policy,
            "task: ",
            title,
            200,
            REPORT_FINGERPRINT_MAX_CHARS,
        );
    }
    for entry in &report.known {
        append_fp_part(
            &mut out,
            policy,
            "known: ",
            entry,
            REPORT_FP_KNOWN_MAX_CHARS,
            REPORT_FINGERPRINT_MAX_CHARS,
        );
    }
    for entry in &report.unknown {
        append_fp_part(
            &mut out,
            policy,
            "unknown: ",
            entry,
            REPORT_FP_UNKNOWN_MAX_CHARS,
            REPORT_FINGERPRINT_MAX_CHARS,
        );
    }
    for blocker in &report.blockers {
        let message = if blocker.code.trim().is_empty() {
            blocker.message.clone()
        } else {
            format!("{}: {}", blocker.code, blocker.message)
        };
        append_fp_part(
            &mut out,
            policy,
            "blocker: ",
            &message,
            REPORT_FP_BLOCKER_MAX_CHARS,
            REPORT_FINGERPRINT_MAX_CHARS,
        );
    }
    if let Some(error) = &report.error {
        append_fp_part(
            &mut out,
            policy,
            "error: ",
            error,
            REPORT_FP_ERROR_MAX_CHARS,
            REPORT_FINGERPRINT_MAX_CHARS,
        );
    }
    if out.chars().count() > REPORT_FINGERPRINT_MAX_CHARS {
        out = clip_chars(&out, REPORT_FINGERPRINT_MAX_CHARS);
    }
    out
}

/// Maximum concurrent report-fingerprint matching calls per batch. Bounded to
/// keep external embedding/QPS pressure modest while eliminating the
/// serial 4–8s gap before the next decision round.
const REPORT_FINGERPRINT_CONCURRENCY: usize = 4;

/// Generate `kind="report"` fingerprints for the supplied completed reports.
///
/// Deduplicated by `(kind="report", attempt_id)`, skips `TaskKind::Fingerprint`
/// reports (the executor already records a material `task` fingerprint for
/// them), respects `max_cost_usd` before external calls, counts usage, and
/// never aborts the caller on a per-report failure. Matching runs concurrently
/// (bounded by [`REPORT_FINGERPRINT_CONCURRENCY`]); results are persisted in
/// input order with deterministic ids/usage accounting. Newly created views are
/// appended to `snapshot.fingerprints` so the current decision context sees
/// them immediately.
pub(crate) async fn ensure_report_fingerprints(
    state: &Arc<AppState>,
    problem_id: &str,
    record: &ProblemRecord,
    snapshot: &mut ProblemState,
    reports: &[ReportView],
) -> usize {
    let policy = record.policy(&state.config.global_private_markers);
    let external = state.fingerprint.uses_external_backend();
    let task_kinds: HashMap<&str, TaskKind> = snapshot
        .tasks
        .iter()
        .map(|task| (task.id.as_str(), task.kind))
        .collect();
    let mut seen_attempts: HashSet<String> = snapshot
        .fingerprints
        .iter()
        .filter(|fp| fp.kind == "report")
        .filter_map(|fp| fp.attempt_id.clone())
        .collect();
    let mut jobs: Vec<(ReportView, String)> = Vec::new();
    for report in reports {
        if report.late || report.status != ReportStatus::Completed {
            continue;
        }
        if seen_attempts.contains(report.attempt_id.as_str()) {
            continue;
        }
        if task_kinds.get(report.task_id.as_str()).copied() == Some(TaskKind::Fingerprint) {
            continue;
        }
        let text = report_fingerprint_text(report, &policy);
        if text.trim().is_empty() {
            continue;
        }
        seen_attempts.insert(report.attempt_id.clone());
        jobs.push((report.clone(), text));
    }
    if jobs.is_empty() {
        return 0;
    }

    // External backends check the balance once before the concurrent batch;
    // embedding requests are small and the engine re-checks the limit right
    // after this function returns.
    let budget_blocked = if external {
        match state.store.get_problem_record(problem_id).await {
            Ok(Some(fresh)) => {
                let reached = super::limit_info(&fresh).cost_reached;
                if reached {
                    for (report, _) in &jobs {
                        tracing::info!(
                            problem_id = %problem_id,
                            attempt_id = %report.attempt_id,
                            "cost limit reached; skipping report fingerprint external call"
                        );
                    }
                }
                reached
            }
            _ => false,
        }
    } else {
        false
    };

    let mut results: Vec<(usize, FingerprintResult)> = if budget_blocked {
        let backend = state.fingerprint.backend_name();
        jobs.iter()
            .enumerate()
            .map(|(index, _)| {
                (
                    index,
                    FingerprintResult::failure(
                        ModuleStatus::Error,
                        backend.clone(),
                        "费用已达上限，未发起报告指纹嵌入请求",
                    ),
                )
            })
            .collect()
    } else {
        let fingerprint = state.fingerprint.clone();
        let policy_for_tasks = policy.clone();
        let task_inputs: Vec<(usize, String)> = jobs
            .iter()
            .enumerate()
            .map(|(index, (_, text))| (index, text.clone()))
            .collect();
        futures_util::stream::iter(task_inputs.into_iter().map(move |(index, text)| {
            let fingerprint = fingerprint.clone();
            let policy = policy_for_tasks.clone();
            async move {
                let result = fingerprint.match_text(&text, &policy).await;
                (index, result)
            }
        }))
        .buffer_unordered(REPORT_FINGERPRINT_CONCURRENCY)
        .collect()
        .await
    };
    results.sort_by_key(|(index, _)| *index);

    let mut created = 0usize;
    for (index, result) in results {
        let Some((report, _)) = jobs.get(index) else {
            continue;
        };
        let usage = result.usage.clone();
        let external_calls = result.external_calls;
        if usage.is_some() || external_calls > 0 {
            if let Err(err) = state
                .store
                .record_usage(problem_id, usage.as_ref(), external_calls)
                .await
            {
                tracing::warn!(
                    problem_id = %problem_id,
                    error = %err,
                    "failed to record report fingerprint usage"
                );
            }
        }
        let view = FingerprintView {
            id: new_id("fpr"),
            problem_id: problem_id.to_string(),
            material_id: None,
            kind: "report".to_string(),
            task_id: Some(report.task_id.clone()),
            attempt_id: Some(report.attempt_id.clone()),
            status: result.status,
            backend: result.backend,
            candidates: result.candidates,
            error: result.error,
            created_at: now_rfc3339(),
        };
        match state.store.add_report_fingerprint_if_absent(&view).await {
            Ok(true) => {
                snapshot.fingerprints.push(view);
                created += 1;
            }
            Ok(false) => {
                tracing::debug!(
                    problem_id = %problem_id,
                    attempt_id = %report.attempt_id,
                    "report fingerprint already recorded during backfill/round"
                );
            }
            Err(err) => {
                tracing::warn!(
                    problem_id = %problem_id,
                    attempt_id = %report.attempt_id,
                    error = %err,
                    "failed to persist report fingerprint"
                );
            }
        }
    }
    created
}

/// Backfill missing `kind="report"` fingerprints for historical completed,
/// processed reports of active problems (running / paused / waiting_user /
/// stopping). Used asynchronously on startup so existing problems (for
/// example a waiting problem created before automatic report fingerprints
/// existed) become visible in the fingerprint library without blocking boot.
pub(crate) async fn backfill_historical_report_fingerprints(state: &Arc<AppState>) -> usize {
    let mut total = 0usize;
    let problems = match state.store.list_active_problem_records().await {
        Ok(problems) => problems,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "report fingerprint backfill: failed to list active problems"
            );
            return 0;
        }
    };
    for problem in problems {
        if state.runtime.shutdown.is_cancelled() {
            break;
        }
        let loaded = match state
            .store
            .load_state_with_record(&problem.id, state.current_capabilities())
            .await
        {
            Ok(Some(pair)) => pair,
            Ok(None) => continue,
            Err(err) => {
                tracing::warn!(
                    problem_id = %problem.id,
                    error = %err,
                    "report fingerprint backfill: failed to load problem state"
                );
                continue;
            }
        };
        let (record, mut snapshot) = loaded;
        let can_backfill_pending = problem.status != ProblemStatus::Running;
        let task_kinds: HashMap<String, TaskKind> = snapshot
            .tasks
            .iter()
            .map(|task| (task.id.clone(), task.kind))
            .collect();
        let existing_attempts: HashSet<String> = snapshot
            .fingerprints
            .iter()
            .filter(|fp| fp.kind == "report")
            .filter_map(|fp| fp.attempt_id.clone())
            .collect();
        let reports: Vec<ReportView> = snapshot
            .reports
            .iter()
            .filter(|r| {
                !r.late
                    && r.status == ReportStatus::Completed
                    // Running problems may start a round concurrently that
                    // fingerprints pending reports itself; avoid double work
                    // there. Paused/waiting/stopping problems have no active
                    // round, so pending completed reports are safe to backfill.
                    && (can_backfill_pending || r.processed_round.is_some())
                    && task_kinds.get(r.task_id.as_str()).copied() != Some(TaskKind::Fingerprint)
                    && !existing_attempts.contains(r.attempt_id.as_str())
            })
            .cloned()
            .collect();
        if reports.is_empty() {
            continue;
        }
        let created =
            ensure_report_fingerprints(state, &problem.id, &record, &mut snapshot, &reports).await;
        if created > 0 {
            total += created;
            tracing::info!(
                problem_id = %problem.id,
                created,
                "backfilled historical report fingerprints"
            );
        }
    }
    total
}

pub(crate) struct RoundData {
    pub run_id: String,
    pub round_no: i64,
    pub target_revision: i64,
    pub input_revision: i64,
    pub control_epoch: i64,
    pub retry_granted: bool,
    pub report_ids: Vec<String>,
    pub message_ids: Vec<String>,
    pub context_digest: String,
    pub request_text: Option<String>,
    pub planning_reason: String,
}

struct CommitOutcome {
    committed: bool,
    tasks_created: usize,
    tasks_retried: usize,
    tasks_suppressed: usize,
}

pub(crate) async fn run_round(
    state: &Arc<AppState>,
    problem_id: &str,
    run_id: &str,
) -> AppResult<()> {
    // Pre-flight guard: if the only pending reports are missing-material
    // reports, suppress them deterministically instead of paying for a model
    // round. The coordinator normally does this, but reports can finalize in
    // the window between suppression and round start; looping here closes that
    // race so waiting on missing materials never calls the model.
    let (record, snapshot) = loop {
        if state.runtime.shutdown.is_cancelled() {
            return Ok(());
        }
        let Some((record, snapshot)) = state
            .store
            .load_state_with_record(problem_id, state.current_capabilities())
            .await?
        else {
            return Ok(());
        };
        if !matches!(
            record.status,
            ProblemStatus::Running | ProblemStatus::Paused
        ) {
            return Ok(());
        }
        // Time can elapse between the coordinator check and this round start;
        // never invoke the planner once a configured limit is reached.
        if let Some(reason) = super::limit_reason(&record) {
            let _ = super::transition_to_waiting(state, problem_id, reason).await?;
            return Ok(());
        }
        let pending_reports: Vec<&ReportView> = snapshot
            .reports
            .iter()
            .filter(|r| !r.late && r.processed_round.is_none())
            .collect();
        let pending_messages: Vec<&MessageView> = snapshot
            .messages
            .iter()
            .filter(|m| m.processed_round.is_none())
            .collect();
        let retry = record.retry_granted
            || pending_messages
                .iter()
                .any(|m| m.grant_retry || m.force_redo);
        if !pending_reports.is_empty()
            && pending_messages.is_empty()
            && !retry
            && pending_reports
                .iter()
                .all(|r| r.status == ReportStatus::WaitingMaterial)
        {
            let ids: Vec<String> = pending_reports.iter().map(|r| r.id.clone()).collect();
            super::suppress_waiting_reports(state, problem_id, &ids).await?;
            continue;
        }
        break (record, snapshot);
    };

    // Automatic report fingerprints: completed pending reports are fingerprinted
    // and matched against the knowledge base before the planner context is
    // built, so the new views are visible both in the decision context and in
    // the next state/API read. Failures never block the round.
    let (record, mut snapshot) = (record, snapshot);
    let completed_pending_reports: Vec<ReportView> = snapshot
        .reports
        .iter()
        .filter(|r| !r.late && r.processed_round.is_none() && r.status == ReportStatus::Completed)
        .cloned()
        .collect();
    if !completed_pending_reports.is_empty() {
        let _ = ensure_report_fingerprints(
            state,
            problem_id,
            &record,
            &mut snapshot,
            &completed_pending_reports,
        )
        .await;
    }

    // Report fingerprinting may make external embedding calls and push the
    // problem over its cost or wall-clock limit. Re-check before creating a
    // run row or invoking the planner; pending reports stay unprocessed.
    if let Some(fresh) = state.store.get_problem_record(problem_id).await? {
        if let Some(reason) = super::limit_reason(&fresh) {
            state.runtime.clear_batch_wait(problem_id);
            let _ = super::transition_to_waiting(state, problem_id, reason).await?;
            return Ok(());
        }
    }

    let pending_reports: Vec<&ReportView> = snapshot
        .reports
        .iter()
        .filter(|r| !r.late && r.processed_round.is_none())
        .collect();
    let pending_messages: Vec<&MessageView> = snapshot
        .messages
        .iter()
        .filter(|m| m.processed_round.is_none())
        .collect();
    let retry_granted = record.retry_granted
        || pending_messages
            .iter()
            .any(|m| m.grant_retry || m.force_redo);
    let context_input_revision = record.input_revision;
    let needs_planner = !pending_messages.is_empty()
        || !pending_reports.is_empty()
        || retry_granted
        || record.decided_revision < record.input_revision;
    if !needs_planner {
        return Ok(());
    }
    let report_ids: Vec<String> = pending_reports.iter().map(|r| r.id.clone()).collect();
    let message_ids: Vec<String> = pending_messages.iter().map(|m| m.id.clone()).collect();
    let planning_reason = if retry_granted {
        "retry"
    } else if !pending_messages.is_empty() {
        "new_messages"
    } else if !pending_reports.is_empty() {
        "new_reports"
    } else if record.decided_revision < record.input_revision {
        "initial_or_resume"
    } else {
        "scheduled"
    };
    let request_text = pending_messages
        .last()
        .map(|m| m.content.clone())
        .or_else(|| Some(record.target.clone()));

    let policy = record.policy(&state.config.global_private_markers);
    let context = build_decision_context(
        state,
        &snapshot,
        &record,
        &pending_reports,
        &pending_messages,
        &policy,
        planning_reason,
    )
    .await?;

    let target_revision = record.target_revision;
    let control_epoch = record.control_epoch;

    // Insert the run row and verify the captured state is still current.
    let insert_result = state
        .store
        .with_tx(|tx| {
            let current = tx
                .query_row(
                    "SELECT status, target_revision, control_epoch, control_version FROM problems WHERE id=?1",
                    params![problem_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, i64>(3)?,
                        ))
                    },
                )
                .optional()?;
            let Some((status, cur_target_rev, cur_epoch, _control_version)) = current else {
                return Ok(None);
            };
            if !matches!(status.as_str(), "running" | "paused")
                || cur_target_rev != target_revision
                || cur_epoch != control_epoch
            {
                return Ok(None);
            }
            let round_no: i64 = tx.query_row(
                "SELECT COALESCE(MAX(round_no),0)+1 FROM decision_runs WHERE problem_id=?1",
                params![problem_id],
                |r| r.get(0),
            )?;
            let digest = context_digest_tx(tx, problem_id)?;
            let now = now_rfc3339();
            tx.execute(
                "INSERT INTO decision_runs(id, problem_id, round_no, status, mode, target_revision, input_revision, control_epoch, retry_granted, report_ids_json, message_ids_json, started_at)
                 VALUES (?1,?2,?3,'running',?4,?5,?6,?7,?8,?9,?10,?11)",
                params![
                    run_id,
                    problem_id,
                    round_no,
                    state.planner.mode().as_str(),
                    target_revision,
                    context_input_revision,
                    control_epoch,
                    if retry_granted { 1 } else { 0 },
                    serde_json::to_string(&report_ids).unwrap_or_else(|_| "[]".into()),
                    serde_json::to_string(&message_ids).unwrap_or_else(|_| "[]".into()),
                    now,
                ],
            )?;
            tx.execute(
                "UPDATE problems SET workflow_calls=workflow_calls+1, updated_at=?1 WHERE id=?2",
                params![now, problem_id],
            )?;
            let event = crate::store::Store::append_event_tx(
                tx,
                problem_id,
                "round_started",
                json!({
                    "run_id": run_id,
                    "round_no": round_no,
                    "target_revision": target_revision,
                    "input_revision": context_input_revision,
                    "pending_reports": report_ids.len(),
                    "pending_messages": message_ids.len(),
                    "planning_reason": planning_reason,
                }),
                state.store.event_retention(),
                &now,
            )?;
            Ok(Some((round_no, digest, event, context_input_revision)))
        })
        .await?;

    let Some((round_no, context_digest, _event, captured_input_revision)) = insert_result else {
        return Ok(());
    };
    let round = RoundData {
        run_id: run_id.to_string(),
        round_no,
        target_revision,
        input_revision: captured_input_revision,
        control_epoch,
        retry_granted,
        report_ids,
        message_ids,
        context_digest,
        request_text,
        planning_reason: planning_reason.to_string(),
    };

    // A fresh session each round: one stateless planner call.
    let plan_result = state.planner.decide(&context).await;
    match plan_result {
        Err(err) => {
            let usage = err.usage.clone();
            handle_round_failure(state, &round, err, usage, None).await?;
        }
        Ok(result) => {
            let usage = result.usage.clone();
            let validation =
                validate_and_normalize_plan(result.output, state.config.max_tasks_per_round);
            match validation {
                Err(reason) => {
                    let err = PlannerError::invalid(format!("决策计划校验失败：{reason}"));
                    handle_round_failure(state, &round, err, Some(usage), None).await?;
                }
                Ok(plan) => match commit_round(state, &round, plan, usage.clone()).await {
                    Ok(outcome) => {
                        if outcome.committed {
                            tracing::info!(
                                problem_id = %problem_id,
                                run_id = %round.run_id,
                                round_no = round.round_no,
                                tasks_created = outcome.tasks_created,
                                tasks_retried = outcome.tasks_retried,
                                tasks_suppressed = outcome.tasks_suppressed,
                                "decision round committed"
                            );
                            if let Some(notify) = &state.config.faults.pause_after_round_commit {
                                // notify_one stores a permit so a test that
                                // awaits slightly later still observes it.
                                notify.notify_one();
                                state
                                    .config
                                    .faults
                                    .release_after_round_commit
                                    .notified()
                                    .await;
                            }
                        }
                    }
                    Err(err) => {
                        tracing::error!(problem_id = %problem_id, run_id = %run_id, error = %err, "commit_round failed");
                        let pe =
                            PlannerError::unavailable(format!("保存决策结果失败：{}", err.message));
                        handle_round_failure(state, &round, pe, Some(usage), None).await?;
                    }
                },
            }
        }
    }
    Ok(())
}

fn validate_and_normalize_plan(
    mut plan: PlanOutput,
    max_tasks: usize,
) -> Result<PlanOutput, String> {
    let clean_list = |list: Vec<String>, name: &str| -> Result<Vec<String>, String> {
        if list.len() > 300 {
            return Err(format!("{name} 条目过多（最多 300 项）"));
        }
        let mut out = Vec::new();
        for item in list {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                return Err(format!("{name} 包含空条目"));
            }
            if trimmed.chars().count() > 4000 {
                return Err(format!("{name} 单条内容过长"));
            }
            if !out.iter().any(|x| x == trimmed) {
                out.push(trimmed.to_string());
            }
        }
        Ok(out)
    };
    plan.facts = clean_list(plan.facts, "facts")?;
    plan.assumptions = clean_list(plan.assumptions, "assumptions")?;
    plan.excluded = clean_list(plan.excluded, "excluded")?;
    plan.conclusion = plan
        .conclusion
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());
    if let Some(c) = &plan.conclusion {
        if c.chars().count() > 20000 {
            return Err("conclusion 过长（最多 20000 字符）".into());
        }
    }
    if let Some(w) = &mut plan.waiting {
        w.code = w.code.trim().to_string();
        w.message = w.message.trim().to_string();
        if w.code.is_empty() || w.message.is_empty() {
            return Err("waiting 需要非空的 code 与 message".into());
        }
        if w.message.chars().count() > 2000 {
            return Err("waiting.message 过长".into());
        }
    }
    if plan.tasks.len() > max_tasks {
        return Err(format!("任务数超过上限（{}）", max_tasks));
    }
    for task in &mut plan.tasks {
        task.title = task.title.trim().to_string();
        if task.title.is_empty() {
            return Err("任务 title 不能为空".into());
        }
        if task.title.chars().count() > 200 {
            return Err("任务 title 过长（最多 200 字符）".into());
        }
        if task.input.is_null() {
            task.input = json!({});
        }
        if !task.input.is_object() {
            return Err(format!("任务 '{}' 的 input 必须是 JSON 对象", task.title));
        }
        if task.requirements.len() > 40 {
            return Err("任务的 requirements 过多".into());
        }
        for req in &mut task.requirements {
            req.name = req.name.trim().to_string();
            if req.name.is_empty() {
                return Err("任务 requirement 的 name 不能为空".into());
            }
            if req.name.chars().count() > 200 {
                return Err("任务 requirement 的 name 过长".into());
            }
            if let Some(sha) = &req.sha256 {
                let sha_trim = sha.trim().to_ascii_lowercase();
                if sha_trim.len() != 64 || !sha_trim.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err("任务 requirement 的 sha256 必须是 64 位十六进制".into());
                }
                req.sha256 = Some(sha_trim);
            }
        }
        if let Some(command) = task.input.get("command") {
            if task.kind == TaskKind::Shell {
                let Some(cmd) = command.as_str() else {
                    return Err("shell 任务的 command 必须是字符串".into());
                };
                if cmd.trim().is_empty() {
                    return Err("shell 任务的 command 不能为空".into());
                }
                if cmd.len() > 8000 {
                    return Err("shell 任务的 command 过长".into());
                }
            }
        }
        if task.kind == TaskKind::Shell
            && !task
                .input
                .get("command")
                .map(|v| v.is_string())
                .unwrap_or(false)
        {
            return Err("shell 任务必须提供字符串 command".into());
        }
    }
    Ok(plan)
}

/// Bounds for the read-only reference sections added to every decision
/// context. They keep the prompt bounded even when a problem accumulates many
/// fingerprints, conflicts or sources.
const DECISION_MAX_FINGERPRINTS: usize = 30;
const DECISION_MAX_CONFLICTS: usize = 20;
const DECISION_MAX_SOURCES: usize = 30;
const DECISION_EXTRA_CONTEXT_MAX_CHARS: usize = 32_000;

fn bounded_context_text(policy: &SharePolicy, raw: &str, max_chars: usize) -> String {
    let safe = sanitize_text(policy, raw);
    if max_chars == 0 {
        return String::new();
    }
    if safe.chars().count() <= max_chars {
        return safe;
    }
    let mut out: String = safe.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn opt_bounded_context_text(
    policy: &SharePolicy,
    raw: Option<&str>,
    max_chars: usize,
) -> Option<String> {
    raw.map(|text| bounded_context_text(policy, text, max_chars))
        .filter(|text| !text.is_empty())
}

fn decision_fingerprint_chars(item: &DecisionFingerprint) -> usize {
    let mut total = 0usize;
    for text in [
        item.filename.as_deref(),
        Some(item.kind.as_str()),
        Some(item.backend.as_str()),
        item.kb_id.as_deref(),
        item.title.as_deref(),
        item.source.as_deref(),
        item.excerpt.as_deref(),
        item.error.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        total = total.saturating_add(text.chars().count());
    }
    total
}

fn decision_conflict_chars(item: &DecisionConflict) -> usize {
    let mut total =
        item.key.chars().count() + item.status.chars().count() + item.message.chars().count();
    for side in &item.sides {
        for text in [
            Some(side.value.as_str()),
            Some(side.report_id.as_str()),
            Some(side.task_id.as_str()),
            side.task_title.as_deref(),
            Some(side.attempt_id.as_str()),
            Some(side.summary.as_str()),
        ]
        .into_iter()
        .flatten()
        {
            total = total.saturating_add(text.chars().count());
        }
        for version in &side.material_versions {
            total = total.saturating_add(version.chars().count());
        }
        for evidence in &side.evidence {
            total = total.saturating_add(evidence.chars().count());
        }
    }
    total
}

fn decision_source_chars(item: &DecisionSource) -> usize {
    let mut total = item.key.chars().count()
        + item
            .url
            .as_deref()
            .map(|value| value.chars().count())
            .unwrap_or(0)
        + item
            .title
            .as_deref()
            .map(|value| value.chars().count())
            .unwrap_or(0);
    for kind in &item.kinds {
        total = total.saturating_add(kind.chars().count());
    }
    for origin in &item.origins {
        total = total
            .saturating_add(origin.kind.chars().count())
            .saturating_add(origin.ref_id.chars().count())
            .saturating_add(
                origin
                    .label
                    .as_deref()
                    .map(|value| value.chars().count())
                    .unwrap_or(0),
            )
            .saturating_add(
                origin
                    .task_id
                    .as_deref()
                    .map(|value| value.chars().count())
                    .unwrap_or(0),
            );
        for version in &origin.material_versions {
            total = total.saturating_add(version.chars().count());
        }
    }
    total
}

/// Select the latest fingerprint per (material, kind), then flatten candidates
/// into bounded summaries. All strings are sanitized with the share policy and
/// candidate flag values are never included.
fn build_context_fingerprints(
    snapshot: &ProblemState,
    policy: &SharePolicy,
    used_chars: &mut usize,
) -> Vec<DecisionFingerprint> {
    let mut latest: HashMap<(String, String), String> = HashMap::new();
    for fp in &snapshot.fingerprints {
        // Report fingerprints have no material: keep the latest per task so
        // old attempts do not crowd out newer results. Other fingerprint kinds
        // keep the latest per material version.
        let key = if fp.kind == "report" {
            fp.task_id
                .clone()
                .map(|task_id| format!("task:{task_id}"))
                .unwrap_or_else(|| format!("fingerprint:{}", fp.id))
        } else {
            fp.material_id
                .clone()
                .unwrap_or_else(|| format!("fingerprint:{}", fp.id))
        };
        latest.insert((key, fp.kind.clone()), fp.id.clone());
    }
    let latest_ids: HashSet<String> = latest.into_values().collect();
    let mut seen_kb_ids: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for fp in &snapshot.fingerprints {
        // Only keep the latest fingerprint for each (material, kind) pair.
        if !latest_ids.contains(&fp.id) {
            continue;
        }
        let material = fp.material_id.as_ref().and_then(|id| {
            snapshot
                .materials
                .iter()
                .find(|material| &material.id == id)
        });
        let filename = material.map(|m| bounded_context_text(policy, &m.filename, 200));
        let kind = bounded_context_text(policy, &fp.kind, 20);
        let backend = bounded_context_text(policy, &fp.backend, 100);
        let safe_error = opt_bounded_context_text(policy, fp.error.as_deref(), 300);
        if fp.candidates.is_empty() {
            if out.len() >= DECISION_MAX_FINGERPRINTS {
                break;
            }
            let item = DecisionFingerprint {
                material_id: fp.material_id.clone(),
                material_version_id: fp.material_id.clone(),
                filename: filename.clone(),
                kind: kind.clone(),
                task_id: fp.task_id.clone(),
                backend: backend.clone(),
                status: fp.status,
                kb_id: None,
                title: None,
                score: None,
                source: None,
                excerpt: None,
                error: safe_error.clone(),
            };
            let chars = decision_fingerprint_chars(&item);
            if used_chars.saturating_add(chars) > DECISION_EXTRA_CONTEXT_MAX_CHARS {
                break;
            }
            *used_chars = used_chars.saturating_add(chars);
            out.push(item);
            continue;
        }
        for candidate in &fp.candidates {
            if out.len() >= DECISION_MAX_FINGERPRINTS {
                break;
            }
            // The same knowledge entry can be returned by several materials or
            // reports; expose it once per decision context so repeated matches
            // do not crowd out other candidates under the item/char budget.
            if !candidate.kb_id.trim().is_empty() && !seen_kb_ids.insert(candidate.kb_id.clone()) {
                continue;
            }
            let item = DecisionFingerprint {
                material_id: fp.material_id.clone(),
                material_version_id: if fp.kind == "report" {
                    None
                } else {
                    candidate
                        .material_version_id
                        .clone()
                        .or_else(|| fp.material_id.clone())
                },
                filename: filename.clone(),
                kind: kind.clone(),
                task_id: fp.task_id.clone(),
                backend: backend.clone(),
                status: fp.status,
                kb_id: Some(bounded_context_text(policy, &candidate.kb_id, 120)),
                title: Some(bounded_context_text(policy, &candidate.title, 200)),
                score: candidate.score.is_finite().then_some(candidate.score),
                source: Some(bounded_context_text(policy, &candidate.source, 300)),
                excerpt: Some(bounded_context_text(policy, &candidate.excerpt, 400)),
                error: None,
            };
            let chars = decision_fingerprint_chars(&item);
            if used_chars.saturating_add(chars) > DECISION_EXTRA_CONTEXT_MAX_CHARS {
                return out;
            }
            *used_chars = used_chars.saturating_add(chars);
            out.push(item);
        }
        if out.len() >= DECISION_MAX_FINGERPRINTS {
            break;
        }
    }
    out
}

fn build_context_conflicts(
    snapshot: &ProblemState,
    policy: &SharePolicy,
    used_chars: &mut usize,
) -> Vec<DecisionConflict> {
    let mut out = Vec::new();
    for conflict in &snapshot.conflicts {
        if out.len() >= DECISION_MAX_CONFLICTS {
            break;
        }
        let sides: Vec<DecisionConflictSide> = conflict
            .sides
            .iter()
            .take(8)
            .map(|side| DecisionConflictSide {
                value: bounded_context_text(policy, &side.value, 300),
                report_id: bounded_context_text(policy, &side.report_id, 120),
                task_id: bounded_context_text(policy, &side.task_id, 120),
                task_title: opt_bounded_context_text(policy, side.task_title.as_deref(), 200),
                attempt_id: bounded_context_text(policy, &side.attempt_id, 120),
                material_versions: side
                    .material_versions
                    .iter()
                    .take(10)
                    .map(|version| bounded_context_text(policy, version, 120))
                    .collect(),
                summary: bounded_context_text(policy, &side.summary, 300),
                evidence: side
                    .evidence
                    .iter()
                    .take(5)
                    .map(|evidence| bounded_context_text(policy, evidence, 300))
                    .collect(),
            })
            .collect();
        let item = DecisionConflict {
            key: bounded_context_text(policy, &conflict.key, 120),
            status: bounded_context_text(policy, &conflict.status, 40),
            message: bounded_context_text(policy, &conflict.message, 500),
            sides,
        };
        let chars = decision_conflict_chars(&item);
        if used_chars.saturating_add(chars) > DECISION_EXTRA_CONTEXT_MAX_CHARS {
            break;
        }
        *used_chars = used_chars.saturating_add(chars);
        out.push(item);
    }
    out
}

fn build_context_sources(
    snapshot: &ProblemState,
    policy: &SharePolicy,
    used_chars: &mut usize,
) -> Vec<DecisionSource> {
    let mut ordered: Vec<&SourceReference> = snapshot.sources.iter().collect();
    ordered.sort_by(|left, right| {
        right
            .shared
            .cmp(&left.shared)
            .then_with(|| {
                right
                    .independent_evidence_count
                    .cmp(&left.independent_evidence_count)
            })
            .then_with(|| left.key.cmp(&right.key))
    });
    let mut out = Vec::new();
    for source in ordered {
        if out.len() >= DECISION_MAX_SOURCES {
            break;
        }
        let origins: Vec<DecisionSourceOrigin> = source
            .origins
            .iter()
            .take(8)
            .map(|origin| DecisionSourceOrigin {
                kind: bounded_context_text(policy, &origin.kind, 40),
                ref_id: bounded_context_text(policy, &origin.ref_id, 120),
                label: opt_bounded_context_text(policy, origin.label.as_deref(), 200),
                task_id: origin.task_id.clone(),
                material_versions: origin
                    .material_versions
                    .iter()
                    .take(10)
                    .map(|version| bounded_context_text(policy, version, 120))
                    .collect(),
                mentions: origin.mentions,
            })
            .collect();
        let item = DecisionSource {
            key: bounded_context_text(policy, &source.key, 200),
            url: opt_bounded_context_text(policy, source.url.as_deref(), 500),
            title: opt_bounded_context_text(policy, source.title.as_deref(), 200),
            kinds: source
                .kinds
                .iter()
                .take(8)
                .map(|kind| bounded_context_text(policy, kind, 40))
                .collect(),
            independent_evidence_count: source.independent_evidence_count,
            shared: source.shared,
            origins,
        };
        let chars = decision_source_chars(&item);
        if used_chars.saturating_add(chars) > DECISION_EXTRA_CONTEXT_MAX_CHARS {
            break;
        }
        *used_chars = used_chars.saturating_add(chars);
        out.push(item);
    }
    out
}

const NEW_REPORT_SUMMARY_MAX_CHARS: usize = 1_000;
const NEW_REPORT_ENTRY_MAX_CHARS: usize = 3_000;
const NEW_REPORT_ERROR_MAX_CHARS: usize = 1_000;
const NEW_REPORT_TOTAL_CHARS: usize = 8_000;

const RECENT_REPORTS_MAX: usize = 8;
const RECENT_REPORT_SUMMARY_MAX_CHARS: usize = 240;
const RECENT_REPORT_EXCERPT_MAX_CHARS: usize = 200;

const TASK_REPORT_SUMMARY_MAX_CHARS: usize = 300;
const TASK_REPORT_EXCERPT_MAX_CHARS: usize = 200;
const TASK_INPUT_STRING_MAX_CHARS: usize = 2_000;

const RECENT_CONCLUSIONS_MAX: usize = 2;
const CONCLUSION_CONTENT_MAX_CHARS: usize = 1_000;
const CONCLUSION_FACTS_MAX: usize = 3;
const CONCLUSION_FACT_MAX_CHARS: usize = 300;
const CONCLUSION_EVIDENCE_MAX: usize = 5;
const CONCLUSION_EVIDENCE_MAX_CHARS: usize = 300;
const CONCLUSION_REQUEST_MAX_CHARS: usize = 500;

const STATE_LIST_MAX_ITEMS: usize = 40;
const STATE_LIST_ITEM_MAX_CHARS: usize = 600;
const STATE_LIST_TOTAL_CHARS: usize = 10_000;

fn sanitize_entries_bounded(
    policy: &SharePolicy,
    entries: &[String],
    max_entry_chars: usize,
    remaining: &mut usize,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in entries {
        if *remaining == 0 {
            break;
        }
        let safe = sanitize_text(policy, entry);
        let clipped = clip_chars(safe.trim(), max_entry_chars.min(*remaining));
        if clipped.is_empty() || out.iter().any(|existing| existing == &clipped) {
            continue;
        }
        *remaining = remaining.saturating_sub(clipped.chars().count());
        out.push(clipped);
    }
    out
}

/// Sanitize and bound a current-round report. Summary and each entry are
/// capped and the report's content has an overall character budget so a huge
/// command output cannot dominate the planner prompt; the full original stays
/// in persisted state for the UI.
fn sanitize_new_report(r: &ReportView, policy: &SharePolicy) -> ReportView {
    let mut out = r.clone();
    out.summary = clip_chars(
        sanitize_text(policy, &r.summary).trim(),
        NEW_REPORT_SUMMARY_MAX_CHARS,
    );
    out.task_title = r
        .task_title
        .as_ref()
        .map(|title| clip_chars(sanitize_text(policy, title).trim(), 200));
    out.error = r
        .error
        .as_ref()
        .map(|error| {
            clip_chars(
                sanitize_text(policy, error).trim(),
                NEW_REPORT_ERROR_MAX_CHARS,
            )
        })
        .filter(|error| !error.is_empty());
    out.snapshot_id = r.snapshot_id.as_ref().map(|id| sanitize_text(policy, id));
    out.log_path = r.log_path.as_ref().map(|path| sanitize_text(policy, path));
    let used =
        out.summary.chars().count() + out.error.as_ref().map(|e| e.chars().count()).unwrap_or(0);
    let mut remaining = NEW_REPORT_TOTAL_CHARS.saturating_sub(used);
    out.known =
        sanitize_entries_bounded(policy, &r.known, NEW_REPORT_ENTRY_MAX_CHARS, &mut remaining);
    out.unknown = sanitize_entries_bounded(
        policy,
        &r.unknown,
        NEW_REPORT_ENTRY_MAX_CHARS,
        &mut remaining,
    );
    let mut blockers = Vec::new();
    for blocker in &r.blockers {
        if remaining == 0 {
            break;
        }
        let code = clip_chars(sanitize_text(policy, &blocker.code).trim(), 120);
        let message = clip_chars(
            sanitize_text(policy, &blocker.message).trim(),
            600.min(remaining),
        );
        let name = blocker
            .name
            .as_ref()
            .map(|name| clip_chars(sanitize_text(policy, name).trim(), 200))
            .filter(|name| !name.is_empty());
        let used = code.chars().count()
            + message.chars().count()
            + name.as_ref().map(|n| n.chars().count()).unwrap_or(0);
        remaining = remaining.saturating_sub(used);
        blockers.push(Blocker {
            code,
            message,
            name,
            sha256: blocker
                .sha256
                .as_ref()
                .map(|sha| clip_chars(sanitize_text(policy, sha).trim(), 128)),
            expected_version: blocker
                .expected_version
                .as_ref()
                .map(|version| clip_chars(sanitize_text(policy, version).trim(), 128)),
        });
    }
    out.blockers = blockers;
    // Raw candidate values are never sent to a planner.
    out.candidates = Vec::new();
    out
}

/// Compact historical report summary for `recent_reports`: identity, status,
/// short summary/error and at most one short known excerpt — never the full
/// report again.
fn compact_recent_report(r: &ReportView, policy: &SharePolicy) -> ReportView {
    let mut out = r.clone();
    out.summary = clip_chars(
        sanitize_text(policy, &r.summary).trim(),
        RECENT_REPORT_SUMMARY_MAX_CHARS,
    );
    out.task_title = r
        .task_title
        .as_ref()
        .map(|title| clip_chars(sanitize_text(policy, title).trim(), 120));
    out.error = r
        .error
        .as_ref()
        .map(|error| {
            clip_chars(
                sanitize_text(policy, error).trim(),
                RECENT_REPORT_SUMMARY_MAX_CHARS,
            )
        })
        .filter(|error| !error.is_empty());
    out.known = r
        .known
        .first()
        .map(|entry| {
            clip_chars(
                sanitize_text(policy, entry).trim(),
                RECENT_REPORT_EXCERPT_MAX_CHARS,
            )
        })
        .filter(|entry| !entry.is_empty())
        .into_iter()
        .collect();
    out.unknown = Vec::new();
    out.blockers = Vec::new();
    out.candidates = Vec::new();
    out.snapshot_id = r.snapshot_id.as_ref().map(|id| sanitize_text(policy, id));
    out.log_path = r.log_path.as_ref().map(|path| sanitize_text(policy, path));
    out
}

/// Compact report attached to `tasks[].latest_report`; the same report is
/// already present (in full bounded form) in `new_reports` when fresh, so only
/// a short summary/error and at most one short excerpt are repeated here.
fn compact_task_report(r: &ReportView, policy: &SharePolicy) -> ReportView {
    let mut out = r.clone();
    out.summary = clip_chars(
        sanitize_text(policy, &r.summary).trim(),
        TASK_REPORT_SUMMARY_MAX_CHARS,
    );
    out.task_title = r
        .task_title
        .as_ref()
        .map(|title| clip_chars(sanitize_text(policy, title).trim(), 120));
    out.error = r
        .error
        .as_ref()
        .map(|error| {
            clip_chars(
                sanitize_text(policy, error).trim(),
                TASK_REPORT_SUMMARY_MAX_CHARS,
            )
        })
        .filter(|error| !error.is_empty());
    out.known = r
        .known
        .first()
        .map(|entry| {
            clip_chars(
                sanitize_text(policy, entry).trim(),
                TASK_REPORT_EXCERPT_MAX_CHARS,
            )
        })
        .filter(|entry| !entry.is_empty())
        .into_iter()
        .collect();
    out.unknown = Vec::new();
    out.blockers = Vec::new();
    out.candidates = Vec::new();
    out.snapshot_id = r.snapshot_id.as_ref().map(|id| sanitize_text(policy, id));
    out.log_path = r.log_path.as_ref().map(|path| sanitize_text(policy, path));
    out
}

fn sanitize_json_strings_bounded(
    value: &serde_json::Value,
    policy: &SharePolicy,
    max_chars: usize,
) -> serde_json::Value {
    match value {
        serde_json::Value::String(text) => {
            serde_json::Value::String(clip_chars(&sanitize_text(policy, text), max_chars))
        }
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|item| sanitize_json_strings_bounded(item, policy, max_chars))
                .collect(),
        ),
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (key, item) in map {
                out.insert(
                    key.clone(),
                    sanitize_json_strings_bounded(item, policy, max_chars),
                );
            }
            serde_json::Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Sanitize, dedupe, truncate and cap a global knowledge list before sending
/// it to a planner (facts/assumptions/excluded). When more than the item or
/// character budget is present, the most recent entries win while preserving
/// their original relative order.
fn bounded_state_list(policy: &SharePolicy, raw: &[String]) -> Vec<String> {
    let mut items: Vec<String> = Vec::new();
    for item in raw {
        let safe = sanitize_text(policy, item);
        let clipped = clip_chars(safe.trim(), STATE_LIST_ITEM_MAX_CHARS);
        if clipped.is_empty() || items.iter().any(|existing| existing == &clipped) {
            continue;
        }
        items.push(clipped);
    }
    if items.len() > STATE_LIST_MAX_ITEMS {
        items = items.split_off(items.len() - STATE_LIST_MAX_ITEMS);
    }
    let mut selected: Vec<String> = Vec::new();
    let mut used = 0usize;
    for item in items.into_iter().rev() {
        let len = item.chars().count();
        if used + len > STATE_LIST_TOTAL_CHARS {
            break;
        }
        used += len;
        selected.push(item);
    }
    selected.reverse();
    selected
}

fn bounded_knowledge_items(
    policy: &SharePolicy,
    items: &[KnowledgeItemView],
) -> Vec<KnowledgeItemView> {
    const MAX_ITEMS: usize = 60;
    const MAX_TEXT_CHARS: usize = 600;
    const MAX_TOTAL_CHARS: usize = 12_000;
    let mut out: Vec<KnowledgeItemView> = Vec::new();
    let mut used = 0usize;
    for item in items.iter().rev() {
        if item.status != "active" {
            continue;
        }
        if out.len() >= MAX_ITEMS {
            break;
        }
        let text = clip_chars(sanitize_text(policy, &item.text).trim(), MAX_TEXT_CHARS);
        if text.is_empty() {
            continue;
        }
        let chars = text.chars().count()
            + item
                .evidence_refs
                .iter()
                .map(|reference| reference.kind.chars().count() + reference.id.chars().count())
                .sum::<usize>();
        if used.saturating_add(chars) > MAX_TOTAL_CHARS {
            break;
        }
        used = used.saturating_add(chars);
        let mut safe = item.clone();
        safe.text = text;
        safe.verify_by = item
            .verify_by
            .as_ref()
            .map(|value| clip_chars(sanitize_text(policy, value).trim(), 200))
            .filter(|value| !value.is_empty());
        safe.evidence_refs = item
            .evidence_refs
            .iter()
            .take(8)
            .map(|reference| KnowledgeEvidenceRef {
                kind: clip_chars(sanitize_text(policy, &reference.kind).trim(), 40),
                id: clip_chars(sanitize_text(policy, &reference.id).trim(), 160),
                material_version_id: reference
                    .material_version_id
                    .as_ref()
                    .map(|value| clip_chars(sanitize_text(policy, value).trim(), 160)),
            })
            .collect();
        out.push(safe);
    }
    out.reverse();
    out
}

async fn build_decision_context(
    state: &Arc<AppState>,
    snapshot: &ProblemState,
    record: &ProblemRecord,
    pending_reports: &[&ReportView],
    pending_messages: &[&MessageView],
    policy: &SharePolicy,
    planning_reason: &str,
) -> AppResult<DecisionContext> {
    let mut materials = Vec::new();
    for m in &snapshot.materials {
        let mut excerpt = None;
        if m.kind == MaterialKind::Text && m.share_allowed {
            if let Some(text) = super::read_blob_text_prefix(
                &state.store.blob_path(&m.sha256),
                DECISION_EXCERPT_PREFIX_BYTES,
            )
            .await
            {
                let sanitized = sanitize_text(policy, &text);
                excerpt = Some(truncate_chars(&sanitized, 8000));
            }
        }
        // Probe metadata can contain arbitrary strings taken from the file
        // (archive entry names, PDF headers, notes, ...). Sanitize the whole
        // probe recursively, not just the fields we happen to know about.
        let mut probe = m.probe.clone();
        if let Ok(probe_value) = serde_json::to_value(&probe) {
            let safe_value = super::sanitize_json_strings(&probe_value, policy);
            if let Ok(safe_probe) = serde_json::from_value(safe_value) {
                probe = safe_probe;
            }
        }
        materials.push(DecisionMaterial {
            id: m.id.clone(),
            filename: sanitize_text(policy, &m.filename),
            sha256: m.sha256.clone(),
            size: m.size,
            kind: m.kind,
            version_no: m.version_no,
            share_allowed: m.share_allowed,
            probe,
            excerpt,
        });
    }

    let pending_report_ids: HashSet<&str> = pending_reports.iter().map(|r| r.id.as_str()).collect();
    let pending_message_ids: HashSet<&str> =
        pending_messages.iter().map(|m| m.id.as_str()).collect();

    let new_reports: Vec<ReportView> = pending_reports
        .iter()
        .map(|r| sanitize_new_report(r, policy))
        .collect();
    let recent_reports: Vec<ReportView> = snapshot
        .reports
        .iter()
        .filter(|r| !r.late && !pending_report_ids.contains(r.id.as_str()))
        .rev()
        .take(RECENT_REPORTS_MAX)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|r| compact_recent_report(r, policy))
        .collect();

    let new_messages: Vec<MessageView> = pending_messages
        .iter()
        .map(|m| {
            let mut c = (*m).clone();
            c.content = sanitize_text(policy, &m.content);
            c.request_id = None;
            c
        })
        .collect();
    let _ = pending_message_ids;

    let tasks: Vec<TaskContext> = snapshot
        .tasks
        .iter()
        .map(|t| TaskContext {
            id: t.id.clone(),
            kind: t.kind,
            title: sanitize_text(policy, &t.title),
            status: t.status,
            input: sanitize_json_strings_bounded(&t.input, policy, TASK_INPUT_STRING_MAX_CHARS),
            requirements: t
                .requirements
                .iter()
                .map(|r| MaterialRequirement {
                    name: sanitize_text(policy, &r.name),
                    sha256: r.sha256.clone(),
                })
                .collect(),
            attempt_count: t.attempt_count,
            current_attempt_id: t.current_attempt_id.clone(),
            suppressed_count: t.suppressed_count,
            latest_report: t
                .latest_report
                .as_ref()
                .map(|r| compact_task_report(r, policy)),
        })
        .collect();

    let candidates: Vec<CandidateContext> = snapshot
        .candidates
        .iter()
        .map(|c| CandidateContext {
            id: c.id.clone(),
            status: c.status,
            material_version_ids: c.material_versions.clone(),
            source_task_ids: c.task_ids.clone(),
            decision_note: c.decision_note.as_ref().map(|n| sanitize_text(policy, n)),
        })
        .collect();

    let state_view = FactState {
        facts: bounded_state_list(policy, &record.state.facts),
        assumptions: bounded_state_list(policy, &record.state.assumptions),
        excluded: bounded_state_list(policy, &record.state.excluded),
    };
    let knowledge_items = state
        .store
        .load_knowledge_items(&record.id)
        .await
        .unwrap_or_default();
    let knowledge = bounded_knowledge_items(policy, &knowledge_items);

    let recent_conclusions: Vec<ConclusionView> = snapshot
        .conclusions
        .iter()
        .rev()
        .take(RECENT_CONCLUSIONS_MAX)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|c| {
            let mut c = c.clone();
            c.content = clip_chars(
                sanitize_text(policy, &c.content).trim(),
                CONCLUSION_CONTENT_MAX_CHARS,
            );
            c.facts = c
                .facts
                .iter()
                .take(CONCLUSION_FACTS_MAX)
                .map(|s| clip_chars(sanitize_text(policy, s).trim(), CONCLUSION_FACT_MAX_CHARS))
                .filter(|s| !s.is_empty())
                .collect();
            c.evidence = c
                .evidence
                .iter()
                .take(CONCLUSION_EVIDENCE_MAX)
                .map(|s| {
                    clip_chars(
                        sanitize_text(policy, s).trim(),
                        CONCLUSION_EVIDENCE_MAX_CHARS,
                    )
                })
                .filter(|s| !s.is_empty())
                .collect();
            c.request_text = c.request_text.as_ref().map(|s| {
                clip_chars(
                    sanitize_text(policy, s).trim(),
                    CONCLUSION_REQUEST_MAX_CHARS,
                )
            });
            c
        })
        .collect();

    let mut used_extra_chars = 0usize;
    let fingerprints = build_context_fingerprints(snapshot, policy, &mut used_extra_chars);
    let conflicts = build_context_conflicts(snapshot, policy, &mut used_extra_chars);
    let sources = build_context_sources(snapshot, policy, &mut used_extra_chars);
    tracing::debug!(
        problem_id = %record.id,
        fingerprints = fingerprints.len(),
        conflicts = conflicts.len(),
        sources = sources.len(),
        extra_chars = used_extra_chars,
        max_extra_chars = DECISION_EXTRA_CONTEXT_MAX_CHARS,
        "decision context reference sections built"
    );

    Ok(DecisionContext {
        problem_id: record.id.clone(),
        title: sanitize_text(policy, &record.title),
        target: if policy.allow_target {
            sanitize_text(policy, &record.target)
        } else {
            "[目标未允许外发]".to_string()
        },
        target_revision: record.target_revision,
        planning_reason: planning_reason.to_string(),
        materials,
        tasks,
        new_reports,
        recent_reports,
        new_messages,
        candidates,
        state: state_view,
        knowledge,
        recent_conclusions,
        fingerprints,
        conflicts,
        sources,
        retry_granted: record.retry_granted
            || pending_messages
                .iter()
                .any(|m| m.grant_retry || m.force_redo),
        usage: record.usage.clone(),
        now: now_rfc3339(),
    })
}

async fn commit_round(
    state: &Arc<AppState>,
    round: &RoundData,
    plan: PlanOutput,
    usage: ModelUsage,
) -> AppResult<CommitOutcome> {
    let retention = state.store.event_retention();

    // The problem id is available from the run row.
    let problem_id = state
        .store
        .with_tx(|tx| {
            let pid: Option<String> = tx
                .query_row(
                    "SELECT problem_id FROM decision_runs WHERE id=?1",
                    params![round.run_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(pid)
        })
        .await?
        .ok_or_else(|| AppError::not_found("run_not_found", "决策轮次不存在"))?;

    let round = RoundData {
        run_id: round.run_id.clone(),
        round_no: round.round_no,
        target_revision: round.target_revision,
        input_revision: round.input_revision,
        control_epoch: round.control_epoch,
        retry_granted: round.retry_granted,
        report_ids: round.report_ids.clone(),
        message_ids: round.message_ids.clone(),
        context_digest: round.context_digest.clone(),
        request_text: round.request_text.clone(),
        planning_reason: round.planning_reason.clone(),
    };
    let plan_for_tx = plan.clone();
    let usage_for_tx = usage.clone();
    let outcome = state
        .store
        .with_tx(move |tx| {
            commit_round_tx(
                tx,
                &problem_id,
                &round,
                &plan_for_tx,
                &usage_for_tx,
                retention,
            )
        })
        .await?;
    Ok(outcome)
}

fn commit_round_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    round: &RoundData,
    plan: &PlanOutput,
    usage: &ModelUsage,
    retention: Option<usize>,
) -> AppResult<CommitOutcome> {
    let now = now_rfc3339();
    let row = tx
        .query_row(
            "SELECT status, target_revision, control_epoch, retry_granted, state_json, input_revision, control_version FROM problems WHERE id=?1",
            params![problem_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)? != 0,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| AppError::not_found("problem_not_found", "题目不存在"))?;
    let (
        status,
        cur_target_rev,
        cur_epoch,
        _cur_retry,
        state_json,
        _cur_input_rev,
        _control_version,
    ) = row;
    let plan_json = serde_json::to_string(plan).unwrap_or_else(|_| "{}".into());

    // Late/stale reply: never apply state changes or create tasks.
    if matches!(
        status.as_str(),
        "stopping" | "stopped" | "completed" | "ended"
    ) || cur_epoch != round.control_epoch
    {
        tx.execute(
            "UPDATE decision_runs SET status='aborted', plan_json=?1, error_code='aborted', error_message='控制状态已变化，旧答复被丢弃', finished_at=?2 WHERE id=?3",
            params![plan_json, now, round.run_id],
        )?;
        crate::store::Store::append_event_tx(
            tx,
            problem_id,
            "round_discarded",
            json!({"run_id": round.run_id, "reason": "control_changed"}),
            retention,
            &now,
        )?;
        add_usage_tx(tx, problem_id, usage, &now)?;
        return Ok(CommitOutcome {
            committed: false,
            tasks_created: 0,
            tasks_retried: 0,
            tasks_suppressed: 0,
        });
    }
    if cur_target_rev != round.target_revision {
        tx.execute(
            "UPDATE decision_runs SET status='stale', plan_json=?1, error_code='stale_target', error_message='目标在推理期间被更正，旧答复被丢弃', finished_at=?2 WHERE id=?3",
            params![plan_json, now, round.run_id],
        )?;
        crate::store::Store::append_event_tx(
            tx,
            problem_id,
            "round_stale",
            json!({"run_id": round.run_id, "reason": "target_updated", "target_revision": cur_target_rev}),
            retention,
            &now,
        )?;
        add_usage_tx(tx, problem_id, usage, &now)?;
        return Ok(CommitOutcome {
            committed: false,
            tasks_created: 0,
            tasks_retried: 0,
            tasks_suppressed: 0,
        });
    }
    if !matches!(status.as_str(), "running" | "paused") {
        return Err(AppError::conflict(
            "invalid_state",
            "题目当前状态不允许提交决策",
        ));
    }

    // Mark captured inputs processed.
    for rid in &round.report_ids {
        tx.execute(
            "UPDATE reports SET processed_round=?1, processed_run_id=?2 WHERE id=?3 AND processed_round IS NULL",
            params![round.round_no, round.run_id, rid],
        )?;
    }
    for mid in &round.message_ids {
        tx.execute(
            "UPDATE messages SET processed_round=?1 WHERE id=?2 AND processed_round IS NULL",
            params![round.round_no, mid],
        )?;
    }

    // Task dedupe and creation.
    let materials = load_material_briefs_tx(tx, problem_id)?;
    let mut tasks_created = 0usize;
    let mut tasks_retried = 0usize;
    let mut tasks_suppressed = 0usize;
    let mut evidence: Vec<String> = round
        .report_ids
        .iter()
        .map(|id| format!("report:{id}"))
        .chain(round.message_ids.iter().map(|id| format!("message:{id}")))
        .collect();
    let mut created_task_ids: Vec<String> = Vec::new();

    for spec in &plan.tasks {
        let key = task_dedupe_key(spec);
        let resolved = resolve_task_materials(spec.kind, &spec.requirements, &materials);
        let existing: Option<(String, String, Option<String>, i64, i64)> = tx
            .query_row(
                "SELECT id, status, current_attempt_id, attempt_count, suppressed_count FROM tasks WHERE problem_id=?1 AND dedupe_key=?2",
                params![problem_id, key],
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

        let explicit_retry = round.retry_granted;
        if let Some((task_id, status, current_attempt, attempt_count, suppressed_count)) = existing
        {
            let active = matches!(status.as_str(), "queued" | "running");
            let last_versions =
                load_latest_attempt_versions_tx(tx, &task_id, current_attempt.as_deref())?;
            let material_changed = (!spec.requirements.is_empty() || spec.kind.uses_materials())
                && resolved.complete
                && resolved.versions != last_versions;
            let allow_retry_attempt =
                !active && resolved.complete && (explicit_retry || material_changed);
            if allow_retry_attempt {
                let attempt_no = attempt_count + 1;
                let attempt_id = new_id("att");
                let workspace_path =
                    format!("problems/{problem_id}/attempts/{attempt_id}/workspace");
                let log_path = format!("problems/{problem_id}/attempts/{attempt_id}/attempt.log");
                tx.execute(
                    "INSERT INTO task_attempts(id, task_id, problem_id, attempt_no, status, workspace_path, log_path, material_versions_json, created_at)
                     VALUES (?1,?2,?3,?4,'queued',?5,?6,?7,?8)",
                    params![
                        attempt_id,
                        task_id,
                        problem_id,
                        attempt_no,
                        workspace_path,
                        log_path,
                        serde_json::to_string(&resolved.versions).unwrap_or_else(|_| "[]".into()),
                        now,
                    ],
                )?;
                tx.execute(
                    "UPDATE tasks SET current_attempt_id=?1, attempt_count=?2, status='queued', updated_at=?3 WHERE id=?4",
                    params![attempt_id, attempt_no, now, task_id],
                )?;
                crate::store::Store::append_event_tx(
                    tx,
                    problem_id,
                    "task_retried",
                    json!({
                        "task_id": task_id,
                        "title": spec.title,
                        "attempt_id": attempt_id,
                        "attempt_no": attempt_no,
                        "reason": if explicit_retry { "explicit_retry" } else { "new_material_evidence" },
                    }),
                    retention,
                    &now,
                )?;
                tasks_retried += 1;
                created_task_ids.push(task_id.clone());
                evidence.push(format!("task:{task_id}"));
            } else {
                // Repeated proposal without new evidence: keep prior records,
                // show that it was already tried, do not dispatch again.
                let new_suppressed = suppressed_count + 1;
                tx.execute(
                    "UPDATE tasks SET suppressed_count=?1, last_suppressed_at=?2, updated_at=?2 WHERE id=?3",
                    params![new_suppressed, now, task_id],
                )?;
                let latest: Option<(String, String)> = tx
                    .query_row(
                        "SELECT id, status FROM reports WHERE task_id=?1 ORDER BY created_at DESC LIMIT 1",
                        params![task_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                crate::store::Store::append_event_tx(
                    tx,
                    problem_id,
                    "task_suppressed",
                    json!({
                        "task_id": task_id,
                        "title": spec.title,
                        "reason": if active { "task_active" } else if !resolved.complete { "waiting_material" } else { "duplicate_without_new_evidence" },
                        "suppressed_count": new_suppressed,
                        "latest_report_id": latest.as_ref().map(|(id, _)| id.clone()),
                        "latest_report_status": latest.as_ref().map(|(_, s)| s.clone()),
                    }),
                    retention,
                    &now,
                )?;
                tasks_suppressed += 1;
            }
            let _ = current_attempt;
            continue;
        }

        // New task and its first queued attempt.
        let task_id = new_id("tsk");
        let attempt_id = new_id("att");
        let workspace_path = format!("problems/{problem_id}/attempts/{attempt_id}/workspace");
        let log_path = format!("problems/{problem_id}/attempts/{attempt_id}/attempt.log");
        tx.execute(
            "INSERT INTO tasks(id, problem_id, dedupe_key, kind, title, input_json, requirements_json, status, current_attempt_id, attempt_count, created_run_id, created_round, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,'queued',?8,1,?9,?10,?11,?11)",
            params![
                task_id,
                problem_id,
                key,
                spec.kind.as_str(),
                spec.title,
                serde_json::to_string(&spec.input).unwrap_or_else(|_| "{}".into()),
                serde_json::to_string(&spec.requirements).unwrap_or_else(|_| "[]".into()),
                attempt_id,
                round.run_id,
                round.round_no,
                now,
            ],
        )?;
        tx.execute(
            "INSERT INTO task_attempts(id, task_id, problem_id, attempt_no, status, workspace_path, log_path, material_versions_json, created_at)
             VALUES (?1,?2,?3,1,'queued',?4,?5,?6,?7)",
            params![
                attempt_id,
                task_id,
                problem_id,
                workspace_path,
                log_path,
                serde_json::to_string(&resolved.versions).unwrap_or_else(|_| "[]".into()),
                now,
            ],
        )?;
        crate::store::Store::append_event_tx(
            tx,
            problem_id,
            "task_created",
            json!({
                "task_id": task_id,
                "title": spec.title,
                "kind": spec.kind.as_str(),
                "attempt_id": attempt_id,
                "requirements": spec.requirements,
            }),
            retention,
            &now,
        )?;
        tasks_created += 1;
        created_task_ids.push(task_id.clone());
        evidence.push(format!("task:{task_id}"));
    }

    // Merge normalized knowledge state. `state_updates` (Plan Schema v2) is
    // interpreted in exactly one place:
    // - present object (including `{}`): only explicit operations; legacy
    //   string lists are ignored completely (never read as a fallback).
    // - missing: legacy lists are add-only proposals; missing items NEVER
    //   mark existing knowledge superseded and revoked history never revives.
    let _old_state: FactState = serde_json::from_str(&state_json).unwrap_or_default();
    let change_set_id = new_id("chs");
    if let Some(updates) = &plan.state_updates {
        let actor = KnowledgeActor {
            actor_type: "model",
            actor_id: "workflow",
            component: "workflow",
            round: Some(round.round_no),
            run_id: Some(&round.run_id),
            request_id: None,
            reason: None,
            strict_evidence: true,
            change_set_id: Some(&change_set_id),
        };
        // Whole-batch structural conflicts are rejected before any write; any
        // later error still rolls back the entire transaction.
        let mut retract_ids: Vec<String> = Vec::new();
        for id in &updates.retract {
            if retract_ids.contains(id) {
                return Err(AppError::conflict(
                    "duplicate_knowledge_target",
                    format!("同一知识条目在撤回列表中重复出现：{id}"),
                ));
            }
            retract_ids.push(id.clone());
        }
        let mut supersede_old_ids: Vec<String> = Vec::new();
        for supersede in &updates.supersede {
            if supersede_old_ids.contains(&supersede.old) {
                return Err(AppError::conflict(
                    "duplicate_knowledge_target",
                    format!("同一知识条目在替代列表中重复出现：{}", supersede.old),
                ));
            }
            if retract_ids.contains(&supersede.old) {
                return Err(AppError::conflict(
                    "conflicting_knowledge_operations",
                    format!("同一知识条目不能同时撤回和替代：{}", supersede.old),
                ));
            }
            supersede_old_ids.push(supersede.old.clone());
        }
        for id in &updates.retract {
            retract_knowledge_tx(tx, problem_id, id, &actor, &now)?;
        }
        for supersede in &updates.supersede {
            supersede_knowledge_tx(tx, problem_id, &supersede.old, &supersede.new, &actor, &now)?;
        }
        for (kind, list) in [
            ("fact", &updates.add_facts),
            ("assumption", &updates.add_assumptions),
            ("excluded", &updates.add_excluded),
        ] {
            for input in list {
                add_knowledge_item_tx(tx, problem_id, kind, input, "active", &actor, &now)?;
            }
        }
    } else {
        let facts = dedup_preserve(&plan.facts);
        let assumptions = dedup_preserve(&plan.assumptions);
        let excluded = dedup_preserve(&plan.excluded);
        sync_knowledge_from_lists_tx(
            tx,
            problem_id,
            &facts,
            &assumptions,
            &excluded,
            &evidence,
            Some(round.round_no),
            Some(&round.run_id),
            &now,
        )?;
    }
    // Compatibility projection is always derived from the current effective
    // knowledge rows; truncation only affects this output, never the tables.
    let items = load_knowledge_items_tx(tx, problem_id)?;
    let mut facts: Vec<String> = Vec::new();
    let mut assumptions: Vec<String> = Vec::new();
    let mut excluded: Vec<String> = Vec::new();
    for item in items.into_iter().filter(|item| {
        item.lifecycle == "active"
            && item.project_revision == round.target_revision
            && !matches!(item.verification.as_str(), "disputed" | "refuted")
    }) {
        match item.kind.as_str() {
            "fact" if facts.len() < 300 && !facts.contains(&item.text) => {
                facts.push(item.text);
            }
            "assumption" if assumptions.len() < 300 && !assumptions.contains(&item.text) => {
                assumptions.push(item.text);
            }
            "excluded" if excluded.len() < 300 && !excluded.contains(&item.text) => {
                excluded.push(item.text);
            }
            _ => {}
        }
    }

    // Confirmed candidates are evidence for conclusions (not raw values).
    let confirmed_ids: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT id FROM candidates WHERE problem_id=?1 AND status='confirmed' ORDER BY id",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            let id = row?;
            out.push(id.clone());
            evidence.push(format!("candidate:{id}"));
        }
        out
    };
    let _ = confirmed_ids;

    let conclusion_content = match plan.conclusion.clone() {
        Some(c) if !c.trim().is_empty() => Some(c),
        _ if tasks_suppressed > 0 => Some(format!(
            "已合并 {} 个重复任务提议：保留既有尝试与结果，未重复派发。",
            tasks_suppressed
        )),
        _ => None,
    };
    let mut conclusion_id = None;
    if let Some(content) = &conclusion_content {
        let cid = new_id("con");
        tx.execute(
            "INSERT INTO conclusions(id, problem_id, run_id, round_no, content, facts_json, evidence_json, request_text, context_digest, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                cid,
                problem_id,
                round.run_id,
                round.round_no,
                content,
                serde_json::to_string(&facts).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&evidence).unwrap_or_else(|_| "[]".into()),
                round.request_text,
                round.context_digest,
                now,
            ],
        )?;
        conclusion_id = Some(cid.clone());
        crate::store::Store::append_event_tx(
            tx,
            problem_id,
            "conclusion_added",
            json!({
                "conclusion_id": cid,
                "run_id": round.run_id,
                "round_no": round.round_no,
                "reused": false,
                "content_preview": truncate_chars(content, 200),
            }),
            retention,
            &now,
        )?;
    }

    let new_state = serde_json::to_string(&FactState {
        facts,
        assumptions,
        excluded,
    })
    .unwrap_or_else(|_| "{}".into());
    tx.execute(
        "UPDATE problems SET state_json=?1, decided_revision=?2,
            retry_granted=CASE
                WHEN EXISTS (
                    SELECT 1 FROM messages
                    WHERE problem_id=?5 AND processed_round IS NULL
                      AND (grant_retry=1 OR force_redo=1)
                ) THEN 1
                WHEN ?3 THEN 0
                ELSE retry_granted
            END,
            model_retry_count=0,
            waiting_json=NULL, updated_at=?4 WHERE id=?5",
        params![
            new_state,
            round.input_revision,
            if round.retry_granted { 1 } else { 0 },
            now,
            problem_id
        ],
    )?;
    let usage_json = serde_json::to_string(usage).unwrap_or_else(|_| "{}".into());
    tx.execute(
        "UPDATE decision_runs SET status='committed', plan_json=?1, usage_json=?2, error_code=NULL, error_message=NULL, finished_at=?3 WHERE id=?4",
        params![plan_json, usage_json, now, round.run_id],
    )?;
    add_usage_tx(tx, problem_id, usage, &now)?;
    crate::store::Store::append_event_tx(
        tx,
        problem_id,
        "round_committed",
        json!({
            "run_id": round.run_id,
            "round_no": round.round_no,
            "tasks_created": tasks_created,
            "tasks_retried": tasks_retried,
            "tasks_suppressed": tasks_suppressed,
            "report_ids": round.report_ids,
            "message_ids": round.message_ids,
            "conclusion_id": conclusion_id,
            "created_task_ids": created_task_ids,
            "status": status,
        }),
        retention,
        &now,
    )?;
    Ok(CommitOutcome {
        committed: true,
        tasks_created,
        tasks_retried,
        tasks_suppressed,
    })
}

/// Short human-readable description of one failed model attempt for waiting
/// messages (for example `cszx-v41 HTTP 524` or `cszx-1214 超时`). Never
/// includes response bodies, secrets or raw URLs.
fn summarize_attempt_error(attempt: &ModelAttempt) -> String {
    let raw = attempt.error.as_deref().unwrap_or("");
    if raw.contains("冷却期") {
        if let Some(pos) = raw.find("HTTP ") {
            let status: String = raw[pos + 5..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            if !status.is_empty() {
                return format!("跳过（冷却期 HTTP {status}）");
            }
        }
        "跳过（冷却期）".to_string()
    } else if raw.contains("超时") {
        "超时".to_string()
    } else if raw.contains("HTTP") {
        match attempt.status {
            Some(status) => format!("HTTP {status}"),
            None => clip_chars(raw, 60),
        }
    } else if !raw.is_empty() {
        clip_chars(raw, 60)
    } else if let Some(status) = attempt.status {
        format!("HTTP {status}")
    } else if attempt.ok {
        "成功".to_string()
    } else {
        "失败".to_string()
    }
}

fn summarize_model_attempts(attempts: &[ModelAttempt]) -> String {
    let parts: Vec<String> = attempts
        .iter()
        .map(|attempt| {
            let name = if !attempt.model.trim().is_empty() {
                attempt.model.trim()
            } else if !attempt.provider.trim().is_empty() {
                attempt.provider.trim()
            } else {
                "未知模型"
            };
            format!("{name} {}", summarize_attempt_error(attempt))
        })
        .collect();
    clip_chars(&parts.join("、"), 400)
}

fn describe_failed_attempts(attempts: &[ModelAttempt]) -> Option<String> {
    if attempts.is_empty() || attempts.iter().all(|attempt| attempt.ok) {
        return None;
    }
    let summary = summarize_model_attempts(attempts);
    if attempts.iter().all(|attempt| !attempt.ok) {
        Some(format!("{} 个模型尝试均失败：{summary}", attempts.len()))
    } else {
        Some(format!("模型尝试：{summary}"))
    }
}

fn attempts_latency_ms(attempts: &[ModelAttempt]) -> u64 {
    attempts
        .iter()
        .map(|attempt| attempt.latency_ms)
        .fold(0u64, u64::saturating_add)
}

/// Synthetic usage record retained on failed runs that never produced a
/// token-bearing response. It carries attempts/latency without fabricating
/// token counts or cost (so problem usage totals never double-count).
fn synthetic_usage_from_attempts(attempts: &[ModelAttempt]) -> Option<ModelUsage> {
    if attempts.is_empty() {
        return None;
    }
    let last = attempts.last();
    Some(ModelUsage {
        provider: last.map(|attempt| attempt.provider.clone()),
        model: last.map(|attempt| attempt.model.clone()),
        pool: None,
        role: None,
        prompt_tokens: None,
        completion_tokens: None,
        cost_usd: 0.0,
        calls: attempts
            .iter()
            .filter(|attempt| attempt.status.is_some())
            .count() as u32,
        latency_ms: Some(attempts_latency_ms(attempts)),
        attempts: attempts.to_vec(),
        fallback_used: attempts.len() > 1,
    })
}

fn waiting_with_attempts(
    code: WaitingCode,
    message: String,
    attempts_detail: Option<serde_json::Value>,
) -> WaitingReason {
    match attempts_detail {
        Some(attempts) => {
            WaitingReason::with_details(code, message, json!({ "attempts": attempts }))
        }
        None => WaitingReason::new(code, message),
    }
}

async fn handle_round_failure(
    state: &Arc<AppState>,
    round: &RoundData,
    err: PlannerError,
    usage: Option<ModelUsage>,
    plan_json: Option<String>,
) -> AppResult<()> {
    let retention = state.store.event_retention();
    let problem_id = state
        .store
        .with_tx(|tx| {
            let pid: Option<String> = tx
                .query_row(
                    "SELECT problem_id FROM decision_runs WHERE id=?1",
                    params![round.run_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(pid)
        })
        .await?
        .ok_or_else(|| AppError::not_found("run_not_found", "决策轮次不存在"))?;
    let attempts = err.attempts.clone();
    let truncation_exhausted = err.message.contains("被 max_tokens 截断");
    let retryable = err.auto_retryable && !matches!(&err.kind, PlannerErrorKind::Unconfigured);
    let err_code = err.code().to_string();
    let waiting_code = err.waiting_code();
    let err_message = truncate_chars(&err.message, 800);
    let attempts_desc = describe_failed_attempts(&attempts);
    let err_message_with_attempts = match &attempts_desc {
        Some(desc) => format!("{err_message}（{desc}）"),
        None => err_message.clone(),
    };
    let attempts_detail = if attempts.is_empty() {
        None
    } else {
        Some(json!(attempts))
    };
    let mut effective_usage = usage;
    if !attempts.is_empty() {
        match effective_usage.as_mut() {
            Some(existing) => {
                if existing.attempts.is_empty() {
                    existing.attempts = attempts.clone();
                }
                if existing.latency_ms.is_none() {
                    existing.latency_ms = Some(attempts_latency_ms(&attempts));
                }
            }
            None => {
                effective_usage = synthetic_usage_from_attempts(&attempts);
            }
        }
    }
    let round = RoundData {
        run_id: round.run_id.clone(),
        round_no: round.round_no,
        target_revision: round.target_revision,
        input_revision: round.input_revision,
        control_epoch: round.control_epoch,
        retry_granted: round.retry_granted,
        report_ids: round.report_ids.clone(),
        message_ids: round.message_ids.clone(),
        context_digest: round.context_digest.clone(),
        request_text: round.request_text.clone(),
        planning_reason: round.planning_reason.clone(),
    };
    let bypass_pid = problem_id.clone();
    let retried = state
        .store
        .with_tx(move |tx| {
            let now = now_rfc3339();
            let row = tx
                .query_row(
                    "SELECT status, control_version, control_epoch, target_revision, model_retry_count FROM problems WHERE id=?1",
                    params![problem_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, i64>(4)?,
                        ))
                    },
                )
                .optional()?;
            let Some((status, version, current_epoch, current_target_rev, retry_count)) = row else {
                return Ok(false);
            };
            // A reply that belongs to a superseded control epoch/target or a
            // terminal problem is discarded exactly like a late commit: it
            // must not consume the automatic retry budget.
            let terminal = matches!(status.as_str(), "stopping" | "stopped" | "completed" | "ended");
            let control_changed = terminal
                || current_epoch != round.control_epoch
                || current_target_rev != round.target_revision;
            let run_status = if control_changed { "aborted" } else { "failed" };
            tx.execute(
                "UPDATE decision_runs SET status=?1, plan_json=?2, error_code=?3, error_message=?4, usage_json=?5, finished_at=?6 WHERE id=?7",
                params![
                    run_status,
                    plan_json,
                    err_code,
                    err_message,
                    effective_usage
                        .as_ref()
                        .map(|u| serde_json::to_string(u).unwrap_or_else(|_| "{}".into())),
                    now,
                    round.run_id
                ],
            )?;
            if let Some(u) = &effective_usage {
                add_usage_tx(tx, &problem_id, u, &now)?;
            }
            if control_changed {
                crate::store::Store::append_event_tx(
                    tx,
                    &problem_id,
                    "round_discarded",
                    json!({"run_id": round.run_id, "reason": "control_changed", "error_code": err_code}),
                    retention,
                    &now,
                )?;
                return Ok(false);
            }
            crate::store::Store::append_event_tx(
                tx,
                &problem_id,
                "round_failed",
                json!({
                    "run_id": round.run_id,
                    "round_no": round.round_no,
                    "error_code": err_code,
                    "message": err_message,
                }),
                retention,
                &now,
            )?;
            if status != "running" {
                return Ok(false);
            }
            if retryable && retry_count < MAX_MODEL_AUTO_RETRIES {
                let attempt = retry_count + 1;
                tx.execute(
                    "UPDATE problems SET model_retry_count=?1, updated_at=?2 WHERE id=?3 AND status='running'",
                    params![attempt, now, problem_id],
                )?;
                crate::store::Store::append_event_tx(
                    tx,
                    &problem_id,
                    "model_retry",
                    json!({
                        "run_id": round.run_id,
                        "round_no": round.round_no,
                        "error_code": err_code,
                        "attempt": attempt,
                        "max_retries": MAX_MODEL_AUTO_RETRIES,
                        "message": truncate_chars(&err_message_with_attempts, MODEL_RETRY_EVENT_MESSAGE_MAX_CHARS),
                    }),
                    retention,
                    &now,
                )?;
                return Ok(true);
            }
            let new_version = version + 1;
            let reason = if retryable {
                let mut details = json!({
                    "auto_retry_attempts": MAX_MODEL_AUTO_RETRIES,
                    "max_auto_retries": MAX_MODEL_AUTO_RETRIES,
                });
                if let Some(list) = &attempts_detail {
                    if let serde_json::Value::Object(map) = &mut details {
                        map.insert("attempts".to_string(), list.clone());
                    }
                }
                WaitingReason::with_details(
                    waiting_code,
                    format!(
                        "已自动重试 {} 次仍失败：{}。没有提交新状态或新任务，待处理报告已保留；请明确重试。",
                        MAX_MODEL_AUTO_RETRIES, err_message_with_attempts
                    ),
                    details,
                )
            } else if truncation_exhausted {
                waiting_with_attempts(
                    waiting_code,
                    format!(
                        "决策模型输出被 max_tokens 截断（已自动提升 max_tokens 仍被截断）：{}。没有提交新状态或新任务，待处理报告已保留；请提高 max_tokens 或降低思考强度后明确重试。",
                        err_message_with_attempts
                    ),
                    attempts_detail,
                )
            } else {
                waiting_with_attempts(
                    waiting_code,
                    format!(
                        "决策模型调用失败：{}。没有提交新状态或新任务，待处理报告已保留；请明确重试。",
                        err_message_with_attempts
                    ),
                    attempts_detail,
                )
            };
            let waiting_json = serde_json::to_string(&reason).unwrap_or_else(|_| "{}".into());
            let wait_code = reason.code.as_str().to_string();
            let wait_message = reason.message.clone();
            tx.execute(
                "UPDATE problems SET status='waiting_user', waiting_json=?1, control_version=?2, updated_at=?3 WHERE id=?4 AND status='running'",
                params![waiting_json, new_version, now, problem_id],
            )?;
            let change_set_id = new_id("chs");
            let mut status_change = StateChangeInput::new(
                "engine",
                "engine",
                "engine",
                "problem",
                &problem_id,
                "status_changed",
            );
            status_change.before_ref = Some("status:running".to_string());
            status_change.after_ref = Some("status:waiting_user".to_string());
            status_change.reason_code = Some(wait_code.clone());
            status_change.reason = Some(wait_message.clone());
            status_change.run_id = Some(round.run_id.clone());
            status_change.change_set_id = Some(change_set_id.clone());
            record_state_change_tx(tx, &problem_id, &status_change, &now)?;
            record_blocker_opened_tx(
                tx,
                &problem_id,
                &wait_code,
                &wait_message,
                &format!("run:{}", round.run_id),
                "engine",
                "engine",
                "engine",
                Some(&round.run_id),
                Some(&change_set_id),
                &now,
            )?;
            crate::store::Store::append_event_tx(
                tx,
                &problem_id,
                "waiting",
                json!({
                    "status": "waiting_user",
                    "control_version": new_version,
                    "waiting_reason": reason,
                    "error_code": err_code,
                }),
                retention,
                &now,
            )?;
            Ok(false)
        })
        .await?;
    if retried {
        // The coordinator is woken by the transaction commit; make sure the
        // next round is not held behind the report-batching wait window.
        state.runtime.clear_batch_wait(&bypass_pid);
        state.runtime.request_batch_bypass(&bypass_pid);
    }
    Ok(())
}

fn add_usage_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    usage: &ModelUsage,
    now: &str,
) -> AppResult<()> {
    crate::store::add_usage_tx(tx, problem_id, Some(usage), 0, now)
}

fn dedup_preserve(items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.iter().any(|x: &String| x == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Task dedupe helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct MaterialBrief {
    id: String,
    filename: String,
    sha256: String,
    version_no: i64,
}

#[derive(Clone, Debug)]
struct ResolvedMaterials {
    complete: bool,
    versions: Vec<String>,
}

fn load_material_briefs_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
) -> AppResult<Vec<MaterialBrief>> {
    let mut stmt = tx.prepare(
        "SELECT id, filename, sha256, version_no FROM materials WHERE problem_id=?1 ORDER BY version_no DESC, id ASC",
    )?;
    let rows = stmt.query_map(params![problem_id], |r| {
        Ok(MaterialBrief {
            id: r.get(0)?,
            filename: r.get(1)?,
            sha256: r.get(2)?,
            version_no: r.get(3)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn resolve_task_materials(
    kind: TaskKind,
    requirements: &[MaterialRequirement],
    materials: &[MaterialBrief],
) -> ResolvedMaterials {
    let mut versions = Vec::new();
    let mut complete = true;
    if !requirements.is_empty() {
        for req in requirements {
            let mut matches: Vec<&MaterialBrief> = materials
                .iter()
                .filter(|m| {
                    m.filename == req.name
                        && req
                            .sha256
                            .as_deref()
                            .map(|sha| m.sha256 == sha)
                            .unwrap_or(true)
                })
                .collect();
            matches.sort_by_key(|m| std::cmp::Reverse(m.version_no));
            if let Some(m) = matches.first() {
                versions.push(m.id.clone());
            } else {
                complete = false;
            }
        }
    } else if kind.uses_materials() {
        let mut seen = HashSet::new();
        for m in materials {
            if seen.insert(m.filename.clone()) {
                versions.push(m.id.clone());
            }
        }
    }
    versions.sort();
    versions.dedup();
    ResolvedMaterials { complete, versions }
}

fn load_latest_attempt_versions_tx(
    tx: &Transaction<'_>,
    task_id: &str,
    current_attempt_id: Option<&str>,
) -> AppResult<Vec<String>> {
    let json_opt: Option<String> = if let Some(aid) = current_attempt_id {
        tx.query_row(
            "SELECT material_versions_json FROM task_attempts WHERE id=?1 AND task_id=?2",
            params![aid, task_id],
            |r| r.get(0),
        )
        .optional()?
    } else {
        tx.query_row(
            "SELECT material_versions_json FROM task_attempts WHERE task_id=?1 ORDER BY attempt_no DESC LIMIT 1",
            params![task_id],
            |r| r.get(0),
        )
        .optional()?
    };
    let mut versions: Vec<String> = json_opt
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    versions.sort();
    versions.dedup();
    Ok(versions)
}

#[cfg(test)]
mod context_tests {
    use super::*;

    fn material_view(id: &str, filename: &str) -> MaterialView {
        MaterialView {
            id: id.to_string(),
            problem_id: "p1".to_string(),
            version_no: 1,
            filename: filename.to_string(),
            sha256: "a".repeat(64),
            size: 10,
            kind: MaterialKind::Text,
            mime: "text/plain".to_string(),
            encoding: None,
            share_allowed: false,
            probe: ProbeResult::default(),
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
        }
    }

    fn candidate(kb_id: &str, title: &str, source: &str, excerpt: &str) -> FingerprintCandidate {
        FingerprintCandidate {
            kb_id: kb_id.to_string(),
            title: title.to_string(),
            score: 0.75,
            source: source.to_string(),
            excerpt: excerpt.to_string(),
            material_version_id: Some("m1".to_string()),
            matched_fields: vec!["local".to_string()],
        }
    }

    fn fingerprint(
        id: &str,
        material_id: Option<&str>,
        kind: &str,
        candidates: Vec<FingerprintCandidate>,
        created_at: &str,
    ) -> FingerprintView {
        FingerprintView {
            id: id.to_string(),
            problem_id: "p1".to_string(),
            material_id: material_id.map(str::to_string),
            kind: kind.to_string(),
            task_id: None,
            attempt_id: None,
            status: if candidates.is_empty() {
                ModuleStatus::NoMatch
            } else {
                ModuleStatus::Ok
            },
            backend: "local-keyword".to_string(),
            candidates,
            error: None,
            created_at: created_at.to_string(),
        }
    }

    fn conflict(key: &str, value: &str) -> ConflictView {
        ConflictView {
            key: key.to_string(),
            status: "pending".to_string(),
            message: format!("冲突 {key}：{value}"),
            sides: vec![
                ConflictSide {
                    value: value.to_string(),
                    report_id: "rep1".to_string(),
                    task_id: "t1".to_string(),
                    task_title: Some("任务".to_string()),
                    attempt_id: "a1".to_string(),
                    material_versions: vec!["m1".to_string()],
                    summary: format!("摘要 {value}"),
                    evidence: vec![format!("证据 {value}")],
                },
                ConflictSide {
                    value: "other".to_string(),
                    report_id: "rep2".to_string(),
                    task_id: "t2".to_string(),
                    task_title: None,
                    attempt_id: "a2".to_string(),
                    material_versions: vec!["m1".to_string()],
                    summary: "另一侧摘要".to_string(),
                    evidence: Vec::new(),
                },
            ],
        }
    }

    fn source(key: &str, title: &str, url: &str, shared: bool, count: usize) -> SourceReference {
        SourceReference {
            key: key.to_string(),
            url: Some(url.to_string()),
            title: Some(title.to_string()),
            origins: vec![SourceOrigin {
                kind: "fingerprint".to_string(),
                ref_id: "fpr1".to_string(),
                label: Some(title.to_string()),
                task_id: Some("t1".to_string()),
                material_versions: vec!["m1".to_string()],
                mentions: 2,
            }],
            kinds: vec!["fingerprint".to_string(), "search".to_string()],
            shared,
            independent_evidence_count: count,
        }
    }

    fn snapshot_state(
        materials: Vec<MaterialView>,
        fingerprints: Vec<FingerprintView>,
        conflicts: Vec<ConflictView>,
        sources: Vec<SourceReference>,
    ) -> ProblemState {
        let now = "2026-01-01T00:00:00.000Z".to_string();
        ProblemState {
            problem: ProblemView {
                id: "p1".to_string(),
                title: "测试".to_string(),
                target: "目标".to_string(),
                target_revision: 1,
                project_revision: 1,
                status: ProblemStatus::Running,
                control_version: 1,
                control_epoch: 0,
                waiting_reason: None,
                outcome: None,
                completion: None,
                private_markers: Vec::new(),
                created_at: now.clone(),
                updated_at: now.clone(),
            },
            materials,
            fingerprints,
            tasks: Vec::new(),
            reports: Vec::new(),
            candidates: Vec::new(),
            conclusions: Vec::new(),
            messages: Vec::new(),
            runs: Vec::new(),
            snapshots: Vec::new(),
            missing_materials: Vec::new(),
            conflicts,
            sources,
            state: FactStateView::default(),
            knowledge: Vec::new(),
            usage: UsageView::default(),
            budget: BudgetView {
                max_cost_usd: None,
                max_wall_seconds: None,
                cost_spent_usd: 0.0,
                elapsed_wall_seconds: 0,
                cost_limit_reached: None,
                time_limit_reached: None,
            },
            progress: serde_json::from_value(json!({})).expect("progress defaults"),
            capabilities: CapabilitiesView {
                version: API_VERSION.to_string(),
                workflow: CapabilityModuleView {
                    mode: "test".to_string(),
                    configured: true,
                    detail: None,
                },
                fingerprint: CapabilityModuleView {
                    mode: "test".to_string(),
                    configured: true,
                    detail: None,
                },
                search: CapabilityModuleView {
                    mode: "test".to_string(),
                    configured: true,
                    detail: None,
                },
                dialogue: CapabilityModuleView {
                    mode: "test".to_string(),
                    configured: true,
                    detail: None,
                },
                max_workers: 1,
                max_upload_bytes: 1024,
                max_files_per_upload: 1,
                event_retention: None,
                supported_extensions: Vec::new(),
            },
            last_event_seq: 0,
            min_event_seq: 1,
            server_time: now,
        }
    }

    #[test]
    fn reference_sections_select_latest_sanitize_and_include_fields() {
        let marker = "PRIVATE_MARKER_CTX";
        let candidate_flag = "flag{ctx_reference_secret}";
        let policy = SharePolicy::new(vec![marker.to_string()]);
        let long_excerpt = format!("{marker} {candidate_flag} {}", "x".repeat(600));
        let snapshot = snapshot_state(
            vec![material_view("m1", "notes.txt")],
            vec![
                fingerprint(
                    "fpr_initial",
                    Some("m1"),
                    "initial",
                    vec![candidate(
                        "kb_initial",
                        &format!("标题 {marker}"),
                        &format!("https://example.invalid/{candidate_flag}"),
                        &long_excerpt,
                    )],
                    "2026-01-01T00:00:01.000Z",
                ),
                fingerprint(
                    "fpr_old_task",
                    Some("m1"),
                    "task",
                    vec![candidate(
                        "kb_old",
                        "旧任务",
                        "https://example.invalid/old",
                        "old",
                    )],
                    "2026-01-01T00:00:02.000Z",
                ),
                fingerprint(
                    "fpr_new_task",
                    Some("m1"),
                    "task",
                    vec![candidate(
                        "kb_new",
                        &format!("新任务 {marker}"),
                        "https://example.invalid/new",
                        &format!("摘录 {candidate_flag}"),
                    )],
                    "2026-01-01T00:00:03.000Z",
                ),
            ],
            vec![conflict(
                &format!("answer-{marker}"),
                &format!("left-{candidate_flag}"),
            )],
            vec![source(
                &format!("url:https://example.invalid/shared?k={marker}"),
                &format!("来源标题 {marker} {candidate_flag}"),
                &format!("https://example.invalid/shared?flag={candidate_flag}"),
                true,
                2,
            )],
        );

        let mut budget = 0usize;
        let fingerprints = build_context_fingerprints(&snapshot, &policy, &mut budget);
        assert_eq!(fingerprints.len(), 2, "initial + latest task only");
        assert_eq!(fingerprints[0].kind, "initial");
        assert_eq!(fingerprints[0].kb_id.as_deref(), Some("kb_initial"));
        assert_eq!(fingerprints[0].filename.as_deref(), Some("notes.txt"));
        assert_eq!(fingerprints[0].material_id.as_deref(), Some("m1"));
        assert_eq!(fingerprints[0].material_version_id.as_deref(), Some("m1"));
        assert_eq!(fingerprints[1].kb_id.as_deref(), Some("kb_new"));
        assert!(!fingerprints
            .iter()
            .any(|fp| fp.kb_id.as_deref() == Some("kb_old")));
        let fp_excerpt = fingerprints[0].excerpt.as_deref().unwrap();
        assert!(fp_excerpt.chars().count() <= 400);
        assert!(fp_excerpt.contains("[REDACTED_PRIVATE]"));
        assert!(fp_excerpt.contains("[REDACTED_CANDIDATE]"));
        assert!(!fp_excerpt.contains(marker));
        assert!(!fp_excerpt.contains(candidate_flag));

        let conflicts = build_context_conflicts(&snapshot, &policy, &mut budget);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].sides.len(), 2);
        assert_eq!(conflicts[0].sides[0].material_versions, vec!["m1"]);
        let conflict_json = serde_json::to_string(&conflicts[0]).unwrap();
        assert!(!conflict_json.contains(marker));
        assert!(!conflict_json.contains(candidate_flag));
        assert!(conflict_json.contains("[REDACTED_PRIVATE]"));
        assert!(conflict_json.contains("[REDACTED_CANDIDATE]"));

        let sources = build_context_sources(&snapshot, &policy, &mut budget);
        assert_eq!(sources.len(), 1);
        assert!(sources[0].shared);
        assert_eq!(sources[0].independent_evidence_count, 2);
        assert_eq!(sources[0].kinds.len(), 2);
        assert_eq!(sources[0].origins.len(), 1);
        let source_json = serde_json::to_string(&sources[0]).unwrap();
        assert!(!source_json.contains(marker));
        assert!(!source_json.contains(candidate_flag));
        assert!(source_json.contains("[REDACTED_PRIVATE]"));
        assert!(source_json.contains("[REDACTED_CANDIDATE]"));
    }

    #[test]
    fn reference_sections_enforce_caps_truncation_and_total_budget() {
        let policy = SharePolicy::default();
        let mut materials = Vec::new();
        let mut fingerprints = Vec::new();
        for index in 0..40 {
            let id = format!("m{index}");
            let filename = format!("file-{index}.txt");
            materials.push(material_view(&id, &filename));
            fingerprints.push(fingerprint(
                &format!("fpr{index}"),
                Some(&id),
                "initial",
                vec![candidate(
                    &format!("kb{index}"),
                    &"标".repeat(500),
                    "https://example.invalid/",
                    &"摘".repeat(1200),
                )],
                &format!("2026-01-01T00:00:{index:02}.000Z"),
            ));
        }
        let conflicts: Vec<ConflictView> = (0..25)
            .map(|index| {
                let value = "冲".repeat(800);
                conflict(&format!("key-{index}"), &value)
            })
            .collect();
        let mut sources: Vec<SourceReference> = (0..35)
            .map(|index| {
                source(
                    &format!("key-{index:02}"),
                    &"源".repeat(800),
                    &format!("https://example.invalid/{index}"),
                    index % 2 == 0,
                    index % 5,
                )
            })
            .collect();
        // A shared source with a late lexical key must be prioritized.
        sources.push(SourceReference {
            key: "key-zz-shared".to_string(),
            url: Some("https://example.invalid/zz".to_string()),
            title: Some("shared".to_string()),
            origins: Vec::new(),
            kinds: vec!["search".to_string()],
            shared: true,
            independent_evidence_count: 3,
        });
        let snapshot = snapshot_state(materials, fingerprints, conflicts, sources);

        let mut used = 0usize;
        let fingerprints = build_context_fingerprints(&snapshot, &policy, &mut used);
        assert_eq!(fingerprints.len(), DECISION_MAX_FINGERPRINTS);
        let mut fp_json_chars = 0usize;
        for item in &fingerprints {
            fp_json_chars += decision_fingerprint_chars(item);
            assert!(item.title.as_deref().unwrap().chars().count() <= 200);
            assert!(item.excerpt.as_deref().unwrap().chars().count() <= 400);
        }
        assert_eq!(used, fp_json_chars);
        assert!(used <= DECISION_EXTRA_CONTEXT_MAX_CHARS);

        // Continue with the same budget: conflicts and sources must stay bounded.
        let conflicts = build_context_conflicts(&snapshot, &policy, &mut used);
        assert!(conflicts.len() <= DECISION_MAX_CONFLICTS);
        assert!(!conflicts.is_empty());
        for item in &conflicts {
            assert!(item.message.chars().count() <= 500);
            for side in &item.sides {
                assert!(side.value.chars().count() <= 300);
                assert!(side.summary.chars().count() <= 300);
                assert!(side.evidence.iter().all(|e| e.chars().count() <= 300));
            }
        }
        let sources = build_context_sources(&snapshot, &policy, &mut used);
        assert!(sources.len() <= DECISION_MAX_SOURCES);
        assert!(
            used <= DECISION_EXTRA_CONTEXT_MAX_CHARS,
            "total reference context chars {used} exceeded cap"
        );
        let mut recomputed = 0usize;
        for item in &fingerprints {
            recomputed += decision_fingerprint_chars(item);
        }
        for item in &conflicts {
            recomputed += decision_conflict_chars(item);
        }
        for item in &sources {
            recomputed += decision_source_chars(item);
        }
        assert_eq!(used, recomputed);

        // Source priority and cap are tested independently with a small entry set.
        let mut limited_sources: Vec<SourceReference> = (0..35)
            .map(|index| {
                source(
                    &format!("k-{index:02}"),
                    "标题",
                    &format!("https://example.invalid/{index}"),
                    false,
                    1,
                )
            })
            .collect();
        limited_sources.push(source(
            "k-zz",
            "共享来源",
            "https://example.invalid/shared",
            true,
            4,
        ));
        let source_snapshot = snapshot_state(Vec::new(), Vec::new(), Vec::new(), limited_sources);
        let mut source_used = 0usize;
        let sources = build_context_sources(&source_snapshot, &policy, &mut source_used);
        assert_eq!(sources.len(), DECISION_MAX_SOURCES);
        assert_eq!(sources[0].key, "k-zz");
        assert!(sources[0].shared);

        let conflict_snapshot = snapshot_state(
            Vec::new(),
            Vec::new(),
            (0..25)
                .map(|index| conflict(&format!("key-{index}"), "value"))
                .collect(),
            Vec::new(),
        );
        let mut conflict_used = 0usize;
        let conflicts = build_context_conflicts(&conflict_snapshot, &policy, &mut conflict_used);
        assert_eq!(conflicts.len(), DECISION_MAX_CONFLICTS);
    }

    #[test]
    fn context_fingerprints_include_report_kind_without_material_and_keep_latest_per_task() {
        let policy = SharePolicy::default();
        let mut old = fingerprint(
            "fpr_report_old",
            None,
            "report",
            vec![candidate(
                "kb-old",
                "旧报告",
                "https://example.invalid/old",
                "旧",
            )],
            "2026-01-01T00:00:01.000Z",
        );
        old.task_id = Some("task-1".to_string());
        old.attempt_id = Some("att-1".to_string());
        let mut new = fingerprint(
            "fpr_report_new",
            None,
            "report",
            vec![candidate(
                "kb-new",
                "新报告",
                "https://example.invalid/new",
                "新",
            )],
            "2026-01-01T00:00:02.000Z",
        );
        new.task_id = Some("task-1".to_string());
        new.attempt_id = Some("att-2".to_string());
        let mut other = fingerprint(
            "fpr_report_other",
            None,
            "report",
            Vec::new(),
            "2026-01-01T00:00:03.000Z",
        );
        other.task_id = Some("task-2".to_string());
        other.attempt_id = Some("att-3".to_string());
        other.status = ModuleStatus::NoMatch;

        let snapshot = snapshot_state(Vec::new(), vec![old, new, other], Vec::new(), Vec::new());
        let mut used = 0usize;
        let fingerprints = build_context_fingerprints(&snapshot, &policy, &mut used);
        assert_eq!(
            fingerprints.len(),
            2,
            "one latest report fingerprint per task"
        );
        assert!(fingerprints.iter().all(|fp| fp.kind == "report"));
        assert!(fingerprints
            .iter()
            .all(|fp| fp.material_id.is_none() && fp.material_version_id.is_none()));
        assert!(fingerprints
            .iter()
            .any(|fp| fp.kb_id.as_deref() == Some("kb-new")
                && fp.task_id.as_deref() == Some("task-1")));
        assert!(!fingerprints
            .iter()
            .any(|fp| fp.kb_id.as_deref() == Some("kb-old")));
        assert!(fingerprints.iter().any(
            |fp| fp.status == ModuleStatus::NoMatch && fp.task_id.as_deref() == Some("task-2")
        ));
    }

    fn report_view(
        id: &str,
        task_id: &str,
        attempt_id: &str,
        summary: &str,
        known: Vec<String>,
    ) -> ReportView {
        ReportView {
            id: id.to_string(),
            problem_id: "p1".to_string(),
            task_id: task_id.to_string(),
            task_title: Some(format!("任务 {task_id}")),
            attempt_id: attempt_id.to_string(),
            status: ReportStatus::Completed,
            summary: summary.to_string(),
            known,
            unknown: Vec::new(),
            blockers: Vec::new(),
            error: None,
            snapshot_id: Some("snap_1".to_string()),
            log_path: Some("problems/p1/attempt.log".to_string()),
            late: false,
            processed_round: None,
            candidates: vec![CandidateFinding {
                value: "flag{raw_candidate}".to_string(),
                location: None,
                excerpt: None,
            }],
            created_at: "2026-01-01T00:00:01.000Z".to_string(),
        }
    }

    #[test]
    fn new_reports_are_bounded_deduped_and_sanitized() {
        let marker = "PRIVATE_MARKER_REPORT_COMPACT";
        let flag = "flag{report_compact_candidate}";
        let policy = SharePolicy::new(vec![marker.to_string()]);
        let summary = format!("{marker} {flag} {}", "S".repeat(4_000));
        let mut known: Vec<String> = (0..12)
            .map(|i| format!("known-{i} {marker} {flag} {}", "K".repeat(4_000)))
            .collect();
        known.push(format!("known-0 {marker} {flag} {}", "K".repeat(4_000)));
        let report = report_view("rep_1", "task_1", "att_1", &summary, known);
        let out = sanitize_new_report(&report, &policy);

        assert!(
            out.summary.chars().count() <= NEW_REPORT_SUMMARY_MAX_CHARS,
            "summary: {}",
            out.summary.chars().count()
        );
        for entry in out.known.iter().chain(out.unknown.iter()) {
            assert!(entry.chars().count() <= NEW_REPORT_ENTRY_MAX_CHARS);
        }
        let content_chars: usize = out.summary.chars().count()
            + out.error.as_ref().map(|e| e.chars().count()).unwrap_or(0)
            + out.known.iter().map(|e| e.chars().count()).sum::<usize>()
            + out.unknown.iter().map(|e| e.chars().count()).sum::<usize>()
            + out
                .blockers
                .iter()
                .map(|b| b.message.chars().count())
                .sum::<usize>();
        assert!(
            content_chars <= NEW_REPORT_TOTAL_CHARS,
            "report content {content_chars} exceeded budget"
        );
        assert!(
            !out.known.is_empty(),
            "bounded report still keeps known data"
        );
        let mut unique: Vec<&String> = out.known.iter().collect();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            out.known.len(),
            "duplicate known entries removed"
        );
        assert!(out.candidates.is_empty());
        let json = serde_json::to_string(&out).unwrap();
        assert!(!json.contains(marker));
        assert!(!json.contains(flag));
        assert!(json.contains("[REDACTED_PRIVATE]"));
        assert!(json.contains("[REDACTED_CANDIDATE]"));
    }

    #[test]
    fn recent_and_task_reports_are_compact_summaries() {
        let policy = SharePolicy::default();
        let known = vec![format!("stdout: {}", "O".repeat(2_000))];
        let report = report_view(
            "rep_1",
            "task_1",
            "att_1",
            &"Q".repeat(2_000),
            known.clone(),
        );
        let recent = compact_recent_report(&report, &policy);
        assert!(recent.summary.chars().count() <= RECENT_REPORT_SUMMARY_MAX_CHARS);
        assert!(recent.known.len() <= 1);
        assert!(recent
            .known
            .iter()
            .all(|e| e.chars().count() <= RECENT_REPORT_EXCERPT_MAX_CHARS));
        assert!(recent.unknown.is_empty());
        assert!(recent.blockers.is_empty());
        assert!(recent.candidates.is_empty());

        let task_report = compact_task_report(&report, &policy);
        assert!(task_report.summary.chars().count() <= TASK_REPORT_SUMMARY_MAX_CHARS);
        assert!(task_report.known.len() <= 1);
        assert!(task_report
            .known
            .iter()
            .all(|e| e.chars().count() <= TASK_REPORT_EXCERPT_MAX_CHARS));
        assert!(task_report.unknown.is_empty());
        assert!(task_report.candidates.is_empty());
    }

    #[test]
    fn task_input_json_strings_are_sanitized_and_truncated() {
        let marker = "PRIVATE_MARKER_TASK_INPUT";
        let policy = SharePolicy::new(vec![marker.to_string()]);
        let input = json!({
            "command": format!("{marker} {}", "x".repeat(5_000)),
            "nested": {"items": [marker, "y".repeat(5_000)]}
        });
        let out = sanitize_json_strings_bounded(&input, &policy, TASK_INPUT_STRING_MAX_CHARS);
        let serialized = serde_json::to_string(&out).unwrap();
        assert!(!serialized.contains(marker));
        assert!(serialized.contains("[REDACTED_PRIVATE]"));
        let command = out["command"].as_str().unwrap();
        assert!(command.chars().count() <= TASK_INPUT_STRING_MAX_CHARS);
        let item = out["nested"]["items"][1].as_str().unwrap();
        assert!(item.chars().count() <= TASK_INPUT_STRING_MAX_CHARS);
    }

    #[test]
    fn state_lists_are_bounded_deduped_and_prefer_recent_entries() {
        let marker = "PRIVATE_MARKER_STATE";
        let flag = "flag{state_candidate}";
        let policy = SharePolicy::new(vec![marker.to_string()]);
        let mut facts: Vec<String> = (0..60)
            .map(|i| format!("fact-{i:02} {marker} {flag} {}", "F".repeat(800)))
            .collect();
        facts.push(facts[0].clone());
        let out = bounded_state_list(&policy, &facts);
        assert!(out.len() <= STATE_LIST_MAX_ITEMS);
        assert!(!out.is_empty());
        assert!(out
            .iter()
            .all(|fact| fact.chars().count() <= STATE_LIST_ITEM_MAX_CHARS));
        let total: usize = out.iter().map(|f| f.chars().count()).sum();
        assert!(total <= STATE_LIST_TOTAL_CHARS, "total chars {total}");
        let last = "fact-59 [REDACTED_PRIVATE] [REDACTED_CANDIDATE] ";
        assert!(
            out.iter().any(|fact| fact.starts_with(last)),
            "latest fact should be retained: {:?}",
            out.first()
        );
        assert!(
            !out.iter().any(|fact| fact.starts_with("fact-00 ")),
            "oldest facts should be dropped when over budget"
        );
        let joined = out.join("\n");
        assert!(!joined.contains(marker));
        assert!(!joined.contains(flag));
        assert!(joined.contains("[REDACTED_PRIVATE]"));
        assert!(joined.contains("[REDACTED_CANDIDATE]"));
    }
}
