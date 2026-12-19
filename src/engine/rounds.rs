//! Workflow decision rounds: fresh-session planning, transactional commit,
//! stale-target handling and model failure recovery.

use super::{context_digest_tx, sanitize_json_strings, AppState};
use crate::error::{AppError, AppResult};
use crate::privacy::sanitize_text;
use crate::store::{task_dedupe_key, ProblemRecord};
use crate::types::*;
use crate::util::{new_id, now_rfc3339, truncate_chars};
use crate::workflow::PlannerError;
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;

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
        let Some(record) = state.store.get_problem_record(problem_id).await? else {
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
        let snapshot = state.load_state(problem_id).await?;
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
        let retry = record.retry_granted || pending_messages.iter().any(|m| m.grant_retry);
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
    let retry_granted = record.retry_granted || pending_messages.iter().any(|m| m.grant_retry);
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
                    "SELECT status, target_revision, control_epoch, control_version, input_revision FROM problems WHERE id=?1",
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
            let Some((status, cur_target_rev, cur_epoch, _control_version, cur_input_revision)) = current else {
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
                    cur_input_revision,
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
                    "input_revision": cur_input_revision,
                    "pending_reports": report_ids.len(),
                    "pending_messages": message_ids.len(),
                    "planning_reason": planning_reason,
                }),
                state.store.event_retention(),
                &now,
            )?;
            Ok(Some((round_no, digest, event, cur_input_revision)))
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
            if let Ok(bytes) = tokio::fs::read(state.store.blob_path(&m.sha256)).await {
                let text = String::from_utf8_lossy(&bytes);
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
        .map(|r| sanitize_report(r, policy))
        .collect();
    let recent_reports: Vec<ReportView> = snapshot
        .reports
        .iter()
        .filter(|r| !r.late)
        .rev()
        .take(20)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|r| sanitize_report(r, policy))
        .collect();
    let _ = pending_report_ids;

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
            input: sanitize_json_strings(&t.input, policy),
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
            latest_report: t.latest_report.as_ref().map(|r| sanitize_report(r, policy)),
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
        facts: record
            .state
            .facts
            .iter()
            .map(|s| sanitize_text(policy, s))
            .collect(),
        assumptions: record
            .state
            .assumptions
            .iter()
            .map(|s| sanitize_text(policy, s))
            .collect(),
        excluded: record
            .state
            .excluded
            .iter()
            .map(|s| sanitize_text(policy, s))
            .collect(),
    };

    let recent_conclusions: Vec<ConclusionView> = snapshot
        .conclusions
        .iter()
        .rev()
        .take(3)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|c| {
            let mut c = c.clone();
            c.content = sanitize_text(policy, &c.content);
            c.facts = c.facts.iter().map(|s| sanitize_text(policy, s)).collect();
            c.evidence = c
                .evidence
                .iter()
                .map(|s| sanitize_text(policy, s))
                .collect();
            c.request_text = c.request_text.as_ref().map(|s| sanitize_text(policy, s));
            c
        })
        .collect();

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
        recent_conclusions,
        retry_granted: record.retry_granted || pending_messages.iter().any(|m| m.grant_retry),
        usage: record.usage.clone(),
        now: now_rfc3339(),
    })
}

