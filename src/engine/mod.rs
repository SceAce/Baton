//! Baton engine: local state machine, coordinator, SSE event production and
//! workflow/executor orchestration.

mod actions;
mod rounds;

pub use actions::{CreateProblemParams, UploadFile};

use crate::config::{AppConfig, Faults};
use crate::config_api::ConfigRuntime;
use crate::dialogue::DialogueService;
use crate::embedding_service;
use crate::error::{AppError, AppResult};
use crate::executor::Executor;
use crate::fingerprint::FingerprintService;
use crate::observer::ObserverService;
use crate::probe;
use crate::search::SearchService;
use crate::snapshots;
use crate::store::{AttemptFinalization, ClaimedAttempt, ProblemRecord, Store};
use crate::tools::ToolManager;
use crate::types::*;
use crate::util::{canonical_json, elapsed_seconds_since, new_id, now_rfc3339, sha256_hex};
use crate::workflow::{planner_from_app_config_with_tools, Planner, ReloadablePlanner};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
/// Advisory exclusive lock on the data directory so two Baton processes never
/// coordinate the same SQLite state concurrently. The lock is released when
/// the server shuts down or this value is dropped.
pub enum DataDirLock {
    #[cfg(unix)]
    File(std::fs::File),
    Noop,
}

fn acquire_data_dir_lock(data_dir: &std::path::Path) -> AppResult<DataDirLock> {
    #[cfg(unix)]
    {
        use std::io::{Seek, SeekFrom, Write};
        use std::os::unix::io::AsRawFd;
        let path = data_dir.join(".baton.lock");
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)?;
        // SAFETY: `file` owns a valid file descriptor for the duration of the
        // call. flock is advisory and released automatically on close/exit.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            return Err(AppError::conflict(
                "data_dir_in_use",
                format!(
                    "数据目录 {} 正被另一个 Baton 进程使用；请先关闭该进程，或换一个 --data-dir 启动。",
                    data_dir.display()
                ),
            ));
        }
        // Best-effort diagnostic PID; failing to write it never affects the lock.
        let _ = file.set_len(0);
        let _ = file.seek(SeekFrom::Start(0));
        let _ = writeln!(file, "{}", std::process::id());
        Ok(DataDirLock::File(file))
    }
    #[cfg(not(unix))]
    {
        let _ = data_dir;
        Ok(DataDirLock::Noop)
    }
}

pub struct Runtime {
    pub shutdown: CancellationToken,
    active_rounds: StdMutex<HashMap<String, String>>,
    initializing: StdMutex<HashSet<String>>,
    attempt_cancels: StdMutex<HashMap<String, CancellationToken>>,
    /// Per-problem timestamp of the first coordinator tick that held a round
    /// to batch sibling reports. Cleared on round start, pause/stop, budget
    /// wait or once the wait elapses.
    batch_waiters: StdMutex<HashMap<String, std::time::Instant>>,
    /// Problems whose next coordinator tick must skip report batching once
    /// because a control action (pause/resume/stop/retry/...) changed state.
    batch_bypass: StdMutex<HashSet<String>>,
    workers: StdMutex<Vec<JoinHandle<()>>>,
    coordinator: StdMutex<Option<JoinHandle<()>>>,
    observer: StdMutex<Option<JoinHandle<()>>>,
    pub faults: Arc<Faults>,
    data_dir_lock: StdMutex<Option<DataDirLock>>,
}

impl Runtime {
    fn new(faults: Arc<Faults>) -> Self {
        Self {
            shutdown: CancellationToken::new(),
            active_rounds: StdMutex::new(HashMap::new()),
            initializing: StdMutex::new(HashSet::new()),
            attempt_cancels: StdMutex::new(HashMap::new()),
            batch_waiters: StdMutex::new(HashMap::new()),
            batch_bypass: StdMutex::new(HashSet::new()),
            workers: StdMutex::new(Vec::new()),
            coordinator: StdMutex::new(None),
            observer: StdMutex::new(None),
            faults,
            data_dir_lock: StdMutex::new(None),
        }
    }

    fn begin_round(&self, problem_id: &str, run_id: &str) -> bool {
        let mut guard = self.active_rounds.lock().unwrap_or_else(|e| e.into_inner());
        if guard.contains_key(problem_id) {
            return false;
        }
        guard.insert(problem_id.to_string(), run_id.to_string());
        true
    }

    fn end_round(&self, problem_id: &str, run_id: &str) {
        let mut guard = self.active_rounds.lock().unwrap_or_else(|e| e.into_inner());
        if guard.get(problem_id).map(|v| v == run_id).unwrap_or(false) {
            guard.remove(problem_id);
        }
    }

    fn active_round(&self, problem_id: &str) -> Option<String> {
        self.active_rounds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(problem_id)
            .cloned()
    }

    fn detach_round(&self, problem_id: &str) -> Option<String> {
        self.active_rounds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(problem_id)
    }

    fn is_initializing(&self, problem_id: &str) -> bool {
        self.initializing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(problem_id)
    }

    fn register_attempt(&self, attempt_id: &str, token: CancellationToken) {
        self.attempt_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(attempt_id.to_string(), token);
    }

    fn unregister_attempt(&self, attempt_id: &str) {
        self.attempt_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(attempt_id);
    }

    fn cancel_attempts(&self, attempt_ids: &[String]) {
        let guard = self
            .attempt_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for id in attempt_ids {
            if let Some(token) = guard.get(id) {
                token.cancel();
            }
        }
    }

    fn batch_wait_started(&self, problem_id: &str) -> Option<std::time::Instant> {
        self.batch_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(problem_id)
            .copied()
    }

    fn mark_batch_wait(&self, problem_id: &str) {
        let mut guard = self.batch_waiters.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .entry(problem_id.to_string())
            .or_insert_with(std::time::Instant::now);
    }

    fn clear_batch_wait(&self, problem_id: &str) {
        self.batch_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(problem_id);
    }

    fn request_batch_bypass(&self, problem_id: &str) {
        self.batch_bypass
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(problem_id.to_string());
    }

    fn take_batch_bypass(&self, problem_id: &str) -> bool {
        self.batch_bypass
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(problem_id)
    }

