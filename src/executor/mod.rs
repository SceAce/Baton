//! E — Executor: run one claimed attempt in an isolated workspace, snapshot
//! its files and publish exactly one report.
//!
//! # Lifecycle
//!
//! The main program claims an attempt (transitioning it to `running`) and then
//! calls [`Executor::run_attempt`]. This method:
//!
//! 1. Loads the attempt context, task, problem and materials.
//! 2. Prepares an isolated workspace (fresh copy from read-only blobs, or the
//!    already-restored workspace for restored attempts).
//! 3. Executes the task by kind.
//! 4. Writes and atomically publishes a snapshot for every non-cancelled
//!    outcome (completed, failed, waiting for material, timed out).
//! 5. Finalizes the attempt exactly once through
//!    [`Store::finalize_attempt`], which atomically records the report, the
//!    snapshot index row and the task/problem transitions.
//!
//! Only a failure to load the context or a failure of `finalize_attempt`
//! itself is returned as `Err`. Every other internal failure is converted into
//! a `failed` report so the attempt never stays stuck in `running`. A cancelled
//! run is finalized as `cancelled` with no snapshot. A snapshot write failure
//! is explicit: the report becomes `failed` with an error prefixed by
//! `快照写入失败: ...`, the known/unknown results and blockers are preserved and
//! no snapshot index row is published.
//!
//! The executor only reads blobs; it never writes to `blobs/`, never touches
//! another attempt's workspace and never mutates tasks/problems/attempts rows
//! directly (except `set_attempt_material_versions`, which records the
//! material versions used by this attempt for Observer grouping).

mod inspect;
mod log;
mod prepare;
pub(crate) mod shell;
mod tasks;

use crate::config::AppConfig;
use crate::dialogue::DialogueService;
use crate::error::AppResult;
use crate::fingerprint::FingerprintService;
use crate::llm::ModelRouter;
use crate::search::SearchService;
use crate::snapshots::{self, SnapshotError};
use crate::store::{
    AttemptExecutionContext, AttemptFinalization, FinalizeResult, SnapshotRecordInput, Store,
};
use crate::tools::ToolManager;
use crate::types::{
    AttemptStatus, Blocker, MaterialView, ModelUsage, ReportStatus, SnapshotManifest, TaskKind,
};
use crate::util::now_rfc3339;
use futures_util::FutureExt;
use log::AttemptLog;
use prepare::{AttemptPaths, PreparedMaterials};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, RwLock};
use std::time::Instant;
use tokio_util::sync::CancellationToken;

/// Internal result of preparing/executing one attempt. Kept separate from
/// [`AttemptFinalization`] so snapshot handling can still adjust the status.
#[derive(Clone, Debug)]
pub(crate) struct TaskOutcome {
    pub status: ReportStatus,
    pub summary: String,
    pub known: Vec<String>,
    pub unknown: Vec<String>,
    pub blockers: Vec<Blocker>,
    pub error: Option<String>,
    pub external_calls: u64,
    /// Optional model usage (tokens/cost) reported by external tasks.
    pub usage: Option<ModelUsage>,
    /// Material versions used by this attempt (resolved by the executor).
    pub material_versions: Vec<String>,
    /// False only when the workspace itself could not be prepared safely; such
    /// runs are finalized without attempting a snapshot.
    pub allow_snapshot: bool,
}

impl TaskOutcome {
    pub(crate) fn empty() -> Self {
        Self {
            status: ReportStatus::Completed,
            summary: String::new(),
            known: Vec::new(),
            unknown: Vec::new(),
            blockers: Vec::new(),
            error: None,
            external_calls: 0,
            usage: None,
            material_versions: Vec::new(),
            allow_snapshot: true,
        }
    }

    pub(crate) fn failed(summary: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            status: ReportStatus::Failed,
            summary: summary.into(),
            error: Some(error.into()),
            ..Self::empty()
        }
    }

    pub(crate) fn cancelled(summary: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            status: ReportStatus::Cancelled,
            summary: summary.into(),
            error: Some(error.into()),
            ..Self::empty()
        }
    }

    pub(crate) fn waiting(summary: impl Into<String>, blockers: Vec<Blocker>) -> Self {
        Self {
            status: ReportStatus::WaitingMaterial,
            summary: summary.into(),
            blockers,
            ..Self::empty()
        }
    }
}