fn sanitize_report(r: &ReportView, policy: &SharePolicy) -> ReportView {
    let mut out = r.clone();
    out.summary = sanitize_text(policy, &r.summary);
    out.known = r.known.iter().map(|s| sanitize_text(policy, s)).collect();
    out.unknown = r.unknown.iter().map(|s| sanitize_text(policy, s)).collect();
    out.error = r.error.as_ref().map(|s| sanitize_text(policy, s));
    out.blockers = r
        .blockers
        .iter()
        .map(|b| Blocker {
            code: b.code.clone(),
            message: sanitize_text(policy, &b.message),
            name: b.name.as_ref().map(|s| sanitize_text(policy, s)),
            sha256: b.sha256.clone(),
            expected_version: b.expected_version.clone(),
        })
        .collect();
    // Raw candidate values are never sent to a planner.
    out.candidates = Vec::new();
    out.task_title = r.task_title.as_ref().map(|s| sanitize_text(policy, s));
    out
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

    // Merge global knowledge state.
    let old_state: FactState = serde_json::from_str(&state_json).unwrap_or_default();
    let facts = merge_unique(&old_state.facts, &plan.facts, 300);
    let assumptions = dedup_preserve(&plan.assumptions);
    let excluded = merge_unique(&old_state.excluded, &plan.excluded, 300);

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
        "UPDATE problems SET state_json=?1, decided_revision=?2, retry_granted=CASE WHEN ?3 THEN 0 ELSE retry_granted END, waiting_json=NULL, updated_at=?4 WHERE id=?5",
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
    let err_code = err.code().to_string();
    let waiting_code = err.waiting_code();
    let err_message = truncate_chars(&err.message, 800);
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
    state
        .store
        .with_tx(move |tx| {
            let now = now_rfc3339();
            let row = tx
                .query_row(
                    "SELECT status, control_version FROM problems WHERE id=?1",
                    params![problem_id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                )
                .optional()?;
            let Some((status, version)) = row else {
                return Ok(());
            };
            let terminal = matches!(status.as_str(), "stopping" | "stopped" | "completed" | "ended");
            let run_status = if terminal { "aborted" } else { "failed" };
            tx.execute(
                "UPDATE decision_runs SET status=?1, plan_json=?2, error_code=?3, error_message=?4, usage_json=?5, finished_at=?6 WHERE id=?7",
                params![
                    run_status,
                    plan_json,
                    err_code,
                    err_message,
                    usage.as_ref().map(|u| serde_json::to_string(u).unwrap_or_else(|_| "{}".into())),
                    now,
                    round.run_id
                ],
            )?;
            if let Some(u) = &usage {
                add_usage_tx(tx, &problem_id, u, &now)?;
            }
            if terminal {
                crate::store::Store::append_event_tx(
                    tx,
                    &problem_id,
                    "round_discarded",
                    json!({"run_id": round.run_id, "reason": "control_changed", "error_code": err_code}),
                    retention,
                    &now,
                )?;
                return Ok(());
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
            if status == "running" {
                let new_version = version + 1;
                let reason = WaitingReason::new(
                    waiting_code,
                    format!(
                        "决策模型调用失败：{}。没有提交新状态或新任务，待处理报告已保留；请明确重试。",
                        err_message
                    ),
                );
                let waiting_json = serde_json::to_string(&reason).unwrap_or_else(|_| "{}".into());
                tx.execute(
                    "UPDATE problems SET status='waiting_user', waiting_json=?1, control_version=?2, updated_at=?3 WHERE id=?4 AND status='running'",
                    params![waiting_json, new_version, now, problem_id],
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
            }
            Ok(())
        })
        .await?;
    Ok(())
}

fn add_usage_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    usage: &ModelUsage,
    now: &str,
) -> AppResult<()> {
    let old_json: String = tx.query_row(
        "SELECT usage_json FROM problems WHERE id=?1",
        params![problem_id],
        |r| r.get(0),
    )?;
    let mut old: Value = serde_json::from_str(&old_json).unwrap_or_else(|_| json!({}));
    let old_prompt = old
        .get("prompt_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let old_completion = old
        .get("completion_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    old["prompt_tokens"] = json!(old_prompt + usage.prompt_tokens.unwrap_or(0));
    old["completion_tokens"] = json!(old_completion + usage.completion_tokens.unwrap_or(0));
    let cost = if usage.cost_usd.is_finite() && usage.cost_usd > 0.0 {
        usage.cost_usd
    } else {
        0.0
    };
    tx.execute(
        "UPDATE problems SET usage_json=?1, cost_spent_usd=cost_spent_usd+?2, updated_at=?3 WHERE id=?4",
        params![
            serde_json::to_string(&old).unwrap_or_else(|_| "{}".into()),
            cost,
            now,
            problem_id
        ],
    )?;
    Ok(())
}

fn merge_unique(base: &[String], extra: &[String], limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    for item in base.iter().chain(extra.iter()) {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.iter().any(|x: &String| x == trimmed) {
            out.push(trimmed.to_string());
        }
        if out.len() >= limit {
            break;
        }
    }
    out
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