    fn retain_batch_waiters(&self, keep: &HashSet<String>) {
        self.batch_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|problem_id, _| keep.contains(problem_id));
        self.batch_bypass
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|problem_id| keep.contains(problem_id));
    }

    fn add_worker(&self, handle: JoinHandle<()>) {
        let mut guard = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|h| !h.is_finished());
        guard.push(handle);
    }
}

/// Small RAII guard that removes a problem from the initializing set even on
/// early errors.
pub(crate) struct InitializingGuard {
    runtime: Arc<Runtime>,
    problem_id: String,
}

impl InitializingGuard {
    pub(crate) fn new(runtime: Arc<Runtime>, problem_id: &str) -> Self {
        runtime
            .initializing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(problem_id.to_string());
        Self {
            runtime,
            problem_id: problem_id.to_string(),
        }
    }
}

impl Drop for InitializingGuard {
    fn drop(&mut self) {
        self.runtime
            .initializing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.problem_id);
    }
}

pub struct AppState {
    pub config: Arc<AppConfig>,
    pub config_runtime: Arc<ConfigRuntime>,
    pub reloadable_planner: Option<Arc<ReloadablePlanner>>,
    pub store: Arc<Store>,
    pub capabilities: CapabilitiesView,
    pub planner: Arc<dyn Planner>,
    pub fingerprint: Arc<FingerprintService>,
    pub tools: Arc<ToolManager>,
    pub executor: Arc<Executor>,
    pub observer: Arc<ObserverService>,
    pub runtime: Arc<Runtime>,
    /// Child process for the auto-started local embedding service, if any.
    pub managed_embedding: tokio::sync::Mutex<Option<tokio::process::Child>>,
}

impl AppState {
    pub async fn start(
        config: AppConfig,
        planner: Option<Arc<dyn Planner>>,
    ) -> AppResult<Arc<Self>> {
        std::fs::create_dir_all(&config.data_dir)?;
        let data_dir_lock = acquire_data_dir_lock(&config.data_dir)?;
        let config_runtime = Arc::new(ConfigRuntime::new(&config));
        let config = Arc::new(config);
        let store = Store::open(&config.data_dir, config.event_retention)?;
        let runtime_router = Arc::new(config.effective_router());
        let tools = Arc::new(ToolManager::from_config(&config));
        let (planner, reloadable_planner) = match planner {
            Some(planner) => (planner, None),
            None => {
                let inner = planner_from_app_config_with_tools(
                    &config,
                    Some(runtime_router.clone()),
                    (*tools).clone(),
                );
                let reloadable = Arc::new(ReloadablePlanner::new(inner));
                let planner_field: Arc<dyn Planner> = reloadable.clone();
                (planner_field, Some(reloadable))
            }
        };
        let fingerprint = Arc::new(FingerprintService::with_router(
            &config.fingerprint,
            runtime_router.clone(),
        ));
        let search = Arc::new(SearchService::new(&config.search));
        let dialogue = if config.dialogue_roles_configured() {
            Arc::new(DialogueService::with_router(
                &config.dialogue,
                runtime_router.clone(),
                config.legacy_endpoint_style,
            ))
        } else {
            Arc::new(DialogueService::new(&config.dialogue))
        };
        let executor = Arc::new(
            Executor::new(
                store.clone(),
                config.clone(),
                search,
                dialogue,
                fingerprint.clone(),
            )
            .with_router(runtime_router.clone())
            .with_tools(tools.clone()),
        );
        let observer = Arc::new(ObserverService::new(store.clone()));
        let capabilities = build_capabilities(&config);
        let mut runtime_value = Runtime::new(config.faults.clone());
        runtime_value.data_dir_lock = StdMutex::new(Some(data_dir_lock));
        let runtime = Arc::new(runtime_value);
        let state = Arc::new(Self {
            config,
            config_runtime,
            reloadable_planner,
            store,
            capabilities,
            planner,
            fingerprint,
            tools,
            executor,
            observer,
            runtime,
            managed_embedding: tokio::sync::Mutex::new(None),
        });
        // Attempt a short discovery pass for enabled MCP servers at startup.
        // Failures are recorded in the MCP status cache and never block boot.
        state
            .tools
            .refresh_all_mcp(Some(Duration::from_secs(5)))
            .await;
        recover_startup(&state).await?;
        state.start_workers();
        Ok(state)
    }

    fn start_workers(self: &Arc<Self>) {
        let obs_state = self.clone();
        let obs_handle = tokio::spawn(async move {
            observer_loop(obs_state).await;
        });
        *self
            .runtime
            .observer
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(obs_handle);

        let coord_state = self.clone();
        let coord_handle = tokio::spawn(async move {
            coordinator_loop(coord_state).await;
        });
        *self
            .runtime
            .coordinator
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(coord_handle);

        // Backfill historical report fingerprints in the background so an
        // existing active problem (for example a waiting_user problem from a
        // previous version) shows report fingerprints after restart without
        // blocking startup or delaying newly arriving reports.
        let backfill_state = self.clone();
        let backfill_handle = tokio::spawn(async move {
            let created = rounds::backfill_historical_report_fingerprints(&backfill_state).await;
            if created > 0 {
                tracing::info!(
                    created,
                    "startup historical report fingerprint backfill finished"
                );
            }
        });
        self.runtime.add_worker(backfill_handle);
    }