pub struct Executor {
    pub(crate) store: Arc<Store>,
    pub(crate) config: Arc<AppConfig>,
    /// Hot-reloaded config snapshot for handlers that must observe runtime
    /// changes (for example `[probe]` enablement) without restarting.
    live_config: RwLock<Arc<AppConfig>>,
    pub(crate) search: Arc<SearchService>,
    pub(crate) dialogue: Arc<DialogueService>,
    pub(crate) fingerprint: Arc<FingerprintService>,
    /// ToolsManager registry: input validation and tool metadata for dispatch.
    pub(crate) tools: Arc<ToolManager>,
    /// Unified model router used for low-cost exploration calls when the
    /// `exploration` role is configured (never in mock mode).
    exploration_router: RwLock<Option<Arc<ModelRouter>>>,
}

impl Executor {
    pub fn new(
        store: Arc<Store>,
        config: Arc<AppConfig>,
        search: Arc<SearchService>,
        dialogue: Arc<DialogueService>,
        fingerprint: Arc<FingerprintService>,
    ) -> Self {
        let tools = Arc::new(ToolManager::from_config(&config));
        let live_config = RwLock::new(config.clone());
        Self {
            store,
            config,
            live_config,
            search,
            dialogue,
            fingerprint,
            tools,
            exploration_router: RwLock::new(None),
        }
    }

    /// Replace the live config snapshot used by task handlers (hot reload).
    pub fn set_live_config(&self, config: &AppConfig) {
        let mut guard = self.live_config.write().unwrap_or_else(|e| e.into_inner());
        *guard = Arc::new(config.clone());
    }

    /// Attach a shared ToolsManager registry (config/API can provide the same instance).
    pub fn with_tools(mut self, tools: Arc<ToolManager>) -> Self {
        self.tools = tools;
        self
    }

    /// Attach the runtime model router (used by the `exploration` role).
    pub fn with_router(self, router: Arc<ModelRouter>) -> Self {
        self.set_router(router);
        self
    }

    /// Replace the runtime model router in place (config hot reload).
    pub fn set_router(&self, router: Arc<ModelRouter>) {
        let mut guard = self
            .exploration_router
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some(router);
    }

    /// Execute one claimed attempt and finalize it exactly once.
    pub async fn run_attempt(
        &self,
        problem_id: &str,
        task_id: &str,
        attempt_id: &str,
        cancel: CancellationToken,
    ) -> AppResult<FinalizeResult> {
        let ctx = self
            .store
            .load_attempt_context(
                problem_id,
                task_id,
                attempt_id,
                &self.config.global_private_markers,
            )
            .await?;

        // A repeated call for an attempt that already has a report must not
        // execute again, write another snapshot, or create a second report.
        if ctx.attempt.report_id.is_some() {
            tracing::info!(
                problem_id = %problem_id,
                task_id = %task_id,
                attempt_id = %attempt_id,
                "attempt already finalized; returning existing result"
            );
            return self.replay_finalize(&ctx).await;
        }

        self.execute_attempt(&ctx, &cancel).await
    }

    /// Return the existing finalize result without running or overwriting
    /// anything (used only for repeated `run_attempt` calls).
    async fn replay_finalize(&self, ctx: &AttemptExecutionContext) -> AppResult<FinalizeResult> {
        let status = match ctx.attempt.status {
            AttemptStatus::Completed => ReportStatus::Completed,
            AttemptStatus::Failed => ReportStatus::Failed,
            AttemptStatus::WaitingMaterial => ReportStatus::WaitingMaterial,
            AttemptStatus::Cancelled => ReportStatus::Cancelled,
            AttemptStatus::Interrupted => ReportStatus::Interrupted,
            _ => ReportStatus::Failed,
        };
        let fin = AttemptFinalization {
            problem_id: ctx.problem.id.clone(),
            task_id: ctx.task.id.clone(),
            attempt_id: ctx.attempt.id.clone(),
            status,
            summary: "运行已有结果，本次调用未重复执行或覆盖。".to_string(),
            known: Vec::new(),
            unknown: Vec::new(),
            blockers: Vec::new(),
            candidates: Vec::new(),
            error: None,
            snapshot: None,
            report_id: None,
            usage: None,
            external_calls: 0,
        };
        self.store.finalize_attempt(fin).await
    }