    /// Abort background workers. On next startup any in-flight attempt/run is
    /// recovered as interrupted; persisted commits stay valid.
    pub async fn shutdown(&self) {
        self.runtime.shutdown.cancel();
        // Stop the coordinator and observer first and wait until they have
        // actually exited. A coordinator mid-tick could otherwise spawn a new
        // round/attempt worker after we drained `workers`.
        let coord = self
            .runtime
            .coordinator
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let obs = self
            .runtime
            .observer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(h) = coord {
            h.abort();
            let _ = h.await;
        }
        if let Some(h) = obs {
            h.abort();
            let _ = h.await;
        }
        // Drain abort workers in a loop: a round worker could have been added
        // just before the coordinator exited.
        loop {
            let workers: Vec<JoinHandle<()>> = {
                let mut guard = self
                    .runtime
                    .workers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                guard.drain(..).collect()
            };
            if workers.is_empty() {
                break;
            }
            for h in workers {
                h.abort();
                let _ = h.await;
            }
            tokio::task::yield_now().await;
        }
        tokio::task::yield_now().await;
        // Give aborted tasks a chance to drop their guards.
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
        // Stop a locally auto-started embedding service before releasing the
        // data directory lock.
        let managed = self.managed_embedding.lock().await.take();
        if let Some(child) = managed {
            embedding_service::stop_child(child).await;
        }
        // Release the data-directory lock so a restarted process can attach.
        let _ = self
            .runtime
            .data_dir_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    pub async fn load_state(&self, problem_id: &str) -> AppResult<ProblemState> {
        self.store
            .load_state(problem_id, self.current_capabilities())
            .await
    }

    /// Capabilities computed from the live effective configuration so that
    /// hot-applied config/model-profile updates are reflected immediately.
    pub fn current_capabilities(&self) -> CapabilitiesView {
        build_capabilities(&self.config_runtime.effective_snapshot())
    }

    /// Ensure the local fingerprint embedding service is running when
    /// configured for automatic startup. Called at process startup and after
    /// configuration hot reloads; a managed child is reused and stopped on
    /// shutdown. Already-reachable external/local services are left untouched.
    pub async fn ensure_embedding_service(&self) {
        let cfg = self.config_runtime.effective_snapshot();
        if !embedding_service::should_auto_start(&cfg) {
            let existing = self.managed_embedding.lock().await.take();
            if let Some(child) = existing {
                embedding_service::stop_child(child).await;
                tracing::info!("stopped auto-started embedding service after config change");
            }
            return;
        }
        {
            let mut guard = self.managed_embedding.lock().await;
            if let Some(child) = guard.as_mut() {
                match child.try_wait() {
                    Ok(None) => return,
                    _ => {
                        *guard = None;
                    }
                }
            }
        }
        match embedding_service::start_if_needed(&cfg, &cfg.data_dir).await {
            Ok(Some(child)) => {
                tracing::info!(
                    data_dir = %cfg.data_dir.display(),
                    "local embedding service auto-start ready"
                );
                *self.managed_embedding.lock().await = Some(child);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "local embedding service auto-start failed; fingerprint local_model may report connection errors"
                );
            }
        }
    }

    /// Backfill missing `kind="report"` fingerprints for historical completed    /// Backfill missing `kind="report"` fingerprints for historical completed
    /// reports of active problems. Startup runs this asynchronously; it is
    /// idempotent (deduplicated by attempt id) and safe to await again.
    pub async fn backfill_report_fingerprints(self: &Arc<Self>) -> usize {
        rounds::backfill_historical_report_fingerprints(self).await
    }

    pub async fn list_problems(&self) -> AppResult<ProblemListResponse> {
        let problems = self.store.list_problem_summaries().await?;
        Ok(ProblemListResponse { problems })
    }

    pub fn data_dir(&self) -> &std::path::Path {
        self.store.data_dir()
    }
}

// ---------------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------------

pub fn build_capabilities(config: &AppConfig) -> CapabilitiesView {
    let wf = &config.workflow;
    let fp = &config.fingerprint;
    let sc = &config.search;
    let dg = &config.dialogue;
    CapabilitiesView {
        version: API_VERSION.to_string(),
        workflow: CapabilityModuleView {
            mode: wf.mode_label().to_string(),
            configured: wf.is_configured(),
            detail: match wf.mode {
                PlannerMode::Real => wf.model.clone(),
                PlannerMode::Mock => Some("离线确定性模拟（仅显式启用）".into()),
                PlannerMode::Unconfigured => Some("未配置主决策模型".into()),
            },
        },
        fingerprint: CapabilityModuleView {
            mode: fp.mode_label().to_string(),
            configured: fp.is_configured(),
            detail: match fp.mode {
                crate::config::FingerprintMode::Local => {
                    Some(format!("本地知识库：{}", fp.kb_path.display()))
                }
                crate::config::FingerprintMode::Embedding => fp.model.clone(),
                crate::config::FingerprintMode::LocalModel => {
                    fp.model.clone().map(|model| format!("本地模型：{model}"))
                }
                crate::config::FingerprintMode::Unconfigured => Some("指纹匹配未配置".into()),
            },
        },
        search: CapabilityModuleView {
            mode: sc.mode_label(),
            configured: sc.is_configured(),
            detail: sc.provider.map(|p| p.as_str().to_string()),
        },
        dialogue: CapabilityModuleView {
            mode: dg.mode_label().to_string(),
            configured: dg.is_configured(),
            detail: dg.reasoning_model.clone(),
        },
        max_workers: config.max_workers,
        max_upload_bytes: config.max_upload_bytes,
        max_files_per_upload: config.max_files_per_upload,
        event_retention: config.event_retention,
        supported_extensions: probe::supported_extensions(),
    }
}

// ---------------------------------------------------------------------------
// Startup recovery
// ---------------------------------------------------------------------------

async fn recover_startup(state: &Arc<AppState>) -> AppResult<()> {
    // 1. Any attempt/run still marked running belongs to a previous process.
    let interrupted = state.store.boot_recover_attempts().await?;
    if !interrupted.is_empty() {
        tracing::info!(count = interrupted.len(), "recovered interrupted attempts");
    }

    // 2. Validate snapshot indexes and clean temp/orphan dirs.
    let rows = state.store.list_snapshot_rows().await?;
    let views: Vec<SnapshotView> = rows.iter().map(|(v, _)| v.clone()).collect();
    match snapshots::reconcile_startup(&state.config.data_dir, &views) {
        Ok(report) => {
            for id in &report.invalid_ids {
                let _ = state.store.set_snapshot_status(id, "invalid").await;
            }
            if !report.invalid_ids.is_empty()
                || report.removed_temp_dirs > 0
                || report.removed_orphan_dirs > 0
            {
                tracing::info!(
                    invalid = report.invalid_ids.len(),
                    removed_temp = report.removed_temp_dirs,
                    removed_orphan = report.removed_orphan_dirs,
                    "snapshot startup reconciliation complete"
                );
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "snapshot startup reconciliation failed");
        }
    }

    // 3. Cancel queued attempts on problems that are no longer active, and
    // re-evaluate waiting tasks whose materials are already present (for
    // example if a crash happened between storing a material and requeueing).
    let problems = state.store.list_problem_records().await?;
    for p in problems {
        if matches!(
            p.status,
            ProblemStatus::Stopping
                | ProblemStatus::Stopped
                | ProblemStatus::Completed
                | ProblemStatus::Ended
        ) {
            let _ = state
                .store
                .revert_attempt_to_queued_for_restart(&p.id)
                .await;
        } else if p.status == ProblemStatus::Running {
            let _ = state.apply_material_effects(&p.id, 0).await;
        }
    }
    Ok(())
}

async fn observer_loop(state: Arc<AppState>) {
    let mut rx = state.store.subscribe();
    if let Err(err) = state.observer.process_pending().await {
        tracing::warn!(error = %err, "observer initial scan failed");
    }
    let mut interval = tokio::time::interval(Duration::from_secs(2));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = state.runtime.shutdown.cancelled() => break,
            res = rx.recv() => {
                if matches!(res, Err(RecvError::Closed)) { break; }
            }
            _ = interval.tick() => {}
        }
        if let Err(err) = state.observer.process_pending().await {
            tracing::warn!(error = %err, "observer scan failed");
        }
    }
}

async fn coordinator_loop(state: Arc<AppState>) {
    let mut rx = state.store.subscribe();
    if let Err(err) = coordinator_tick(&state).await {
        tracing::error!(error = %err, "coordinator initial tick failed");
    }
    let mut interval = tokio::time::interval(Duration::from_millis(500));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = state.runtime.shutdown.cancelled() => break,
            res = rx.recv() => {
                if matches!(res, Err(RecvError::Closed)) { break; }
            }
            _ = interval.tick() => {}
        }
        if let Err(err) = coordinator_tick(&state).await {
            tracing::error!(error = %err, "coordinator tick failed");
        }
    }
}

// ---------------------------------------------------------------------------
// Budget helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct LimitInfo {
    pub cost_reached: bool,
    pub time_reached: bool,
    pub elapsed_wall_seconds: u64,
    pub cost_spent_usd: f64,
    pub max_cost_usd: Option<f64>,
    pub max_wall_seconds: Option<u64>,
}

pub fn limit_info(record: &ProblemRecord) -> LimitInfo {
    let elapsed = elapsed_seconds_since(&record.budget.window_started_at);
    let cost_reached = record
        .budget
        .max_cost_usd
        .map(|max| record.usage.cost_spent_usd >= max)
        .unwrap_or(false);
    let time_reached = record
        .budget
        .max_wall_seconds
        .map(|max| elapsed >= max)
        .unwrap_or(false);
    LimitInfo {
        cost_reached,
        time_reached,
        elapsed_wall_seconds: elapsed,
        cost_spent_usd: record.usage.cost_spent_usd,
        max_cost_usd: record.budget.max_cost_usd,
        max_wall_seconds: record.budget.max_wall_seconds,
    }
}

pub fn limit_reason(record: &ProblemRecord) -> Option<WaitingReason> {
    let info = limit_info(record);
    if !info.cost_reached && !info.time_reached {
        return None;
    }
    let mut parts = Vec::new();
    if info.cost_reached {
        parts.push(format!(
            "费用已达上限（${:.4} / ${:.4}）",
            info.cost_spent_usd,
            info.max_cost_usd.unwrap_or(0.0)
        ));
    }
    if info.time_reached {
        parts.push(format!(
            "时间已达上限（{} 秒 / {} 秒）",
            info.elapsed_wall_seconds,
            info.max_wall_seconds.unwrap_or(0)
        ));
    }
    let code = if info.cost_reached {
        WaitingCode::BudgetLimit
    } else {
        WaitingCode::TimeLimit
    };
    Some(WaitingReason::with_details(
        code,
        format!(
            "{}，已停止发起新请求和启动排队任务；已产生的记录保留。请调整额度后继续、重试或结束本题。",
            parts.join("；")
        ),
        serde_json::json!({
            "cost_limit_reached": info.cost_reached,
            "time_limit_reached": info.time_reached,
            "cost_spent_usd": info.cost_spent_usd,
            "max_cost_usd": info.max_cost_usd,
            "elapsed_wall_seconds": info.elapsed_wall_seconds,
            "max_wall_seconds": info.max_wall_seconds,
        }),
    ))
}

pub(crate) fn budget_limit_error_parts(
    budget: &crate::store::BudgetState,
    cost_spent_usd: f64,
    waiting: Option<&WaitingReason>,
) -> AppError {
    let elapsed = elapsed_seconds_since(&budget.window_started_at);
    let cost_reached = budget
        .max_cost_usd
        .map(|max| cost_spent_usd >= max)
        .unwrap_or(false);
    let time_reached = budget
        .max_wall_seconds
        .map(|max| elapsed >= max)
        .unwrap_or(false);
    AppError::conflict(
        "budget_limit_reached",
        "已触及时间或费用上限，请调整额度后再继续或重试",
    )
    .with_details(serde_json::json!({
        "budget": {
            "cost_limit_reached": cost_reached,
            "time_limit_reached": time_reached,
            "cost_spent_usd": cost_spent_usd,
            "max_cost_usd": budget.max_cost_usd,
            "elapsed_wall_seconds": elapsed,
            "max_wall_seconds": budget.max_wall_seconds,
        },
        "waiting_reason": waiting,
    }))
}