    /// Core attempt lifecycle. Every path funnels into exactly one
    /// `finalize_attempt` call.
    async fn execute_attempt(
        &self,
        ctx: &AttemptExecutionContext,
        cancel: &CancellationToken,
    ) -> AppResult<FinalizeResult> {
        let paths_result = prepare::resolve_attempt_paths(
            self.store.data_dir(),
            &ctx.attempt.workspace_path,
            &ctx.attempt.log_path,
        );
        let (paths, mut log) = match paths_result {
            Ok(paths) => {
                let log = match &paths.log_abs {
                    Some(path) => AttemptLog::open(path),
                    None => AttemptLog::disabled(),
                };
                (paths, log)
            }
            Err(err) => {
                // The workspace path itself is unsafe; refuse to touch it or
                // write a snapshot derived from it. Still finalize as failed.
                tracing::warn!(
                    problem_id = %ctx.problem.id,
                    task_id = %ctx.task.id,
                    attempt_id = %ctx.attempt.id,
                    error = %err,
                    "unsafe attempt workspace/log path"
                );
                let message = format!("工作区路径无效：{err}");
                let mut outcome = TaskOutcome::failed(message.clone(), message);
                outcome.allow_snapshot = false;
                outcome.material_versions = ctx.attempt.material_versions.clone();
                let mut disabled = AttemptLog::disabled();
                return self
                    .finalize_attempt(ctx, outcome, None, &mut disabled)
                    .await;
            }
        };

        self.write_log_header(ctx, &mut log);
        log.line(&format!("[executor] started_at: {}", now_rfc3339()));

        // 1. Cancellation before doing anything else.
        if ctx.attempt.cancel_requested || cancel.is_cancelled() {
            let reason = if ctx.attempt.cancel_requested {
                "运行记录已标记取消请求"
            } else {
                "取消令牌已触发"
            };
            log.line(&format!(
                "[executor] 运行在开始前已取消（{reason}），未准备工作区，未执行任务。"
            ));
            let mut outcome =
                TaskOutcome::cancelled("运行在开始前已被取消，任务未执行。", "任务已取消，未执行");
            outcome.allow_snapshot = false;
            outcome.material_versions = ctx.attempt.material_versions.clone();
            return self.finalize_attempt(ctx, outcome, None, &mut log).await;
        }

        // 2. Prepare and execute. Panics are converted into a failed report so
        //    the attempt can never be left running by a buggy handler/module.
        let pipeline = AssertUnwindSafe(self.run_pipeline(ctx, &paths, cancel, &mut log))
            .catch_unwind()
            .await;
        let mut outcome = match pipeline {
            Ok(outcome) => outcome,
            Err(_) => {
                log.line("[executor] 任务执行过程中发生内部异常，已转为失败报告并保留日志。");
                tracing::error!(
                    problem_id = %ctx.problem.id,
                    task_id = %ctx.task.id,
                    attempt_id = %ctx.attempt.id,
                    "executor pipeline panicked; finalizing as failed"
                );
                TaskOutcome::failed(
                    "执行器内部错误：任务执行过程中发生异常。",
                    "执行器内部错误：任务执行过程中发生异常",
                )
            }
        };

        // 3. Snapshot for every outcome except cancellation.
        let snapshot = self
            .maybe_write_snapshot(ctx, &paths, &mut outcome, cancel, &mut log)
            .await;

        // 4. Finalize (exactly once).
        self.finalize_attempt(ctx, outcome, snapshot, &mut log)
            .await
    }

    fn write_log_header(&self, ctx: &AttemptExecutionContext, log: &mut AttemptLog) {
        log.line("=== Baton attempt log ===");
        log.line(&format!("problem: {}", ctx.problem.id));
        log.line(&format!(
            "task: {} (kind={}, title={})",
            ctx.task.id,
            ctx.task.kind.as_str(),
            header_text(&ctx.task.title, 200)
        ));
        log.line(&format!(
            "attempt: {} (#{}, status={})",
            ctx.attempt.id,
            ctx.attempt.attempt_no,
            ctx.attempt.status.as_str()
        ));
        log.line(&format!("workspace: {}", ctx.attempt.workspace_path));
        log.line(&format!("log: {}", ctx.attempt.log_path));
        if let Some(restored) = &ctx.attempt.restored_from_snapshot_id {
            log.line(&format!("restored_from_snapshot: {restored}"));
        }
        if !ctx.attempt.material_versions.is_empty() {
            log.line(&format!(
                "attempt_material_versions: {}",
                ctx.attempt.material_versions.join(", ")
            ));
        }
    }