/// Validate and apply a budget adjustment. Returns the new budget state, or
/// `budget_limit_reached` if limits are still exceeded afterwards.
pub(crate) fn apply_budget_adjustment_parts(
    budget: &crate::store::BudgetState,
    cost_spent_usd: f64,
    waiting: Option<&WaitingReason>,
    adjustment: Option<&BudgetAdjustment>,
    now: &str,
) -> AppResult<Option<crate::store::BudgetState>> {
    let current_reached = budget
        .max_cost_usd
        .map(|max| cost_spent_usd >= max)
        .unwrap_or(false)
        || budget
            .max_wall_seconds
            .map(|max| elapsed_seconds_since(&budget.window_started_at) >= max)
            .unwrap_or(false);
    let Some(adj) = adjustment else {
        if current_reached {
            return Err(budget_limit_error_parts(budget, cost_spent_usd, waiting));
        }
        return Ok(None);
    };
    let mut proposed = budget.clone();
    let mut changed = false;
    if let Some(max_cost) = adj.max_cost_usd {
        if !max_cost.is_finite() || max_cost < 0.0 {
            return Err(AppError::bad_request(
                "invalid_budget",
                "max_cost_usd 必须是非负有限数字",
            ));
        }
        proposed.max_cost_usd = Some(max_cost);
        changed = true;
    }
    if let Some(max_wall) = adj.max_wall_seconds {
        proposed.max_wall_seconds = Some(max_wall);
        proposed.window_started_at = now.to_string();
        changed = true;
    }
    let cost_reached = proposed
        .max_cost_usd
        .map(|max| cost_spent_usd >= max)
        .unwrap_or(false);
    let elapsed = elapsed_seconds_since(&proposed.window_started_at);
    let time_reached = proposed
        .max_wall_seconds
        .map(|max| elapsed >= max)
        .unwrap_or(false);
    if cost_reached || time_reached {
        let err = budget_limit_error_parts(&proposed, cost_spent_usd, waiting);
        return Err(err.with_details(serde_json::json!({
            "budget": {
                "cost_limit_reached": cost_reached,
                "time_limit_reached": time_reached,
                "cost_spent_usd": cost_spent_usd,
                "max_cost_usd": proposed.max_cost_usd,
                "elapsed_wall_seconds": elapsed,
                "max_wall_seconds": proposed.max_wall_seconds,
            },
            "hint": "请把上限调整到高于已消耗值/已用时间，或结束本题。"
        })));
    }
    Ok(if changed { Some(proposed) } else { None })
}

// ---------------------------------------------------------------------------
// Coordinator
// ---------------------------------------------------------------------------

async fn coordinator_tick(state: &Arc<AppState>) -> AppResult<()> {
    if state.runtime.shutdown.is_cancelled() {
        return Ok(());
    }
    let problems = state.store.list_active_problem_records().await?;
    let active_ids: HashSet<String> = problems.iter().map(|p| p.id.clone()).collect();
    state.runtime.retain_batch_waiters(&active_ids);
    let mut running: Vec<ProblemRecord> = Vec::new();
    let mut excluded: Vec<String> = Vec::new();

    for p in problems {
        match p.status {
            ProblemStatus::Stopping => {
                state.runtime.clear_batch_wait(&p.id);
                let running_ids = state.store.list_running_attempt_ids(&p.id).await?;
                if running_ids.is_empty() {
                    transition_stopping_to_stopped(state, &p.id).await?;
                }
            }
            ProblemStatus::Running => {
                if state.runtime.is_initializing(&p.id) {
                    state.runtime.clear_batch_wait(&p.id);
                    excluded.push(p.id.clone());
                    continue;
                }
                let active = state.runtime.active_round(&p.id);
                if let Some(reason) = limit_reason(&p) {
                    state.runtime.clear_batch_wait(&p.id);
                    if active.is_none() {
                        transition_to_waiting(state, &p.id, reason).await?;
                    } else {
                        excluded.push(p.id.clone());
                    }
                    continue;
                }
                running.push(p);
            }
            _ => {
                state.runtime.clear_batch_wait(&p.id);
                let _ = state.runtime.take_batch_bypass(&p.id);
            }
        }
    }

    // Claim queued attempts globally while respecting max_workers and skipping
    // problems that are initializing or currently limited.
    loop {
        if state.runtime.shutdown.is_cancelled() {
            break;
        }
        let claimed = state
            .store
            .claim_next_attempt_excluding(state.config.max_workers, &excluded)
            .await?;
        match claimed {
            Some(attempt) => spawn_attempt(state, attempt),
            None => break,
        }
    }

    for p in running {
        if state.runtime.is_initializing(&p.id) {
            continue;
        }
        if state.runtime.active_round(&p.id).is_some() {
            state.runtime.clear_batch_wait(&p.id);
            continue;
        }
        // Re-read the record: a round that committed while this tick was
        // running may have just reached the cost/time limit. Never start
        // another decision or queue claim after the limit.
        let Some(fresh) = state.store.get_problem_record(&p.id).await? else {
            state.runtime.clear_batch_wait(&p.id);
            continue;
        };
        if fresh.status != ProblemStatus::Running {
            state.runtime.clear_batch_wait(&p.id);
            continue;
        }
        if let Some(reason) = limit_reason(&fresh) {
            state.runtime.clear_batch_wait(&p.id);
            transition_to_waiting(state, &p.id, reason).await?;
            continue;
        }
        let Some(snap) = state.store.coordinator_snapshot(&p.id).await? else {
            state.runtime.clear_batch_wait(&p.id);
            continue;
        };
        if snap.status != ProblemStatus::Running {
            state.runtime.clear_batch_wait(&p.id);
            let _ = state.runtime.take_batch_bypass(&p.id);
            continue;
        }
        let batch_bypass = state.runtime.take_batch_bypass(&p.id);
        let mut snap = snap;

        // All pending reports are missing-material reports: suppress them so
        // waiting does not call the model. Loop because more waiting reports
        // can finalize while we suppress; `run_round` has a second guard for
        // the final race window before invoking the planner.
        for _ in 0..16 {
            if snap.pending_reports.is_empty()
                || snap.pending_message_count > 0
                || snap.retry_granted
                || !snap
                    .pending_reports
                    .iter()
                    .all(|(_, s)| *s == ReportStatus::WaitingMaterial)
            {
                break;
            }
            let report_ids: Vec<String> = snap
                .pending_reports
                .iter()
                .map(|(id, _)| id.clone())
                .collect();
            suppress_waiting_reports(state, &p.id, &report_ids).await?;
            snap = match state.store.coordinator_snapshot(&p.id).await? {
                Some(s) => s,
                None => break,
            };
        }

        let pending_msgs = snap.pending_message_count > 0;
        let pending_reports = !snap.pending_reports.is_empty();
        let new_input = snap.decided_revision < snap.input_revision;
        let needs_round = pending_msgs || pending_reports || snap.retry_granted || new_input;

        if needs_round {
            if snap.round_count >= state.config.max_rounds_per_problem as i64 {
                state.runtime.clear_batch_wait(&p.id);
                transition_to_waiting(
                    state,
                    &p.id,
                    WaitingReason::new(
                        WaitingCode::NoProgress,
                        format!(
                            "已达到最大决策轮次上限（{} 轮），已停止自动调用模型，等待人工处理。",
                            state.config.max_rounds_per_problem
                        ),
                    ),
                )
                .await?;
                continue;
            }
            if state.runtime.shutdown.is_cancelled() {
                return Ok(());
            }
            // Report batching: when the only pending input is reports and
            // sibling attempts are still running, wait briefly so reports that
            // finish close together reach the planner in one context instead of
            // triggering back-to-back model rounds. Messages, retries, target
            // updates, initial/resume input and exhausted budgets never wait.
            let batch_wait_ms = state
                .config_runtime
                .effective_snapshot()
                .report_batch_wait_ms;
            // Every non-late report finalization bumps `input_revision`, so a
            // report-only arrival makes `decided_revision < input_revision`
            // true as well. Only batch when the revision gap is fully explained
            // by the pending reports (no extra material/target/resume input).
            let pending_report_count = snap.pending_reports.len() as i64;
            let revision_gap = snap.input_revision.saturating_sub(snap.decided_revision);
            let report_only_input = revision_gap <= pending_report_count;
            let can_batch = batch_wait_ms > 0
                && pending_reports
                && !pending_msgs
                && !snap.retry_granted
                // Automatic model retries must resume immediately instead of
                // waiting for sibling reports to batch.
                && snap.model_retry_count == 0
                && report_only_input
                && !batch_bypass
                && snap.running_attempts > 0;
            if can_batch {
                let wait = Duration::from_millis(batch_wait_ms);
                let should_wait = match state.runtime.batch_wait_started(&p.id) {
                    None => {
                        state.runtime.mark_batch_wait(&p.id);
                        tracing::debug!(
                            problem_id = %p.id,
                            batch_wait_ms,
                            running_attempts = snap.running_attempts,
                            "waiting briefly to batch sibling reports"
                        );
                        true
                    }
                    Some(started) => started.elapsed() < wait,
                };
                if should_wait {
                    continue;
                }
            } else {
                state.runtime.clear_batch_wait(&p.id);
            }
            start_round(state, &p.id);
            continue;
        }

        state.runtime.clear_batch_wait(&p.id);
        let has_work = snap.running_attempts > 0 || snap.queued_current_attempts > 0;
        if has_work {
            continue;
        }

        // Nothing runnable and no new input: wait for the human.
        let reason = if snap.waiting_material_tasks > 0 {
            WaitingReason::new(
                WaitingCode::MissingMaterial,
                "缺少任务所需附件，等待补充；补交后只重新评估受影响的任务。",
            )
        } else if let Some(hint) = &snap.latest_plan_waiting {
            WaitingReason::new(WaitingCode::parse(&hint.code), hint.message.clone())
        } else {
            WaitingReason::new(
                WaitingCode::AwaitingUser,
                "当前没有可执行事项，等待补充材料、明确重试或结束本题。",
            )
        };
        transition_to_waiting(state, &p.id, reason).await?;
    }
    Ok(())
}

async fn suppress_waiting_reports(
    state: &Arc<AppState>,
    problem_id: &str,
    report_ids: &[String],
) -> AppResult<()> {
    let retention = state.store.event_retention();
    let pid = problem_id.to_string();
    let ids = report_ids.to_vec();
    state
        .store
        .with_tx(move |tx| {
            let now = now_rfc3339();
            for id in &ids {
                tx.execute(
                    "UPDATE reports SET processed_round=0, processed_run_id=NULL WHERE id=?1 AND processed_round IS NULL",
                    rusqlite::params![id],
                )?;
            }
            // If no other input is pending, mark revisions as consumed so the
            // coordinator does not immediately start a model round.
            let pending_messages: i64 = tx.query_row(
                "SELECT COUNT(*) FROM messages WHERE problem_id=?1 AND processed_round IS NULL",
                rusqlite::params![pid],
                |r| r.get(0),
            )?;
            let pending_reports: i64 = tx.query_row(
                "SELECT COUNT(*) FROM reports WHERE problem_id=?1 AND processed_round IS NULL AND late=0",
                rusqlite::params![pid],
                |r| r.get(0),
            )?;
            if pending_messages == 0 && pending_reports == 0 {
                tx.execute(
                    "UPDATE problems SET decided_revision=input_revision, updated_at=?1 WHERE id=?2",
                    rusqlite::params![now, pid],
                )?;
            }
            Store::append_event_tx(
                tx,
                &pid,
                "waiting_material",
                serde_json::json!({"report_ids": ids, "message": "任务缺少附件，已合并等待补充，不重复调用模型"}),
                retention,
                &now,
            )?;
            Ok(())
        })
        .await
}