    /// Whether this task needs material copies in its workspace.
    ///
    /// Built-in tools follow `TaskKind::uses_materials()`. Custom CLI/MCP tools
    /// use the live `requires_materials` flag from the registry, so a tool that
    /// declares it needs no materials does not copy large VM attachments into
    /// every attempt (and does not hit the snapshot size cap for that reason).
    fn task_requires_materials(&self, task: &crate::store::ExecutionTask) -> bool {
        match task.kind {
            TaskKind::Custom => task
                .input
                .get("_tool")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .and_then(|name| self.tools.resolve_tool(name).ok())
                .map(|spec| spec.requires_materials)
                .unwrap_or(true),
            TaskKind::Fingerprint
                if task
                    .input
                    .get("query")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|query| !query.trim().is_empty()) =>
            {
                // Free-text fingerprint queries read the KB, not the workspace.
                // Explicit `requirements` are still resolved by prepare_materials.
                false
            }
            kind => kind.uses_materials(),
        }
    }

    /// Prepare the workspace/materials and dispatch the task handler.
    async fn run_pipeline(
        &self,
        ctx: &AttemptExecutionContext,
        paths: &AttemptPaths,
        cancel: &CancellationToken,
        log: &mut AttemptLog,
    ) -> TaskOutcome {
        let restored = ctx.attempt.restored_from_snapshot_id.is_some();
        let material_versions: Vec<String>;
        let used_materials: Vec<MaterialView>;

        if restored {
            material_versions = ctx.attempt.material_versions.clone();
            let mut used: Vec<MaterialView> = material_versions
                .iter()
                .filter_map(|id| ctx.materials.iter().find(|m| &m.id == id).cloned())
                .collect();
            if used.is_empty() {
                // Restored attempts should carry material versions from the
                // snapshot; fall back to the latest material versions so tasks
                // can still inspect/use the restored files.
                used = prepare::latest_per_filename(&ctx.materials);
            }
            used.sort_by(|a, b| a.id.cmp(&b.id));
            used.dedup_by(|a, b| a.id == b.id);
            used_materials = used;

            log.line("[prepare] 恢复运行：沿用主程序已恢复的工作区，不覆盖、不重新复制材料。");
            if let Err(err) =
                prepare::check_restored_workspace(&paths.workspace_abs, &paths.data_dir)
            {
                log.line(&format!("[prepare] 恢复运行的工作区不可用：{err}"));
                let mut outcome = TaskOutcome::failed(format!("恢复运行无法继续：{err}"), err);
                outcome.allow_snapshot = false;
                outcome.material_versions = material_versions;
                return outcome;
            }
            log.line(&format!(
                "[prepare] 本次使用材料版本（来自快照记录）：[{}]",
                material_versions.join(", ")
            ));
            // attempt.material_versions was written by the restore flow; no
            // need to overwrite it when it matches.
        } else {
            if let Err(err) =
                prepare::prepare_fresh_workspace(&paths.workspace_abs, &paths.data_dir)
            {
                log.line(&format!("[prepare] 创建工作区失败：{err}"));
                let mut outcome = TaskOutcome::failed(format!("准备工作区失败：{err}"), err);
                // Without a workspace there is nothing meaningful to snapshot.
                outcome.allow_snapshot = false;
                return outcome;
            }
            let requires_materials = self.task_requires_materials(&ctx.task);
            let prepared: PreparedMaterials = prepare::prepare_materials(
                self.store.as_ref(),
                &ctx.task,
                &ctx.materials,
                &paths.workspace_abs,
                requires_materials,
            );
            for line in &prepared.log_lines {
                log.line(line);
            }
            material_versions = prepared.material_versions.clone();
            used_materials = prepared.used_materials.clone();

            // Persist the material versions actually used so Observer candidate
            // grouping is correct (the attempt row may have been created with
            // a coarser preview).
            if let Err(err) = self
                .store
                .set_attempt_material_versions(&ctx.attempt.id, &material_versions)
                .await
            {
                log.line(&format!(
                    "[prepare] 记录本次使用的材料版本失败：{}",
                    err.message
                ));
                let mut outcome = TaskOutcome::failed(
                    format!("记录本次使用的材料版本失败：{}", err.message),
                    err.message.clone(),
                );
                outcome.material_versions = material_versions;
                return outcome;
            }
            log.line(&format!(
                "[prepare] 已记录本次使用材料版本：[{}]",
                material_versions.join(", ")
            ));

            if let Some(conflict) = prepared.conflict_error {
                log.line(&format!("[prepare] 附件需求冲突，任务失败：{conflict}"));
                let mut outcome =
                    TaskOutcome::failed(format!("准备附件失败：{conflict}"), conflict);
                outcome.blockers = prepared.waiting_blockers.clone();
                outcome.material_versions = material_versions;
                return outcome;
            }

            if !prepared.waiting_blockers.is_empty() {
                let missing_text = prepared
                    .waiting_blockers
                    .iter()
                    .map(|b| b.message.clone())
                    .collect::<Vec<_>>()
                    .join("；");
                let mut summary = format!(
                    "缺少 {} 项附件，任务等待补充材料：{}",
                    prepared.waiting_blockers.len(),
                    missing_text
                );
                if !prepared.copy_errors.is_empty() {
                    summary.push_str(&format!(
                        "；另有可用附件复制失败：{}",
                        prepared.copy_errors.join("；")
                    ));
                }
                log.line(&format!("[prepare] 等待材料：{summary}"));
                let mut outcome = TaskOutcome::waiting(summary, prepared.waiting_blockers.clone());
                outcome.unknown = prepared
                    .copy_errors
                    .iter()
                    .map(|e| format!("可用附件复制失败：{e}"))
                    .collect();
                outcome.material_versions = material_versions;
                return outcome;
            }

            if !prepared.copy_errors.is_empty() {
                let detail = prepared.copy_errors.join("；");
                let err = format!("准备附件失败：{detail}");
                log.line(&format!("[prepare] 失败：{err}"));
                let mut outcome = TaskOutcome::failed(format!("准备附件失败：{detail}"), err);
                outcome.unknown = prepared
                    .copy_errors
                    .iter()
                    .map(|e| format!("附件复制失败：{e}"))
                    .collect();
                outcome.material_versions = material_versions;
                return outcome;
            }
        }

        if cancel.is_cancelled() {
            log.line("[executor] 准备阶段后收到取消请求，未执行任务内容。");
            let mut outcome = TaskOutcome::cancelled("任务已取消，未执行任务内容。", "任务已取消");
            outcome.material_versions = material_versions;
            return outcome;
        }

        let exploration_router = self
            .exploration_router
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let live_config = self
            .live_config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut outcome = {
            let mut tc = tasks::TaskExec {
                store: self.store.as_ref(),
                config: live_config.as_ref(),
                search: self.search.as_ref(),
                dialogue: self.dialogue.as_ref(),
                fingerprint: self.fingerprint.as_ref(),
                tools: self.tools.as_ref(),
                exploration_router: exploration_router.as_deref(),
                ctx,
                paths,
                used_materials: &used_materials,
                cancel,
                log: &mut *log,
            };
            tasks::execute_task(&mut tc).await
        };
        outcome.material_versions = material_versions;
        outcome
    }

    /// Write a snapshot for non-cancelled outcomes. On snapshot failure the
    /// report is converted to `failed` with an explicit prefix while keeping
    /// known/unknown/blockers; no snapshot is returned.
    async fn maybe_write_snapshot(
        &self,
        ctx: &AttemptExecutionContext,
        paths: &AttemptPaths,
        outcome: &mut TaskOutcome,
        cancel: &CancellationToken,
        log: &mut AttemptLog,
    ) -> Option<SnapshotRecordInput> {
        if outcome.status == ReportStatus::Cancelled || cancel.is_cancelled() {
            if outcome.status != ReportStatus::Cancelled {
                force_cancelled(outcome, log, "快照前收到取消请求");
            }
            log.line("[snapshot] 运行已取消，不生成快照。");
            return None;
        }
        if !outcome.allow_snapshot {
            log.line("[snapshot] 工作区不可用，未生成快照。");
            return None;
        }

        let data_dir = paths.data_dir.clone();
        let problem_id = ctx.problem.id.clone();
        let task_id = ctx.task.id.clone();
        let attempt_id = ctx.attempt.id.clone();
        let attempt_no = ctx.attempt.attempt_no;
        let material_versions = outcome.material_versions.clone();
        let workspace_rel = ctx.attempt.workspace_path.clone();
        let faults = self.config.faults.clone();
        let started = Instant::now();
        let join_result = tokio::task::spawn_blocking(move || {
            snapshots::write_attempt_snapshot(
                &data_dir,
                &problem_id,
                &task_id,
                &attempt_id,
                attempt_no,
                &material_versions,
                &workspace_rel,
                &faults,
            )
        })
        .await;
        let result: Result<(SnapshotRecordInput, SnapshotManifest), SnapshotError> =
            match join_result {
                Ok(result) => result,
                Err(join_err) => Err(SnapshotError::new(
                    "snapshot_io",
                    format!("快照写入任务异常：{join_err}"),
                )),
            };

        match result {
            Ok((input, manifest)) => {
                if cancel.is_cancelled() {
                    // The run was cancelled while the snapshot was being
                    // written; do not publish its index and remove the
                    // unindexed directory so it cannot be mistaken for a
                    // recoverable snapshot.
                    let snapshot_dir = paths
                        .data_dir
                        .join("problems")
                        .join(&ctx.problem.id)
                        .join("snapshots")
                        .join(&input.id);
                    let cleanup =
                        tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&snapshot_dir))
                            .await;
                    if let Ok(Err(err)) = cleanup {
                        tracing::warn!(error = %err, "could not remove snapshot directory after cancellation");
                    }
                    log.line("[snapshot] 快照写入期间收到取消请求，不发布索引并清理未索引目录。");
                    force_cancelled(outcome, log, "快照写入期间收到取消请求");
                    return None;
                }
                log.line(&format!(
                    "[snapshot] 已写入快照 {}：{} 个文件，{} 字节，清单 {}，耗时 {} ms",
                    input.id,
                    manifest.files.len(),
                    input.total_bytes,
                    input.manifest_path,
                    started.elapsed().as_millis()
                ));
                Some(input)
            }
            Err(err) => {
                if cancel.is_cancelled() {
                    log.line(&format!(
                        "[snapshot] 快照写入未完成（{}），同时运行已取消；按已取消处理。",
                        err
                    ));
                    force_cancelled(outcome, log, "快照写入期间收到取消请求");
                    return None;
                }
                if err.code == "snapshot_too_large" {
                    // Large workspaces (e.g. VM disk images) exceed the snapshot
                    // budget. Keep the task result instead of turning it into a
                    // false failure; only recovery via snapshot is unavailable.
                    log.line("[snapshot] 工作区超过快照大小上限，跳过快照（原任务结果保留）");
                    outcome.unknown.push(
                        "快照未生成：工作区超过快照大小上限，无法从该次运行恢复；结果仍已保留"
                            .to_string(),
                    );
                    tracing::info!(
                        problem_id = %ctx.problem.id,
                        task_id = %ctx.task.id,
                        attempt_id = %ctx.attempt.id,
                        code = %err.code,
                        "workspace exceeds snapshot size limit; skipping snapshot and keeping result"
                    );
                    return None;
                }
                let previous_status = outcome.status;
                let previous_summary = outcome.summary.clone();
                let previous_error = outcome.error.take();
                let blockers_missing: Vec<String> =
                    outcome.blockers.iter().map(|b| b.message.clone()).collect();
                let mut error_text = format!("快照写入失败: {err}");
                if let Some(prev) = previous_error.filter(|p| !p.trim().is_empty()) {
                    error_text.push_str(&format!("；原失败原因：{prev}"));
                }
                if !blockers_missing.is_empty() {
                    error_text.push_str(&format!("；原等待原因：{}", blockers_missing.join("；")));
                }
                outcome.status = ReportStatus::Failed;
                outcome.error = Some(error_text);
                outcome.summary = format!(
                    "快照写入失败，本次工作区未能保存（{}）。原结果：{}",
                    err.message, previous_summary
                );
                log.line(&format!("[snapshot] 写入失败：{err}"));
                log.line(&format!(
                    "[snapshot] 报告状态改为 failed，错误已前置“快照写入失败”；原任务状态 {}",
                    previous_status.as_str()
                ));
                tracing::warn!(
                    problem_id = %ctx.problem.id,
                    task_id = %ctx.task.id,
                    attempt_id = %ctx.attempt.id,
                    code = %err.code,
                    "snapshot write failed; report marked failed"
                );
                None
            }
        }
    }

    /// Publish the single report (and optional snapshot index) through
    /// `Store::finalize_attempt`.
    async fn finalize_attempt(
        &self,
        ctx: &AttemptExecutionContext,
        outcome: TaskOutcome,
        snapshot: Option<SnapshotRecordInput>,
        log: &mut AttemptLog,
    ) -> AppResult<FinalizeResult> {
        let status = outcome.status;
        let external_calls = outcome.external_calls;
        let usage = outcome.usage.clone();
        log.line(&format!("[finalize] 状态：{}", status.as_str()));
        log.line(&format!(
            "[finalize] 摘要：{}",
            header_text(&outcome.summary, 500)
        ));
        if let Some(error) = &outcome.error {
            log.line(&format!("[finalize] 错误：{}", header_text(error, 500)));
        }
        log.line(&format!(
            "[finalize] known {} 条，unknown {} 条，blockers {} 条，external_calls {}",
            outcome.known.len(),
            outcome.unknown.len(),
            outcome.blockers.len(),
            external_calls
        ));
        match &snapshot {
            Some(input) => log.line(&format!("[finalize] 快照：{}", input.id)),
            None => log.line("[finalize] 快照：无"),
        }

        let fin = AttemptFinalization {
            problem_id: ctx.problem.id.clone(),
            task_id: ctx.task.id.clone(),
            attempt_id: ctx.attempt.id.clone(),
            status: outcome.status,
            summary: outcome.summary,
            known: outcome.known,
            unknown: outcome.unknown,
            blockers: outcome.blockers,
            candidates: Vec::new(),
            error: outcome.error,
            snapshot,
            report_id: None,
            usage,
            external_calls,
        };
        match self.store.finalize_attempt(fin).await {
            Ok(result) => {
                log.line(&format!(
                    "[finalize] 已提交：report_id={}，task_status={}，snapshot_id={}，late={}，replayed={}",
                    result.report_id,
                    result.task_status.as_str(),
                    result.snapshot_id.as_deref().unwrap_or("无"),
                    result.late,
                    result.replayed
                ));
                tracing::info!(
                    problem_id = %ctx.problem.id,
                    task_id = %ctx.task.id,
                    attempt_id = %ctx.attempt.id,
                    status = %status.as_str(),
                    "attempt finalized"
                );
                Ok(result)
            }
            Err(err) => {
                log.line(&format!(
                    "[finalize] 提交失败：{}（{}）",
                    err.message, err.code
                ));
                tracing::error!(
                    problem_id = %ctx.problem.id,
                    task_id = %ctx.task.id,
                    attempt_id = %ctx.attempt.id,
                    error = %err.message,
                    "finalize_attempt failed"
                );
                Err(err)
            }
        }
    }
}

/// Convert an outcome into `cancelled` while preserving results collected so
/// far. Used when cancellation arrives after a task already produced output.
fn force_cancelled(outcome: &mut TaskOutcome, log: &mut AttemptLog, reason: &str) {
    let known = std::mem::take(&mut outcome.known);
    let unknown = std::mem::take(&mut outcome.unknown);
    let external_calls = outcome.external_calls;
    let previous_status = outcome.status;
    *outcome = TaskOutcome::cancelled("任务已取消，运行未完成。", "任务已取消");
    outcome.known = known;
    outcome.unknown = unknown;
    outcome.external_calls = external_calls;
    outcome.blockers = Vec::new();
    log.line(&format!(
        "[executor] {reason}：原状态 {}，已改为 cancelled。",
        previous_status.as_str()
    ));
}

/// Collapse arbitrary text into one bounded log line.
fn header_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut last_space = false;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    crate::util::truncate_chars(out.trim(), max_chars)
}

#[cfg(test)]
mod tests;