async fn transition_to_waiting(
    state: &Arc<AppState>,
    problem_id: &str,
    reason: WaitingReason,
) -> AppResult<bool> {
    state.runtime.clear_batch_wait(problem_id);
    let retention = state.store.event_retention();
    let pid = problem_id.to_string();
    let reason_clone = reason.clone();
    state
        .store
        .with_tx(move |tx| {
            let now = now_rfc3339();
            let current: Option<(String, i64)> = tx
                .query_row(
                    "SELECT status, control_version FROM problems WHERE id=?1",
                    rusqlite::params![pid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((status, version)) = current else {
                return Ok(false);
            };
            if status != "running" {
                return Ok(false);
            }
            let new_version = version + 1;
            let waiting_json = serde_json::to_string(&reason_clone).unwrap_or_else(|_| "{}".into());
            let wait_code = reason_clone.code.as_str().to_string();
            let wait_message = reason_clone.message.clone();
            tx.execute(
                "UPDATE problems SET status='waiting_user', waiting_json=?1, control_version=?2, updated_at=?3 WHERE id=?4 AND status='running'",
                rusqlite::params![waiting_json, new_version, now, pid],
            )?;
            let change_set_id = new_id("chs");
            let mut status_change = crate::store::StateChangeInput::new(
                "engine",
                "engine",
                "engine",
                "problem",
                &pid,
                "status_changed",
            );
            status_change.before_ref = Some("status:running".to_string());
            status_change.after_ref = Some("status:waiting_user".to_string());
            status_change.reason_code = Some(wait_code.clone());
            status_change.reason = Some(wait_message.clone());
            status_change.change_set_id = Some(change_set_id.clone());
            crate::store::record_state_change_tx(tx, &pid, &status_change, &now)?;
            crate::store::record_blocker_opened_tx(
                tx,
                &pid,
                &wait_code,
                &wait_message,
                "scheduler:waiting_transition",
                "engine",
                "engine",
                "engine",
                None,
                Some(&change_set_id),
                &now,
            )?;
            Store::append_event_tx(
                tx,
                &pid,
                "waiting",
                serde_json::json!({
                    "status": "waiting_user",
                    "control_version": new_version,
                    "waiting_reason": reason_clone,
                }),
                retention,
                &now,
            )?;
            Ok(true)
        })
        .await
}

async fn transition_stopping_to_stopped(
    state: &Arc<AppState>,
    problem_id: &str,
) -> AppResult<bool> {
    let retention = state.store.event_retention();
    let pid = problem_id.to_string();
    state
        .store
        .with_tx(move |tx| {
            let now = now_rfc3339();
            let row: Option<(String, i64)> = tx
                .query_row(
                    "SELECT status, control_version FROM problems WHERE id=?1",
                    rusqlite::params![pid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((status, version)) = row else {
                return Ok(false);
            };
            if status != "stopping" {
                return Ok(false);
            }
            let running: i64 = tx.query_row(
                "SELECT COUNT(*) FROM task_attempts WHERE problem_id=?1 AND status='running'",
                rusqlite::params![pid],
                |r| r.get(0),
            )?;
            if running > 0 {
                return Ok(false);
            }
            let new_version = version + 1;
            let change_set_id = new_id("chs");
            tx.execute(
                "UPDATE problems SET status='stopped', control_version=?1, waiting_json=NULL, retry_granted=0, updated_at=?2 WHERE id=?3 AND status='stopping'",
                rusqlite::params![new_version, now, pid],
            )?;
            crate::store::resolve_open_blockers_tx(
                tx,
                &pid,
                "engine",
                "engine",
                "engine",
                "stopped",
                "题目停止时解除未决等待条件",
                None,
                Some(&change_set_id),
                &now,
            )?;
            let mut status_change = crate::store::StateChangeInput::new(
                "engine",
                "engine",
                "engine",
                "problem",
                &pid,
                "status_changed",
            );
            status_change.before_ref = Some("status:stopping".to_string());
            status_change.after_ref = Some("status:stopped".to_string());
            status_change.reason_code = Some("workers_finished".to_string());
            status_change.change_set_id = Some(change_set_id.clone());
            crate::store::record_state_change_tx(tx, &pid, &status_change, &now)?;
            Store::append_event_tx(
                tx,
                &pid,
                "control_changed",
                serde_json::json!({"action": "stopped", "status": "stopped", "control_version": new_version}),
                retention,
                &now,
            )?;
            Ok(true)
        })
        .await
}

fn start_round(state: &Arc<AppState>, problem_id: &str) {
    state.runtime.clear_batch_wait(problem_id);
    if state.runtime.shutdown.is_cancelled() {
        return;
    }
    let run_id = new_id("run");
    if !state.runtime.begin_round(problem_id, &run_id) {
        return;
    }
    let st = state.clone();
    let pid = problem_id.to_string();
    let rid = run_id.clone();
    let handle = tokio::spawn(async move {
        let guard = RoundGuard {
            state: st.clone(),
            problem_id: pid.clone(),
            run_id: rid.clone(),
        };
        if let Err(err) = rounds::run_round(&st, &pid, &rid).await {
            tracing::error!(problem_id = %pid, run_id = %rid, error = %err, "decision round failed unexpectedly");
        }
        drop(guard);
    });
    state.runtime.add_worker(handle);
}

struct RoundGuard {
    state: Arc<AppState>,
    problem_id: String,
    run_id: String,
}

impl Drop for RoundGuard {
    fn drop(&mut self) {
        self.state.runtime.end_round(&self.problem_id, &self.run_id);
        self.state.store.notify();
    }
}

fn spawn_attempt(state: &Arc<AppState>, claimed: ClaimedAttempt) {
    if state.runtime.shutdown.is_cancelled() {
        return;
    }
    let token = CancellationToken::new();
    state
        .runtime
        .register_attempt(&claimed.attempt_id, token.clone());
    let st = state.clone();
    let handle = tokio::spawn(async move {
        let pid = claimed.problem_id.clone();
        let tid = claimed.task_id.clone();
        let aid = claimed.attempt_id.clone();
        let result = st
            .executor
            .run_attempt(&pid, &tid, &aid, token.clone())
            .await;
        if let Err(err) = result {
            tracing::error!(problem_id = %pid, task_id = %tid, attempt_id = %aid, error = %err, "executor returned an error");
            // Safety net: make sure a failed executor cannot leave an attempt
            // stuck in `running` forever. finalize_attempt is idempotent.
            let status = if token.is_cancelled() {
                ReportStatus::Cancelled
            } else {
                ReportStatus::Failed
            };
            let fin = AttemptFinalization {
                problem_id: pid.clone(),
                task_id: tid.clone(),
                attempt_id: aid.clone(),
                status,
                summary: if status == ReportStatus::Cancelled {
                    "任务已取消。".into()
                } else {
                    "执行器内部错误，未能完成本次运行。".into()
                },
                known: Vec::new(),
                unknown: Vec::new(),
                blockers: Vec::new(),
                candidates: Vec::new(),
                error: Some(err.message.clone()),
                snapshot: None,
                report_id: None,
                usage: None,
                external_calls: 0,
            };
            if let Err(ferr) = st.store.finalize_attempt(fin).await {
                tracing::error!(attempt_id = %aid, error = %ferr, "fallback finalize_attempt failed");
            }
        }
        st.runtime.unregister_attempt(&aid);
        st.store.notify();
    });
    state.runtime.add_worker(handle);
}

// ---------------------------------------------------------------------------
// Context / sanitisation helpers shared with rounds and actions
// ---------------------------------------------------------------------------

/// Bounded byte prefix read for fingerprinting and decision excerpts. Reading
/// a fixed prefix keeps memory safe for multi-GB text/VM attachments.
pub(crate) const FINGERPRINT_TEXT_PREFIX_BYTES: usize = 1024 * 1024;
pub(crate) const FINGERPRINT_TEXT_PREFIX_CHARS: usize = 262_144;

/// Read at most `max_bytes` from the start of a blob and decode it lossily.
pub(crate) async fn read_blob_text_prefix(
    path: &std::path::Path,
    max_bytes: usize,
) -> Option<String> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path).await.ok()?;
    let mut limited = file.take(max_bytes as u64);
    let mut bytes = Vec::with_capacity(max_bytes.min(64 * 1024));
    limited.read_to_end(&mut bytes).await.ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

pub(crate) fn sanitize_json_strings(
    value: &serde_json::Value,
    policy: &SharePolicy,
) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => {
            serde_json::Value::String(crate::privacy::sanitize_text(policy, s))
        }
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|v| sanitize_json_strings(v, policy))
                .collect(),
        ),
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                out.insert(k.clone(), sanitize_json_strings(v, policy));
            }
            serde_json::Value::Object(out)
        }
        other => other.clone(),
    }
}

pub(crate) fn context_digest_tx(
    tx: &rusqlite::Transaction<'_>,
    problem_id: &str,
) -> AppResult<String> {
    use rusqlite::params;
    let (target, target_revision): (String, i64) = tx.query_row(
        "SELECT target, target_revision FROM problems WHERE id=?1",
        params![problem_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut materials = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, filename, sha256, version_no, share_allowed FROM materials WHERE problem_id=?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            Ok(serde_json::json!({
                "id": r.get::<_, String>(0)?,
                "filename": r.get::<_, String>(1)?,
                "sha256": r.get::<_, String>(2)?,
                "version_no": r.get::<_, i64>(3)?,
                "share_allowed": r.get::<_, i64>(4)? != 0,
            }))
        })?;
        for row in rows {
            materials.push(row?);
        }
    }
    let mut tasks = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, status, current_attempt_id, attempt_count FROM tasks WHERE problem_id=?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            Ok(serde_json::json!({
                "id": r.get::<_, String>(0)?,
                "status": r.get::<_, String>(1)?,
                "current_attempt_id": r.get::<_, Option<String>>(2)?,
                "attempt_count": r.get::<_, i64>(3)?,
            }))
        })?;
        for row in rows {
            tasks.push(row?);
        }
    }
    let mut attempts = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, task_id, status, material_versions_json, restored_from_snapshot_id FROM task_attempts WHERE problem_id=?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            let versions: String = r.get(3)?;
            Ok(serde_json::json!({
                "id": r.get::<_, String>(0)?,
                "task_id": r.get::<_, String>(1)?,
                "status": r.get::<_, String>(2)?,
                "material_versions": serde_json::from_str::<Vec<String>>(&versions).unwrap_or_default(),
                "restored_from_snapshot_id": r.get::<_, Option<String>>(4)?,
            }))
        })?;
        for row in rows {
            attempts.push(row?);
        }
    }
    let mut reports = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, task_id, attempt_id, status, late, snapshot_id FROM reports WHERE problem_id=?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            Ok(serde_json::json!({
                "id": r.get::<_, String>(0)?,
                "task_id": r.get::<_, String>(1)?,
                "attempt_id": r.get::<_, String>(2)?,
                "status": r.get::<_, String>(3)?,
                "late": r.get::<_, i64>(4)? != 0,
                "snapshot_id": r.get::<_, Option<String>>(5)?,
            }))
        })?;
        for row in rows {
            reports.push(row?);
        }
    }
    let mut candidates = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, status, material_versions_json FROM candidates WHERE problem_id=?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            let versions: String = r.get(2)?;
            Ok(serde_json::json!({
                "id": r.get::<_, String>(0)?,
                "status": r.get::<_, String>(1)?,
                "material_versions": serde_json::from_str::<Vec<String>>(&versions).unwrap_or_default(),
            }))
        })?;
        for row in rows {
            candidates.push(row?);
        }
    }
    let value = serde_json::json!({
        "target": target,
        "target_revision": target_revision,
        "materials": materials,
        "tasks": tasks,
        "attempts": attempts,
        "reports": reports,
        "candidates": candidates,
    });
    Ok(sha256_hex(canonical_json(&value).as_bytes()))
}

// Re-export imports used by child modules through `super::*`.
#[allow(unused_imports)]
use rusqlite::OptionalExtension;

// Provide the methods implemented in child modules to keep `mod.rs` readable.
// (Rust allows inherent impls in child modules; see actions.rs / rounds.rs.)

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_blob_text_prefix_reads_only_bounded_prefix() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("large.txt");
        std::fs::write(&path, b"0123456789ABCDEF").expect("write");
        let text = read_blob_text_prefix(&path, 8).await.expect("prefix");
        assert_eq!(text, "01234567");

        // A truncated multi-byte character is decoded lossily, not read fully.
        let utf8_path = dir.path().join("utf8.txt");
        let mut bytes = "你好世界".as_bytes().to_vec();
        bytes.truncate(4); // one full char + first byte of the next
        std::fs::write(&utf8_path, &bytes).expect("write utf8");
        let partial = read_blob_text_prefix(&utf8_path, 4).await.expect("prefix");
        assert!(partial.starts_with('你'));
        assert!(partial.contains('\u{FFFD}'));

        assert!(read_blob_text_prefix(&dir.path().join("missing.txt"), 8)
            .await
            .is_none());
    }
}
